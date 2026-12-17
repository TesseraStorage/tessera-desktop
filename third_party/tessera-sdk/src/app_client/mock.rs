use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};

use base64::engine::general_purpose::URL_SAFE;
use base64::prelude::*;
use chrono::{DateTime, Utc};
use reqwest::Method;
use sia_core::rhp4::SECTOR_SIZE;
use sia_core::signing::PrivateKey;
use sia_core::types::Hash256;

use super::{
    Error, RegisterAppResponse, SHARE_URL_SCHEME, SealedObjectEvent, SlabPinParams, Url, sign,
};
use crate::encryption::EncryptionKey;
use crate::hosts::Host;
use crate::slabs::Slab;
use crate::time::Duration;
use crate::{
    Account, App, AppMetadata, HostQuery, Object, ObjectsCursor, PinnedSlab, SealedObject,
};

const MOCK_AUTHORITY: &str = "mock.indexd";

#[derive(Debug)]
struct StoredObject {
    /// `None` once the object has been deleted. The tombstone is retained so
    /// [`Client::objects`] reports the deletion, matching the indexer.
    sealed: Option<SealedObject>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Default)]
struct State {
    hosts: Vec<Host>,
    /// When set, each `GET /hosts` with offset 0 returns the next window
    /// and then stays on the last one. Imitates an indexer that serves a
    /// fresh host set on every fetch instead of one stable directory.
    host_windows: Option<Vec<Vec<Host>>>,
    host_window_pos: usize,
    host_fetches: usize,
    objects: HashMap<Hash256, StoredObject>,
    slabs: HashMap<Hash256, PinnedSlab>,
    user_secret: Hash256,
    // Test failure injection: when set, the call returns this error.
    pin_slabs_error: Option<String>,
    pin_object_error: Option<String>,
    /// Remaining slab-save calls that fail with an indexer-outage body.
    pin_slabs_outages: u32,
    /// After this many successful host lists, later lists time out.
    host_list_ok_before_timeout: Option<u32>,
    host_lists_answered: u32,
}

/// An in-memory stand-in for the indexer API.
///
/// Only the behaviour the SDK depends on is modelled: objects are stored as the
/// [`SealedObject`] they were pinned with, so `seal`/`open` still round-trips,
/// and [`Client::hosts`] honours `offset`/`limit` so the SDK's paged host
/// refresh terminates. Other [`HostQuery`] filters are ignored.
#[derive(Clone, Default)]
pub(crate) struct Client {
    state: Arc<RwLock<State>>,
}

impl Client {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Appends to the host list returned by [`Client::hosts`].
    pub(crate) fn add_hosts(&self, hosts: Vec<Host>) {
        self.state.write().unwrap().hosts.extend(hosts);
    }

    /// Later `GET /hosts` calls (offset 0) return these windows in order,
    /// then keep returning the last window. Hosts here are not appended to
    /// the normal list.
    pub(crate) fn script_host_windows(&self, windows: Vec<Vec<Host>>) {
        let mut state = self.state.write().unwrap();
        state.host_windows = Some(windows);
        state.host_window_pos = 0;
    }

    pub(crate) fn fail_next_pin_slabs(&self, n: u32) {
        self.state.write().unwrap().pin_slabs_outages = n;
    }

    /// The first `successes` host lists succeed. Every list after that times out.
    pub(crate) fn timeout_host_lists_after(&self, successes: u32) {
        let mut state = self.state.write().unwrap();
        state.host_list_ok_before_timeout = Some(successes);
        state.host_lists_answered = 0;
    }

    pub(crate) fn host_fetches(&self) -> usize {
        self.state.read().unwrap().host_fetches
    }

    /// Makes `pin_slabs` and `pin_object` fail with the given messages, or
    /// succeed again with `None`.
    #[allow(dead_code)] // used in tests
    pub(crate) fn set_pin_errors(&self, pin_slabs: Option<&str>, pin_object: Option<&str>) {
        let mut state = self.state.write().unwrap();
        state.pin_slabs_error = pin_slabs.map(str::to_string);
        state.pin_object_error = pin_object.map(str::to_string);
    }

