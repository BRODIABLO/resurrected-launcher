//! Catalog module: read and validate the release feed and release manifests,
//! returning typed product and release descriptions (including
//! [`crate::contract::ExpectedInventory`]). Wire format: `docs/specs/release-manifest.md`.
//!
//! Parsing is plain over bytes: no network, no filesystem. [`refresh`] is the
//! networked entry point; it downloads, validates and caches the feed and manifests,
//! in two phases ([`fetch`], then [`apply`]) that callers can run apart.
//! Missing, placeholder or unsupported data is a [`CatalogError`] and never
//! fabricates readiness. Path and hash rules come from [`crate::contract`]; this
//! module does not redefine them.
//!
//! [`news`] reads the separate, untrusted `news.json` (#80); it shares only the
//! public-HTTPS rule.

mod check;
mod error;
mod feed;
mod file_lists;
mod manifest;
pub mod news;
mod sync;

pub(crate) use check::https as public_https;
pub use error::CatalogError;
pub use feed::{
    old_launcher_size_note, Availability, Feed, FeedProduct, ReleasePointer, MAX_MANIFEST_SIZE,
    MAX_SCHEMA3_MANIFEST_SIZE,
};
pub(crate) use file_lists::{FileListKey, FileListPack, MAX_SCHEMA5_MANIFEST_SIZE};
pub use file_lists::{FileListManifest, FileListRef};
pub use manifest::{
    Archive, ArchiveFormat, CatalogManifest, Compatibility, GameBuild, LoaderBuild, Ownership,
    Pack, Platform, ReleaseManifest, ReleaseMetadata, ReleaseStatus, Saves, Setting,
};
pub use sync::{
    apply, fetch, manifest_identity, refresh, CachedSha, Fetch, Fetched, DEFAULT_FEED_URL,
    FEED_IDENTITY, MAX_FEED_SIZE,
};

/// Schema version of the release feed this launcher reads. Schema 2 is the toolkit
/// packager's old output and is incomplete for the safe-update contract (#6); a
/// newer schema means a launcher update is required.
pub const FEED_SCHEMA_VERSION: u32 = 3;

/// Release manifest schemas this launcher reads: 3 (one complete archive) and 4
/// (content-addressed packs, `docs/specs/release-packs.md`). Older is invalid; newer
/// means a launcher update is required.
pub const MANIFEST_SCHEMA_VERSIONS: std::ops::RangeInclusive<u32> = 3..=5;

#[cfg(test)]
mod save_format_tests;
#[cfg(test)]
mod tests;
