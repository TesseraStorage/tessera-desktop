//! Storage and account calls for Tessera Desktop.
//!
//! Signup and phrase login use the same billing routes and indexer approval
//! as the CLI. Uploads, downloads, moves and deletes go through
//! [`tessera_model::ObjectStore`], which [`SdkStore`] implements with the
//! Rust SDK.

mod identity;
mod io;
mod keychain;
mod sdk_store;
mod thumbs;

pub use identity::{
    connect_sdk, connect_sdk_until, indexer_url, login_with_phrase, signup, ClientError,
    SessionSecrets,
};
pub use keychain::{
    clear as clear_keychain, clear_within as clear_keychain_within, load as load_keychain,
    load_within as load_keychain_within, save as save_keychain,
    save_within as save_keychain_within, SavedSession, LOAD_TIMEOUT as KEYCHAIN_LOAD_TIMEOUT,
    SAVE_FAILED as KEYCHAIN_SAVE_FAILED, UNAVAILABLE as KEYCHAIN_UNAVAILABLE,
};
pub use sdk_store::SdkStore;
pub use thumbs::{jpeg_from_image, jpeg_from_video};