    /// Returns the number of slabs currently pinned.
    pub(crate) fn pinned_slabs(&self) -> usize {
        self.state.read().unwrap().slabs.len()
    }

    pub(crate) async fn check_app_authenticated(&self, _: &PrivateKey) -> Result<bool, Error> {
        Ok(true)
    }

    pub(crate) async fn request_app_connection(
        &self,
        _: &PrivateKey,
        _: &AppMetadata,
    ) -> Result<RegisterAppResponse, Error> {
        let base = format!("{SHARE_URL_SCHEME}://{MOCK_AUTHORITY}/auth/connect/mock");
        Ok(RegisterAppResponse {
            response_url: base.clone(),
            status_url: format!("{base}/status"),
            register_url: format!("{base}/register"),
            expiration: Utc::now() + Duration::from_secs(600),
        })
    }

    pub(crate) async fn check_request_status(
        &self,
        _: &PrivateKey,
        _: Url,
    ) -> Result<Option<Hash256>, Error> {
        Ok(Some(self.state.read().unwrap().user_secret))
    }

    pub(crate) async fn register_app(
        &self,
        _: &PrivateKey,
        _: &PrivateKey,
        _: Url,
    ) -> Result<(), Error> {
        Ok(())
    }

    pub(crate) async fn hosts(&self, _: &PrivateKey, query: HostQuery) -> Result<Vec<Host>, Error> {
        let mut state = self.state.write().unwrap();
        state.host_fetches = state.host_fetches.saturating_add(1);
        if let Some(after) = state.host_list_ok_before_timeout
            && state.host_lists_answered >= after
        {
            return Err(Error::Custom("timed out".into()));
        }
        state.host_lists_answered = state.host_lists_answered.saturating_add(1);
        let offset = query.offset.unwrap_or(0) as usize;
        let limit = query.limit.map_or(usize::MAX, |l| l as usize);
        let source: Vec<Host> = if state.host_windows.is_some() {
            let len = state
                .host_windows
                .as_ref()
                .map(|windows| windows.len())
                .unwrap_or(0);
            let idx = if offset == 0 {
                let idx = state.host_window_pos;
                if idx + 1 < len {
                    state.host_window_pos = idx + 1;
                }
                idx
            } else {
                state.host_window_pos.saturating_sub(1)
            };
            state
                .host_windows
                .as_ref()
                .and_then(|windows| {
                    windows
                        .get(idx)
                        .cloned()
                        .or_else(|| windows.last().cloned())
                })
                .unwrap_or_default()
        } else {
            state.hosts.clone()
        };
        Ok(source
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|h| Host {
                public_key: h.public_key,
                addresses: h.addresses,
                country_code: h.country_code,
                latitude: h.latitude,
                longitude: h.longitude,
                good_for_upload: h.good_for_upload,
                rank: h.rank,
            })
            .collect())
    }

    pub(crate) async fn object(
        &self,
        _: &PrivateKey,
        key: &Hash256,
    ) -> Result<SealedObject, Error> {
        self.state
            .read()
            .unwrap()
            .objects
            .get(key)
            .and_then(|o| o.sealed.clone())
            .ok_or_else(|| Error::Api(format!("object {key} not found")))
    }

    /// Mirrors `GET /objects/:key/hosts`: unique host keys from the
    /// object's current slabs, with host info attached where known.
    /// Hosts missing from the mock directory are omitted.
    pub(crate) async fn object_hosts(
        &self,
        _: &PrivateKey,
        key: &Hash256,
    ) -> Result<Vec<Host>, Error> {
        let state = self.state.read().unwrap();
        let sealed = state
            .objects
            .get(key)
            .and_then(|o| o.sealed.clone())
            .ok_or_else(|| Error::Api(format!("object {key} not found")))?;
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for slab in &sealed.slabs {
            for sector in &slab.sectors {
                if !seen.insert(sector.host_key) {
                    continue;
                }
                if let Some(h) = state.hosts.iter().find(|h| h.public_key == sector.host_key) {
                    out.push(Host {
                        public_key: h.public_key,
                        addresses: h.addresses.clone(),
                        country_code: h.country_code.clone(),
                        latitude: h.latitude,
                        longitude: h.longitude,
                        good_for_upload: h.good_for_upload,
                        rank: h.rank,
                    });
                }
            }
        }
        Ok(out)
    }

    pub(crate) async fn objects(
        &self,
        _: &PrivateKey,
        cursor: Option<ObjectsCursor>,
        limit: Option<usize>,
    ) -> Result<Vec<SealedObjectEvent>, Error> {
        let state = self.state.read().unwrap();
        let mut events: Vec<SealedObjectEvent> = state
            .objects
            .iter()
            .map(|(id, stored)| SealedObjectEvent {
                id: *id,
                deleted: stored.sealed.is_none(),
                updated_at: stored.updated_at,
                object: stored.sealed.clone(),
            })
            .collect();
        // Hash256 is not Ord; order by its raw bytes so the cursor has a
        // total order to compare against.
        let sort_key = |e: &SealedObjectEvent| (e.updated_at, *AsRef::<[u8; 32]>::as_ref(&e.id));
        events.sort_by_key(sort_key);
        if let Some(ObjectsCursor { after, id }) = cursor {
            let cursor = (after, *AsRef::<[u8; 32]>::as_ref(&id));
            events.retain(|e| sort_key(e) > cursor);
        }
        events.truncate(limit.unwrap_or(usize::MAX));
        Ok(events)
    }

    pub(crate) async fn pin_object(
        &self,
        _: &PrivateKey,
        object: &SealedObject,
    ) -> Result<(), Error> {
        let mut state = self.state.write().unwrap();
        if let Some(err) = &state.pin_object_error {
            return Err(Error::Api(err.clone()));
        }
        state.objects.insert(
            object.id(),
            StoredObject {
                sealed: Some(object.clone()),
                updated_at: Utc::now(),
            },
        );
        Ok(())
    }

    pub(crate) async fn delete_object(&self, _: &PrivateKey, key: &Hash256) -> Result<(), Error> {
        let mut state = self.state.write().unwrap();
        match state.objects.get_mut(key) {
            Some(stored) => {
                stored.sealed = None;
                stored.updated_at = Utc::now();
                Ok(())
            }
            None => Err(Error::Api(format!("object {key} not found"))),
        }
    }

    pub(crate) async fn slab(
        &self,
        _: &PrivateKey,
        slab_id: &Hash256,
    ) -> Result<PinnedSlab, Error> {
        self.state
            .read()
            .unwrap()
            .slabs
            .get(slab_id)
            .map(|s| PinnedSlab {
                version: s.version,
                id: s.id,
                encryption_key: s.encryption_key.clone(),
                min_shards: s.min_shards,
                sectors: s.sectors.clone(),
            })
            .ok_or_else(|| Error::Api(format!("slab {slab_id} not found")))
    }

    pub(crate) async fn pin_slabs(
        &self,
        _: &PrivateKey,
        slabs: &[SlabPinParams],
    ) -> Result<Vec<Hash256>, Error> {
        let mut state = self.state.write().unwrap();
        if state.pin_slabs_outages > 0 {
            state.pin_slabs_outages -= 1;
            return Err(Error::Api("503 unavailable".into()));
        }
        if let Some(err) = &state.pin_slabs_error {
            return Err(Error::Api(err.clone()));
        }
        Ok(slabs
            .iter()
            .map(|params| {
                let id = slab_id(params);
                state.slabs.insert(
                    id,
                    PinnedSlab {
                        version: params.version,
                        id,
                        encryption_key: params.encryption_key.clone(),
                        min_shards: params.min_shards,
                        sectors: params.sectors.clone(),
                    },
                );
                id
            })
            .collect())
    }

    pub(crate) async fn prune_slabs(&self, _: &PrivateKey) -> Result<(), Error> {
        let mut state = self.state.write().unwrap();
        let referenced: HashSet<Hash256> = state
            .objects
            .values()
            .filter_map(|o| o.sealed.as_ref())
            .flat_map(|sealed| sealed.slabs.iter().map(|s| s.digest()))
            .collect();
        state.slabs.retain(|id, _| referenced.contains(id));
        Ok(())
    }

    pub(crate) async fn account(&self, app_key: &PrivateKey) -> Result<Account, Error> {
        let state = self.state.read().unwrap();
        let pinned_size: u64 = state
            .slabs
            .values()
            .map(|s| (s.sectors.len() * SECTOR_SIZE) as u64)
            .sum();
        let pinned_data: u64 = state
            .slabs
            .values()
            .map(|s| (s.min_shards as usize * SECTOR_SIZE) as u64)
            .sum();
        Ok(Account {
            account_key: app_key.public_key(),
            max_pinned_data: u64::MAX,
            remaining_storage: u64::MAX - pinned_data,
            pinned_data,
            pinned_size,
            ready: true,
            app: App {
                id: Hash256::default(),
                name: "mock".to_string(),
                description: "mock indexer".to_string(),
                logo_url: None,
                service_url: None,
            },
            last_used: Utc::now(),
        })
    }

    pub(crate) fn shared_object_url(
        &self,
        app_key: &PrivateKey,
        object: &Object,
        valid_until: DateTime<Utc>,
    ) -> Result<Url, Error> {
        let mut url: Url = format!(
            "{SHARE_URL_SCHEME}://{MOCK_AUTHORITY}/objects/{}/shared",
            object.id()
        )
        .parse()?;

        let params = sign(app_key, &url, Method::GET, None, valid_until);
        url.set_fragment(Some(
            format!(
                "encryption_key={}",
                URL_SAFE.encode(object.data_key.as_ref())
            )
            .as_str(),
        ));

        let mut pairs = url.query_pairs_mut();
        for (key, value) in params {
            pairs.append_pair(key, value.as_str());
        }

        Ok(pairs.finish().to_owned())
    }

    pub(crate) async fn shared_object(&self, share_url: Url) -> Result<Object, Error> {
        if share_url.scheme() != SHARE_URL_SCHEME {
            return Err(Error::Format(format!(
                "invalid url scheme: expected {SHARE_URL_SCHEME}"
            )));
        }
        let data_key = match share_url.fragment() {
            Some(fragment) => {
                let fragment = fragment
                    .strip_prefix("encryption_key=")
                    .ok_or(Error::Format("missing encryption_key".into()))?;
                let mut out = [0u8; 32];
                match URL_SAFE.decode_slice(fragment, &mut out) {
                    Ok(32) => Ok(EncryptionKey::from(out)),
                    _ => Err(Error::Format(
                        "encryption key must be 32 bytes, base64url-encoded".into(),
                    )),
                }
            }
            None => Err(Error::Format("missing encryption_key".into())),
        }?;

        // ../objects/:id/shared
        let id: Hash256 = share_url
            .path_segments()
            .and_then(|segments| segments.rev().nth(1).map(str::to_string))
            .ok_or(Error::Format("invalid share url format".into()))?
            .parse()
            .map_err(|_| Error::Format("invalid object id".into()))?;

        let sealed = self
            .state
            .read()
            .unwrap()
            .objects
            .get(&id)
            .and_then(|o| o.sealed.clone())
            .ok_or_else(|| Error::Api(format!("object {id} not found")))?;

        Ok(Object {
            data_key,
            slabs: sealed.slabs,
            ..Default::default()
        })
    }
}

/// Derives a slab's id the same way the indexer does, from the fields covered
/// by [`Slab::digest`]. `offset` and `length` are outside the digest.
fn slab_id(params: &SlabPinParams) -> Hash256 {
    Slab {
        version: params.version,
        encryption_key: params.encryption_key.clone(),
        min_shards: params.min_shards,
        sectors: params.sectors.clone(),
        offset: 0,
        length: 0,
    }
    .digest()
}
