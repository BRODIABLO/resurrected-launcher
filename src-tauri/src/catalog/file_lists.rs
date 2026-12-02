//! Schema-5 file-list references and inventory verification.

use std::collections::{BTreeMap, HashSet};

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::contract::{ErrorCode, ExpectedInventory, LauncherError, RelativePath, Sha256Digest};

use super::check::{self, each};
use super::manifest::{
    archive_pin, below_limit, check_pack_url, check_totals, invalid, member, pack_content_id,
    Archive, Ownership, Pack, RawArchive, RawPack, ReleaseManifest, ReleaseMetadata,
};
use super::CatalogError;

pub(crate) const MAX_SCHEMA5_MANIFEST_SIZE: u64 = 1024 * 1024;
const MAX_LIST_SIZE: u64 = 8 * 1024 * 1024;
const MAX_LIST_TOTAL: u64 = 64 * 1024 * 1024;
const MAX_PACKS: usize = 1024;
const MAX_FILES: u64 = 250_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileListRef {
    pub url: String,
    pub size: u64,
    pub sha256: Sha256Digest,
}

/// The verification inputs for list bytes, independent of the archive and release.
#[derive(Debug, PartialEq, Eq, Hash)]
pub(crate) struct FileListKey {
    digest: Sha256Digest,
    size: u64,
    content_id: String,
    file_count: u64,
    total_size: u64,
}

impl FileListRef {
    pub fn asset_name(&self) -> &str {
        self.url.rsplit('/').next().unwrap_or_default()
    }

