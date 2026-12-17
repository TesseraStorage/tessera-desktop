use crate::time::{Elapsed, Instant, timeout};

use bytes::Bytes;
use core::fmt::Debug;
use ed25519_dalek::{SignatureError, VerifyingKey};
use log::debug;
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::{Arc, RwLock};
use std::task::{Context, Poll};
use thiserror::{self, Error};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpStream, lookup_host};
use tokio::sync::OnceCell;

use crate::rhp4::HostEndpoint;
use crate::time::Duration;

use super::{Error as TransportError, Transport};
use sia_core::rhp4::protocol::{RPCReadSector, RPCSettings, RPCWriteSector};
use sia_core::rhp4::{AccountToken, HostPrices};
use sia_core::signing::{PrivateKey, PublicKey};
use sia_core::types::Hash256;
use sia_core::types::v2::Protocol;
use sia_mux::{Mux, Stream};

#[derive(Debug, Error)]
pub enum ConnectError {
    #[error("connect error: {0}")]
    Io(#[from] std::io::Error),

    #[error("mux dial error: {0}")]
    Dial(#[from] sia_mux::DialError),

    #[error("mux error: {0}")]
    Mux(#[from] sia_mux::MuxError),

    #[error("timeout error: {0}")]
    Elapsed(#[from] Elapsed),

    #[error("invalid public key: {0}")]
    InvalidPublicKey(#[from] SignatureError),

    #[error("no endpoint")]
    NoEndpoint,
}

type ConnCell = Arc<OnceCell<Arc<Mux>>>;

#[derive(Clone)]
pub struct Client {
    open_conns: Arc<RwLock<HashMap<PublicKey, ConnCell>>>,
}

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

impl Client {
    pub fn new() -> Self {
        Self {
            open_conns: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    async fn new_conn(&self, host: &HostEndpoint) -> Result<Mux, ConnectError> {
        let host_bytes: [u8; 32] = host.public_key.into();
        let verifying_key = VerifyingKey::from_bytes(&host_bytes)?;

        for addr in &host.addresses {
            if addr.protocol != Protocol::SiaMux {
                continue;
            }
            // Pass the announced address through unchanged. IPv6 addresses are
            // bracketed (`[::1]:port`); splitting on the last colon left the
            // brackets attached to the host, so lookup failed for every IPv6 host.
            let resolved_addrs = lookup_host(addr.address.as_str())
                .await
                .inspect_err(|e| debug!("failed to resolve {}: {e}", addr.address))?;

            for socket in resolved_addrs {
                match TcpStream::connect(socket).await {
                    Ok(tcp) => {
                        // A dead socket after sleep or a VPN change sits in
                        // retransmit for many minutes. Give up after about a
                        // minute with no acknowledgement, and probe an idle
                        // connection so a black hole does not wait out the
                        // whole write.
                        arm_unacked_limit(&tcp);
                        match sia_mux::dial(tcp, &verifying_key).await {
                            Ok(mux_conn) => {
                                debug!(
                                    "established siamux connection to {} via {socket}",
                                    host.public_key
                                );
                                return Ok(mux_conn);
                            }
                            Err(e) => {
                                debug!(
                                    "mux handshake failed to {} via {socket}: {e}",
                                    host.public_key
                                );
                            }
                        }
                    }
                    Err(e) => {
                        debug!("TCP connect failed to {} ({socket}): {e}", addr.address);
                    }
                }
            }
        }
        Err(ConnectError::NoEndpoint)
    }

    async fn host_stream(&self, host: &HostEndpoint) -> Result<Stream, ConnectError> {
        let cell = if let Some(cell) = self.open_conns.read().unwrap().get(&host.public_key) {
            cell.clone()
        } else {
            self.open_conns
                .write()
                .unwrap()
                .entry(host.public_key)
                .or_insert_with(|| Arc::new(OnceCell::new()))
                .clone()
        };
        let conn = cell
            .get_or_try_init(|| async {
                let mux = timeout(Duration::from_secs(10), self.new_conn(host))
                    .await
                    .inspect_err(|e| {
                        debug!("siamux connection to {} timed out: {e}", host.public_key);
                    })??;
                debug!("created new siamux connection to {}", host.public_key);
                Ok::<_, ConnectError>(Arc::new(mux))
            })
            .await?
            .clone();

        let stream = conn.dial_stream().inspect_err(|_| {
            self.evict(&host.public_key);
        })?;
        Ok(stream)
    }

    /// Drops the pooled connection so the next attempt dials again.
    pub(crate) fn evict(&self, host_key: &PublicKey) {
        self.open_conns.write().unwrap().remove(host_key);
    }
}

impl Transport for Client {
    async fn host_prices(
        &self,
        host: &HostEndpoint,
    ) -> Result<(HostPrices, Duration), TransportError> {
        self.prices_guarded(host, Duration::from_secs(20)).await
    }

    async fn write_sector(
        &self,
        host: &HostEndpoint,
        prices: HostPrices,
        account_key: &PrivateKey,
        data: Bytes,
    ) -> Result<(Hash256, Duration), TransportError> {
        self.write_guarded(
            host,
            prices,
            account_key,
            data,
            Duration::from_secs(15 * 60),
        )
        .await
    }

    async fn read_sector(
        &self,
        host: &HostEndpoint,
        prices: HostPrices,
        account_key: &PrivateKey,
        root: Hash256,
        offset: usize,
        length: usize,
    ) -> Result<(Bytes, Duration), TransportError> {
        self.read_guarded(
            host,
            prices,
            account_key,
            root,
            offset,
            length,
            Duration::from_secs(15 * 60),
        )
        .await
    }
}

impl Client {
    pub(crate) async fn prices_guarded(
        &self,
        host: &HostEndpoint,
        idle: Duration,
    ) -> Result<(HostPrices, Duration), TransportError> {
        let stream = self.host_stream(host).await.map_err(|e| {
            self.evict(&host.public_key);
            TransportError::Transport(e.to_string())
        })?;
        let mut stream = Watch::new(stream, idle);
        let start = Instant::now();
        let result = async {
            let resp = RPCSettings::send_request(&mut stream)
                .await?
                .complete(&mut stream)
                .await?;
            Ok((resp.settings.prices, start.elapsed()))
        }
        .await;
        if result.is_err() {
            self.evict(&host.public_key);
        }
        result
    }
}

impl Client {
    /// Like [`Transport::write_sector`], but a stretch with no bytes fails
    /// after `idle` instead of waiting out the whole attempt.
    pub(crate) async fn write_guarded(
        &self,
        host: &HostEndpoint,
        prices: HostPrices,
        account_key: &PrivateKey,
        data: Bytes,
        idle: Duration,
    ) -> Result<(Hash256, Duration), TransportError> {
        let token = AccountToken::new(account_key, host.public_key);
        let stream = self.host_stream(host).await.map_err(|e| {
            self.evict(&host.public_key);
            TransportError::Transport(e.to_string())
        })?;
        let start = Instant::now();
        let mut stream = Watch::new(stream, idle);
        let result = async {
            let resp = RPCWriteSector::send_request(&mut stream, prices, token, data)
                .await?
                .complete(&mut stream)
                .await?;
            Ok((resp.root, start.elapsed()))
        }
        .await;
        if result.is_err() {
            self.evict(&host.public_key);
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn read_guarded(
        &self,
        host: &HostEndpoint,
        prices: HostPrices,
        account_key: &PrivateKey,
        root: Hash256,
        offset: usize,
        length: usize,
        idle: Duration,
    ) -> Result<(Bytes, Duration), TransportError> {
        let token = AccountToken::new(account_key, host.public_key);
        let stream = self.host_stream(host).await.map_err(|e| {
            self.evict(&host.public_key);
            TransportError::Transport(e.to_string())
        })?;
        let start = Instant::now();
        let mut stream = Watch::new(stream, idle);
        let result = async {
            let resp =
                RPCReadSector::send_request(&mut stream, prices, token, root, offset, length)
                    .await?
                    .complete(&mut stream)
                    .await?;
            Ok((resp.data, start.elapsed()))
        }
        .await;
        if result.is_err() {
            self.evict(&host.public_key);
        }
        result
    }
}

/// Fails a stream that goes quiet. Bytes in either direction reset the clock,
/// so a host that is still moving the sector is left alone.
struct Watch<S> {
    inner: S,
    idle: Duration,
    quiet_at: Instant,
    wait: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl<S> Watch<S> {
    fn new(inner: S, idle: Duration) -> Self {
        Self {
            inner,
            idle,
            quiet_at: Instant::now() + idle,
            wait: None,
        }
    }

    fn note(&mut self) {
        self.quiet_at = Instant::now() + self.idle;
        self.wait = None;
    }

    fn quiet(&self) -> bool {
        Instant::now() >= self.quiet_at
    }

    fn arm(&mut self, cx: &mut Context<'_>) {
        if self.quiet() {
            return;
        }
        if self.wait.is_none() {
            let left = self
                .quiet_at
                .saturating_duration_since(Instant::now())
                .max(Duration::from_millis(1));
            let pause = tokio::time::Duration::from_millis(left.as_millis() as u64);
            self.wait = Some(Box::pin(tokio::time::sleep(pause)));
        }
        if let Some(sleep) = self.wait.as_mut() {
            let _ = sleep.as_mut().poll(cx);
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Watch<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();
        if this.quiet() {
            return Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "no bytes for the idle window",
            )));
        }
        let before = buf.filled().len();
        match Pin::new(&mut this.inner).poll_read(cx, buf) {
            Poll::Ready(Ok(())) => {
                if buf.filled().len() > before {
                    this.note();
                }
                Poll::Ready(Ok(()))
            }
            Poll::Ready(Err(err)) => Poll::Ready(Err(err)),
            Poll::Pending => {
                this.arm(cx);
                Poll::Pending
            }
        }
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Watch<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let this = self.get_mut();
        if this.quiet() {
            return Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "no bytes for the idle window",
            )));
        }
        match Pin::new(&mut this.inner).poll_write(cx, buf) {
            Poll::Ready(Ok(n)) => {
                if n > 0 {
                    this.note();
                }
                Poll::Ready(Ok(n))
            }
            Poll::Ready(Err(err)) => Poll::Ready(Err(err)),
            Poll::Pending => {
                this.arm(cx);
                Poll::Pending
            }
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

/// About a minute with no acknowledgement. A slow write still gets
/// acknowledgements; a socket stuck in retransmit does not.
#[cfg(target_os = "linux")]
const UNACKED_LIMIT_MS: u32 = 60_000;

#[cfg(target_os = "linux")]
fn arm_unacked_limit(tcp: &tokio::net::TcpStream) {
    use std::os::fd::AsRawFd;
    let fd = tcp.as_raw_fd();
    set_sockopt(
        fd,
        libc::IPPROTO_TCP,
        libc::TCP_USER_TIMEOUT,
        UNACKED_LIMIT_MS,
    );
    set_sockopt(fd, libc::SOL_SOCKET, libc::SO_KEEPALIVE, 1i32);
    set_sockopt(fd, libc::IPPROTO_TCP, libc::TCP_KEEPIDLE, 30i32);
    set_sockopt(fd, libc::IPPROTO_TCP, libc::TCP_KEEPINTVL, 10i32);
    set_sockopt(fd, libc::IPPROTO_TCP, libc::TCP_KEEPCNT, 3i32);
}

#[cfg(not(target_os = "linux"))]
fn arm_unacked_limit(_tcp: &tokio::net::TcpStream) {}

#[cfg(target_os = "linux")]
fn set_sockopt<T>(fd: std::os::fd::RawFd, level: libc::c_int, name: libc::c_int, value: T) {
    let rc = unsafe {
        libc::setsockopt(
            fd,
            level,
            name,
            &value as *const T as *const libc::c_void,
            std::mem::size_of::<T>() as libc::socklen_t,
        )
    };
    if rc != 0 {
        debug!("could not set socket option {name}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sia_core::types::v2::NetAddress;
    use tokio::net::TcpListener;

    /// An announced IPv6 address is bracketed, and the brackets are not part
    /// of the address. Splitting on the last colon left them attached to the
    /// host, so every IPv6 host failed to resolve and no shard could reach it.
    ///
    /// The listener speaks no mux, so the connection is expected to fail. What
    /// matters is where: NoEndpoint means the address resolved and the socket
    /// connected, while a resolution failure surfaces as Io.
    #[tokio::test]
    async fn test_ipv6_address_resolves() {
        let listener = match TcpListener::bind("[::1]:0").await {
            Ok(l) => l,
            // no IPv6 loopback on this machine, nothing to assert
            Err(_) => return,
        };
        let port = listener.local_addr().unwrap().port();
        // Accept and drop, so the mux handshake fails on EOF. new_conn has no
        // timeout of its own, so a listener that never answers hangs forever.
        tokio::spawn(async move {
            let _ = listener.accept().await;
        });

        let host = HostEndpoint {
            public_key: PrivateKey::from_seed(&[1u8; 32]).public_key(),
            addresses: vec![NetAddress {
                protocol: Protocol::SiaMux,
                address: format!("[::1]:{port}"),
            }],
        };

        let client = Client::new();
        match client.new_conn(&host).await {
            Err(ConnectError::NoEndpoint) => {}
            Err(ConnectError::Io(e)) => panic!("address did not resolve: {e}"),
            Err(e) => panic!("expected NoEndpoint, got {e}"),
            Ok(_) => panic!("expected the mux handshake to fail"),
        }
    }

    /// IPv4 announcements stay `host:port`. The same lookup path used for
    /// bracketed IPv6 must still resolve them.
    #[tokio::test]
    async fn test_ipv4_address_resolves() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = listener.accept().await;
        });

        let host = HostEndpoint {
            public_key: PrivateKey::from_seed(&[2u8; 32]).public_key(),
            addresses: vec![NetAddress {
                protocol: Protocol::SiaMux,
                address: format!("127.0.0.1:{port}"),
            }],
        };

        let client = Client::new();
        match client.new_conn(&host).await {
            Err(ConnectError::NoEndpoint) => {}
            Err(ConnectError::Io(e)) => panic!("address did not resolve: {e}"),
            Err(e) => panic!("expected NoEndpoint, got {e}"),
            Ok(_) => panic!("expected the mux handshake to fail"),
        }
    }

    #[tokio::test]
    async fn a_hung_connection_is_replaced_after_a_timeout() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let seed = [4u8; 32];
        let host_key = PublicKey::new(
            ed25519_dalek::SigningKey::from_bytes(&seed)
                .verifying_key()
                .to_bytes(),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepts = Arc::new(AtomicUsize::new(0));
        let accepts_task = Arc::clone(&accepts);
        tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else {
                    break;
                };
                accepts_task.fetch_add(1, Ordering::Relaxed);
                tokio::spawn(async move {
                    let signing = ed25519_dalek::SigningKey::from_bytes(&seed);
                    if let Ok(mux) = sia_mux::accept(sock, &signing).await {
                        std::future::pending::<()>().await;
                        drop(mux);
                    }
                });
            }
        });

        let hosts = crate::hosts::Hosts::new(crate::rhp4::Client::SiaMux(Client::new()));
        hosts.update(
            vec![crate::Host {
                public_key: host_key,
                addresses: vec![NetAddress {
                    protocol: Protocol::SiaMux,
                    address: format!("127.0.0.1:{port}"),
                }],
                country_code: String::new(),
                latitude: 0.0,
                longitude: 0.0,
                good_for_upload: true,
                rank: None,
            }],
            true,
        );
        let account = PrivateKey::from_seed(&[8u8; 32]);
        let sector = bytes::Bytes::from(vec![0u8; 64]);
        let started = Instant::now();
        let first = hosts
            .write_sector(
                host_key,
                &account,
                sector.clone(),
                Duration::from_secs(30),
                Duration::from_millis(300),
                None,
            )
            .await;
        assert!(
            first.as_ref().is_err_and(crate::hosts::attempt_timed_out),
            "a silent host should fail the attempt, got {first:?}"
        );
        // Silence should end the attempt, and the overall deadline is 30s.
        // A busy runner can mark that deadline a little late; a hang past
        // this grace is a failure.
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(30) + Duration::from_secs(2),
            "a hung host should time out by the deadline, took {elapsed:?}"
        );
        let second = hosts
            .write_sector(
                host_key,
                &account,
                sector,
                Duration::from_secs(30),
                Duration::from_millis(300),
                None,
            )
            .await;
        assert!(
            second.as_ref().is_err_and(crate::hosts::attempt_timed_out),
            "the retry should time out on a new connection, got {second:?}"
        );
        let dials = accepts.load(Ordering::Relaxed);
        assert!(
            dials >= 2,
            "the retry reused the dead connection ({dials} dials)"
        );
    }
}
