use std::sync::Arc;

use sia_core::signing::{PrivateKey, PublicKey};
use sia_core::types::v2::{NetAddress, Protocol};

use crate::rhp4::{Client, mock};
use crate::time::Duration;
use crate::{AppKey, BuilderError, Host, Sdk, app_client};

/// An in-memory Sia network: a mock indexer paired with a mock host transport.
///
/// [`MockNetwork::sdk`] builds a real [`Sdk`] against them, so tests drive the
/// same public API an application uses rather than a parallel mock surface.
pub struct MockNetwork {
    api: app_client::mock::Client,
    transport: mock::Client,
}

impl MockNetwork {
    pub fn new() -> Self {
        Self {
            api: app_client::mock::Client::new(),
            transport: mock::Client::new(),
        }
    }

    /// Adds `n` hosts that are usable for uploads and returns their keys.
    ///
    /// Hosts must be added before [`MockNetwork::sdk`]; the SDK reads the
    /// indexer's host list when it is created and then on a long interval.
    pub fn add_hosts(&self, n: usize) -> Vec<PublicKey> {
        let hosts = Self::fresh_hosts(n);
        let keys = hosts.iter().map(|h| h.public_key).collect();
        self.api.add_hosts(hosts);
        keys
    }

    /// Each upload's `GET /hosts` receives the next window, then the last
    /// window is repeated. The windows are disjoint. This imitates an indexer
    /// that hands out a new host set on every fetch.
    pub fn script_host_windows(&self, counts: &[usize]) -> Vec<Vec<PublicKey>> {
        let windows: Vec<Vec<Host>> = counts.iter().copied().map(Self::fresh_hosts).collect();
        let keys = windows
            .iter()
            .map(|hosts| hosts.iter().map(|host| host.public_key).collect())
            .collect();
        self.api.script_host_windows(windows);
        keys
    }

    pub fn host_fetches(&self) -> usize {
        self.api.host_fetches()
    }

    pub fn write_starts(&self) -> usize {
        self.transport.write_starts()
    }

    fn fresh_hosts(n: usize) -> Vec<Host> {
        (0..n)
            .map(|_| Host {
                public_key: PrivateKey::from_seed(&rand::random::<[u8; 32]>()).public_key(),
                addresses: vec![NetAddress {
                    protocol: Protocol::QUIC,
                    address: "localhost:9984".to_string(),
                }],
                country_code: "US".to_string(),
                latitude: 0.0,
                longitude: 0.0,
                good_for_upload: true,
                rank: None,
            })
            .collect()
    }

    /// Sets the given hosts as "slow" - they will sleep for the specified
    /// duration before completing any write_sector or read_sector operation.
    pub fn set_slow_hosts(&self, hosts: impl IntoIterator<Item = PublicKey>, delay: Duration) {
        self.transport.set_slow_hosts(hosts, delay);
    }

    /// Sector writes to these hosts fail immediately with a payment error.
    pub fn set_unfunded_writes(&self, hosts: impl IntoIterator<Item = PublicKey>) {
        self.transport.set_failing_write_hosts(hosts);
    }

    /// Sector writes to these hosts fail immediately with a closed connection.
    pub fn set_error_writes(&self, hosts: impl IntoIterator<Item = PublicKey>) {
        self.transport.set_error_write_hosts(hosts);
    }

    /// Each host fails its next `times` sector writes, then accepts them.
    pub fn fail_first_writes(&self, hosts: impl IntoIterator<Item = PublicKey>, times: u32) {
        self.transport.fail_first_writes(hosts, times);
    }

    /// The first `successes` host lists succeed. Later lists time out.
    pub fn timeout_host_lists_after(&self, successes: u32) {
        self.api.timeout_host_lists_after(successes);
    }

    /// The next `n` slab saves fail the way a restarting indexer does, then
    /// succeed.
    pub fn fail_next_pin_slabs(&self, n: u32) {
        self.api.fail_next_pin_slabs(n);
    }

    /// Clears all slow host settings.
    pub fn reset_slow_hosts(&self) {
        self.transport.reset_slow_hosts();
    }

    /// Discards every sector stored by the hosts. The indexer's objects and
    /// slabs are untouched, so anything pinned before this becomes
    /// undownloadable.
    pub fn clear_sectors(&self) {
        self.transport.clear();
    }

    /// The number of slabs currently pinned to the mock indexer.
    pub fn pinned_slabs(&self) -> usize {
        self.api.pinned_slabs()
    }

    /// Builds an [`Sdk`] backed by this network.
    pub async fn sdk(&self, app_key: AppKey) -> Result<Sdk, BuilderError> {
        Sdk::with_backends(
            app_client::Client::Mock(self.api.clone()),
            Client::Mock(self.transport.clone()),
            Arc::new(app_key),
        )
        .await
    }
}

impl Default for MockNetwork {
    fn default() -> Self {
        Self::new()
    }
}