    pub(crate) fn matches(&self, bytes: &[u8]) -> bool {
        bytes.len() as u64 == self.size
            && <[u8; 32]>::from(Sha256::digest(bytes)) == *self.sha256.as_bytes()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawFileListRef {
    url: String,
    size: Option<u64>,
    sha256: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawShippedDefault {
    path: String,
    previous_default_sha256: Option<Vec<Option<String>>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawList {
    #[allow(dead_code)] // Checked by check::parse.
    schema_version: u32,
    files: Vec<RawMember>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMember {
    path: String,
    size: Option<u64>,
    sha256: Option<String>,
}

pub(super) fn validate_defaults(
    raw: Option<Option<Vec<RawShippedDefault>>>,
) -> Result<BTreeMap<String, Vec<Sha256Digest>>, CatalogError> {
    let raw = match raw {
        None => Vec::new(),
        Some(Some(raw)) => raw,
        Some(None) => {
            return Err(CatalogError::Malformed(
                "shipped_defaults must be an array".into(),
            ))
        }
    };
    let mut defaults = BTreeMap::new();
    for (i, entry) in raw.into_iter().enumerate() {
        let field = format!("shipped_defaults[{i}]");
        let path = check::path(&format!("{field}.path"), entry.path)?;
        let hashes = each(
            &format!("{field}.previous_default_sha256"),
            entry.previous_default_sha256.unwrap_or_default(),
            check::digest,
        )?;
        if defaults
            .insert(path.as_str().to_uppercase(), hashes)
            .is_some()
        {
            return Err(invalid(field, "duplicate shipped default"));
        }
    }
    Ok(defaults)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileListPack {
    name: String,
    content_id: String,
    archive: Archive,
    file_count: u64,
    total_size: u64,
    pub(crate) list: FileListRef,
}

impl FileListPack {
    pub(crate) fn verification_key(&self) -> FileListKey {
        FileListKey {
            digest: self.list.sha256,
            size: self.list.size,
            content_id: self.content_id.clone(),
            file_count: self.file_count,
            total_size: self.total_size,
        }
    }

    pub(crate) fn with_inventory(&self, inventory: ExpectedInventory) -> Pack {
        Pack {
            name: self.name.clone(),
            content_id: self.content_id.clone(),
            archive: self.archive.clone(),
            inventory,
        }
    }

    fn parse(field: &str, raw: RawPack) -> Result<Self, CatalogError> {
        let name = check::ident(&format!("{field}.name"), raw.name)?;
        let id_field = format!("{field}.content_id");
        let content_id = raw
            .content_id
            .filter(|id| !id.bytes().all(|b| b == b'0'))
            .ok_or_else(|| CatalogError::PlaceholderVerification {
                field: id_field.clone(),
            })?;
        if content_id.len() != 64
            || !content_id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(invalid(id_field, "must be lowercase SHA-256 hex"));
        }
        let (file_count, total_size) = (raw.archive.file_count, raw.archive.total_size);
        if file_count == 0 {
            return Err(invalid(
                format!("{field}.archive.file_count"),
                "must be positive",
            ));
        }
        let archive_field = format!("{field}.archive");
        let archive = below_limit(&archive_field, archive_pin(&archive_field, raw.archive)?)?;
        check_pack_url(field, &content_id, &archive.url)?;
        let pin = raw
            .file_list
            .flatten()
            .ok_or_else(|| CatalogError::Malformed(format!("{field}: missing file_list object")))?;
        let url_field = format!("{field}.file_list.url");
        let url = check::https(&url_field, pin.url)?;
        if url.contains(['?', '#']) || !url.ends_with(&format!("/files-{content_id}.json")) {
            return Err(invalid(
                url_field,
                "must end with /files-<content_id>.json, with no query or fragment",
            ));
        }
        let size_field = format!("{field}.file_list.size");
        let size = check::size(&size_field, pin.size)?;
        if size > MAX_LIST_SIZE {
            return Err(invalid(size_field, "larger than the 8 MiB file-list limit"));
        }
        let sha256 = check::digest(&format!("{field}.file_list.sha256"), pin.sha256)?;
        Ok(Self {
            name,
            content_id,
            archive,
            file_count,
            total_size,
            list: FileListRef { url, size, sha256 },
        })
    }

    pub(crate) fn verify(&self, bytes: &[u8]) -> Result<Pack, LauncherError> {
        let field = self.list.asset_name();
        if !self.list.matches(bytes) {
            return Err(LauncherError::new(
                ErrorCode::VerificationFailed,
                format!(
                    "{field}: expected {} bytes with SHA-256 {}",
                    self.list.size, self.list.sha256
                ),
            ));
        }
        let raw = check::parse::<RawList>(bytes, 1..=1).map_err(|err| match err {
            CatalogError::UnsupportedSchema { found } => {
                CatalogError::Malformed(format!("{field}: unsupported file-list schema {found}"))
            }
            err => err,
        })?;
        let files = each("files", raw.files, |field, f| {
            member(field, f.path, f.size, f.sha256)
        })?;
        check_totals(field, self.file_count, self.total_size, &files)?;
        if pack_content_id(&files) != self.content_id {
            return Err(CatalogError::ArchiveInconsistent {
                field: format!("{field}.content_id"),
            }
            .into());
        }
        let inventory =
            ExpectedInventory::new(files, Vec::new()).map_err(CatalogError::Inventory)?;
        Ok(self.with_inventory(inventory))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FileListInventory {
    packs: Vec<FileListPack>,
    archive: Option<Archive>,
    empty_dirs: Vec<RelativePath>,
}

impl FileListInventory {
    pub(super) fn new(
        raw: Option<Vec<RawPack>>,
        archive: Option<RawArchive>,
        empty_dirs: Vec<RelativePath>,
    ) -> Result<Self, CatalogError> {
        let raw = raw.ok_or_else(|| CatalogError::Malformed("missing field packs".into()))?;
        if !(1..=MAX_PACKS).contains(&raw.len()) {
            return Err(invalid("packs", "must contain 1 to 1024 packs"));
        }
        ExpectedInventory::new(Vec::new(), empty_dirs.clone()).map_err(CatalogError::Inventory)?;
        let packs = each("packs", raw, FileListPack::parse)?;
        let mut names = HashSet::new();
        let mut ids = HashSet::new();
        let (mut bytes, mut count, mut size) = (0u64, 0u64, 0u64);
        for pack in &packs {
            if !names.insert(&pack.name) || !ids.insert(&pack.content_id) {
                return Err(invalid("packs", "duplicate pack name or content ID"));
            }
            // Individual lengths and pack count are already bounded.
            bytes += pack.list.size;
            count = count
                .checked_add(pack.file_count)
                .ok_or_else(|| invalid("packs", "aggregate file count overflows"))?;
            size = size
                .checked_add(pack.total_size)
                .ok_or_else(|| invalid("packs", "aggregate expanded size overflows"))?;
        }
        if bytes > MAX_LIST_TOTAL || count > MAX_FILES {
            return Err(invalid(
                "packs",
                "file-list byte or member count limit exceeded",
            ));
        }
        let archive = archive
            .map(|a| {
                for (field, matches) in [
                    ("file_count", a.file_count == count),
                    ("total_size", a.total_size == size),
                ] {
                    if !matches {
                        return Err(CatalogError::ArchiveInconsistent {
                            field: format!("archive.{field}"),
                        });
                    }
                }
                below_limit("archive", archive_pin("archive", a)?)
            })
            .transpose()?;
        Ok(Self {
            packs,
            archive,
            empty_dirs,
        })
    }
}

/// Compact metadata and the references required to resolve its complete inventory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileListManifest {
    pub(super) metadata: ReleaseMetadata,
    pub(super) inventory: FileListInventory,
    pub(super) previous_defaults: BTreeMap<String, Vec<Sha256Digest>>,
}

impl FileListManifest {
    pub fn references(&self) -> impl Iterator<Item = &FileListRef> {
        self.inventory.packs.iter().map(|p| &p.list)
    }

    pub fn resolve(
        self,
        mut read: impl FnMut(&FileListRef) -> Result<Vec<u8>, LauncherError>,
    ) -> Result<ReleaseManifest, LauncherError> {
        self.resolve_packs(|p| p.verify(&read(&p.list)?))
    }

    pub(crate) fn resolve_packs(
        self,
        load: impl FnMut(&FileListPack) -> Result<Pack, LauncherError>,
    ) -> Result<ReleaseManifest, LauncherError> {
        let packs: Vec<Pack> = self
            .inventory
            .packs
            .iter()
            .map(load)
            .collect::<Result<_, _>>()?;
        let files = packs
            .iter()
            .flat_map(|p| p.inventory.files())
            .cloned()
            .collect();
        let inventory = ExpectedInventory::new(files, self.inventory.empty_dirs)
            .map_err(CatalogError::Inventory)?;
        let owners: BTreeMap<_, _> = inventory
            .files()
            .iter()
            .map(|f| {
                let key = f.path.as_str().to_uppercase();
                let kind = if self.previous_defaults.contains_key(&key) {
                    Ownership::ShippedDefault
                } else {
                    Ownership::Managed
                };
                (key, kind)
            })
            .collect();
        if self
            .previous_defaults
            .keys()
            .any(|k| !owners.contains_key(k))
        {
            return Err(invalid("shipped_defaults", "must refer to inventory members").into());
        }
        Ok(ReleaseManifest {
            metadata: self.metadata,
            archive: self.inventory.archive,
            packs,
            inventory,
            owners,
            previous_defaults: self.previous_defaults,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::CatalogManifest;
    use crate::contract::ExpectedFile;
    use serde_json::{json, Value};
    use std::path::Path;

    fn fixture(path: &str) -> Vec<u8> {
        std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../fixtures/catalog/file-lists")
                .join(path),
        )
        .unwrap()
    }

    fn compact(bytes: &[u8]) -> Result<FileListManifest, CatalogError> {
        match CatalogManifest::parse_for_launcher(bytes, "0.3.0")? {
            CatalogManifest::FileLists(m) => Ok(m),
            _ => panic!("schema-5 fixture expected"),
        }
    }

    fn pin(list: &mut Value, id: &str, bytes: &[u8]) {
        list["url"] = json!(format!(
            "https://fixtures.example.org/lists/files-{id}.json"
        ));
        list["size"] = json!(bytes.len());
        list["sha256"] = json!(format!("{:x}", Sha256::digest(bytes)));
    }

    fn serve(pin: &FileListRef) -> Result<Vec<u8>, LauncherError> {
        Ok(fixture(&format!("lists/{}", pin.asset_name())))
    }

    #[test]
    fn schema_five_resolves_exact_members_and_keeps_release_owned_defaults() {
        let bytes = fixture("valid/sequence-r1.json");
        assert!(matches!(
            CatalogManifest::parse_for_launcher(&bytes, "0.2.0"),
            Err(CatalogError::LauncherTooOld { .. })
        ));
        let m = compact(&bytes).unwrap().resolve(serve).unwrap();
        let path = RelativePath::new("D2RLOADER/config/d2rloader.toml").unwrap();
        assert_eq!(m.inventory.files().len(), 11);
        assert_eq!(m.ownership_of(&path), Ownership::ShippedDefault);
        let companion = compact(&fixture("valid/companion.json"))
            .unwrap()
            .resolve(serve)
            .unwrap();
        assert_eq!(companion.ownership_of(&path), Ownership::Managed);
        let policy = compact(&fixture("valid/policy-only-r4.json"))
            .unwrap()
            .resolve(serve)
            .unwrap();
        let empty = RelativePath::new("Synth.mpq/data/local/lng/strings/empty.json").unwrap();
        assert_eq!(policy.ownership_of(&empty), Ownership::ShippedDefault);
        assert_eq!(
            policy.previous_default_hashes(&empty)[0].to_string(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn schema_five_rechecks_exact_bytes_before_list_content() {
        for (case, code) in [
            ("identity-mismatch", ErrorCode::MetadataInvalid),
            ("duplicate-key", ErrorCode::MetadataInvalid),
            ("unknown-field", ErrorCode::MetadataInvalid),
            ("bad-size-and-digest", ErrorCode::VerificationFailed),
        ] {
            let mut doc: Value =
                serde_json::from_slice(&fixture("valid/sequence-r1.json")).unwrap();
            let pack = &mut doc["packs"][3];
            let id = pack["content_id"].as_str().unwrap().to_owned();
            let bad = if code == ErrorCode::VerificationFailed {
                b"not JSON".to_vec()
            } else {
                let bytes = fixture(&format!("invalid/{case}.json"));
                pin(&mut pack["file_list"], &id, &bytes);
                bytes
            };
            let expected = format!("files-{id}.json");
            let m = compact(&serde_json::to_vec(&doc).unwrap()).unwrap();
            let err = m
                .resolve(|pin| {
                    if pin.asset_name() == expected {
                        Ok(bad.clone())
                    } else {
                        serve(pin)
                    }
                })
                .unwrap_err();
            assert_eq!(err.code, code, "{case}: {err:?}");
        }
    }

    #[test]
    fn schema_five_combines_paths_before_exposing_any_inventory() {
        for case in ["case-collision", "ancestor-collision"] {
            let mut doc: Value =
                serde_json::from_slice(&fixture("valid/sequence-r1.json")).unwrap();
            let bad = fixture(&format!("invalid/{case}.json"));
            let list: Value = serde_json::from_slice(&bad).unwrap();
            let files: Vec<ExpectedFile> = serde_json::from_value(list["files"].clone()).unwrap();
            let id = pack_content_id(&files);
            let pack = &mut doc["packs"][4];
            pack["content_id"] = json!(id);
            pack["archive"]["url"] = json!(format!("https://fixtures.example.org/pack-{id}.7z"));
            pin(&mut pack["file_list"], &id, &bad);
            let expected = format!("files-{id}.json");
            let m = compact(&serde_json::to_vec(&doc).unwrap()).unwrap();
            let err = m
                .resolve(|pin| {
                    if pin.asset_name() == expected {
                        Ok(bad.clone())
                    } else {
                        serve(pin)
                    }
                })
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::MetadataInvalid, "{case}: {err:?}");
            assert!(err.message.contains("file list:"), "{err:?}");
        }
        let mut doc: Value = serde_json::from_slice(&fixture("valid/sequence-r1.json")).unwrap();
        doc["empty_dirs"] = json!(["d2rloader/config"]);
        let err = compact(&serde_json::to_vec(&doc).unwrap())
            .unwrap()
            .resolve(serve)
            .unwrap_err();
        assert!(err.message.contains("file list:"), "{err:?}");
        doc["empty_dirs"] = json!([]);
        doc["shipped_defaults"]
            .as_array_mut()
            .unwrap()
            .push(json!({"path": "nonmember.txt"}));
        let err = compact(&serde_json::to_vec(&doc).unwrap())
            .unwrap()
            .resolve(serve)
            .unwrap_err();
        assert!(
            err.message.contains("must refer to inventory members"),
            "{err:?}"
        );
    }

    #[test]
    fn schema_five_checks_descriptor_and_document_bounds_before_download() {
        let bytes = fixture("valid/sequence-r1.json");
        let mut padded = bytes.clone();
        padded.resize(MAX_SCHEMA5_MANIFEST_SIZE as usize, b' ');
        assert!(compact(&padded).is_ok());
        padded.push(b' ');
        assert!(compact(&padded).is_err());

        let mut doc: Value = serde_json::from_slice(&bytes).unwrap();
        doc["packs"][0]["file_list"]["size"] = json!(MAX_LIST_SIZE);
        assert!(compact(&serde_json::to_vec(&doc).unwrap()).is_ok());
        doc["packs"][0]["file_list"]["size"] = json!(MAX_LIST_SIZE + 1);
        assert!(compact(&serde_json::to_vec(&doc).unwrap()).is_err());
        doc = serde_json::from_slice(&bytes).unwrap();
        doc["packs"][0]["archive"]["file_count"] = json!(MAX_FILES);
        assert!(compact(&serde_json::to_vec(&doc).unwrap()).is_err());

        // Unique assets, each within bounds, can still add up to too much.
        let pack = doc["packs"][0].clone();
        doc["packs"] = json!((1..=9)
            .map(|i| {
                let id = format!("{i:064x}");
                let mut p = pack.clone();
                p["name"] = json!(format!("pack-{i}"));
                p["content_id"] = json!(id);
                p["archive"]["url"] = json!(format!("https://fixtures.example.org/pack-{id}.7z"));
                p["archive"]["file_count"] = json!(1);
                p["file_list"]["url"] =
                    json!(format!("https://fixtures.example.org/files-{id}.json"));
                p["file_list"]["size"] = json!(MAX_LIST_SIZE);
                p
            })
            .collect::<Vec<_>>());
        assert!(compact(&serde_json::to_vec(&doc).unwrap()).is_err());
        doc["packs"].as_array_mut().unwrap().pop();
        assert!(compact(&serde_json::to_vec(&doc).unwrap()).is_ok());

        doc["files"] = Value::Null;
        assert!(matches!(
            compact(&serde_json::to_vec(&doc).unwrap()),
            Err(CatalogError::Malformed(_))
        ));
    }
}
