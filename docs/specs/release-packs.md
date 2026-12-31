# Release manifest schema 4: content-addressed packs

Status: implemented in launcher 0.2.0. Launcher: [#295](https://github.com/Project-Resurrected/resurrected-launcher/issues/295). Packager: [Project-Resurrected/d2rAI-toolkit#352](https://github.com/Project-Resurrected/d2rAI-toolkit/issues/352). Product: [Project-Resurrected/pd2-resurrected#2427](https://github.com/Project-Resurrected/pd2-resurrected/issues/2427). Shared fixtures and the reference implementation of the content identity: [`fixtures/catalog/packs/`](../../fixtures/catalog/packs/README.md).

Schema 4 splits a release's payload into packs: 7z archives that each hold a fixed set of the release's files, so an update or repair downloads only the packs whose files it needs, and an unchanged pack is reused across releases by URL. Everything not stated here is as in [schema 3](release-manifest.md).

The proposed [schema-5 contract](release-file-lists.md) uses the same pack content identity and archive format.

## Summary of decisions

| Topic | Decision |
| --- | --- |
| Versioning | New manifest `schema_version: 4`. Schema 3 stays valid and unchanged, with its required `archive`. |
| Feed | Unchanged: `schema_version: 3`, same fields. Its `manifest_url` may point at a schema-4 manifest. |
| Inventory | `files` is still the complete target inventory (`path`, `size`, `sha256`, `ownership`, optional `previous_default_sha256`). |
| Membership | Each file has a required `pack`: the index of its pack in `packs`. Exactly-once holds by construction. |
| Content identity | `content_id` = lowercase hex SHA-256 of `"d2r-pack-content-v1\n"` + one `path TAB size TAB sha256 LF` line per member, sorted by the UTF-8 bytes of `path`. |
| Asset name | `pack-<content_id>.7z`, the last segment of the pack URL. |
| Reuse | A pack URL may be an asset of any earlier release tag, including releases a player skipped. |
| Complete archive | Optional in schema 4. A pack-only release is valid. |
| Size limit | Every archive in a schema-4 manifest is smaller than 2 GiB (GitHub's per-asset limit). The packager's own limit is lower and configurable, 1 GiB by default. |

## Versioning and old launchers

### What an old launcher does

Launchers up to 0.1.9 (main at 3608e5f) read only schema 3. From the code:

| Case | Path | Result |
| --- | --- | --- |
| Manifest with `schema_version: 4` | `check::parse` reads `schema_version` from an untyped `Value` before the typed parse (`src-tauri/src/catalog/check.rs:24-31`). `UnsupportedSchema { found: 4 }` maps to `launcher_update_required` (`error.rs:92-94`). | "A launcher update is required", whatever the manifest's shape. Confirmed with this repo's `validate-release` on `fixtures/catalog/packs/valid/sequence-r3.json`: `release metadata schema 4 is newer than this launcher supports (3); a launcher update is required`. |
| Feed with `schema_version: 4` | `Feed::parse` uses the same `check::parse` (`feed.rs:78-80`). The feed error aborts the whole refresh (`sync.rs:100`). | `launcher_update_required` for every product at once. The cache is unchanged. That is why the feed format does not change. |
| Feed `manifest_size` above 8 MiB (any schema) | `Feed::parse` rejects it with `InvalidField` (`products[i].recommended.manifest_size: larger than the 8 MiB manifest limit`, `feed.rs:139-144` at launcher-v0.1.9), which is `metadata_invalid`. The feed error aborts the refresh before any manifest is fetched (`sync.rs:100`), so the manifest's schema is never read. | Every product at once shows a generic error, never `launcher_update_required`. 0.1.7 to 0.1.9: "The latest <product> release information couldn't be read · Try again later" (`src/product/format.ts:152`). 0.1.2 to 0.1.6: "Offline · <version> · can't check for updates" for an installed product (`src/product/ProductPage.tsx:538` at launcher-v0.1.2, `:584` at launcher-v0.1.6), and an empty offline page for a product neither installed nor cached. The cache is unchanged, so installed and cached releases keep working, but no product gets updates. The launcher's own self-update (`latest.json`) does not use the feed and still works. |
| `min_launcher_version` above the launcher, schema 3 shape | `RawManifest` is `deny_unknown_fields` (`manifest.rs:286-287`). The typed parse (`check.rs:37`) runs before `validate`, which is where `min_launcher_version` is compared (`manifest.rs:406-411`). | Shows "update required" only when every key is known. A schema-3 manifest carrying `packs` or `pack` fails first as `Malformed`, which is `metadata_invalid` (`fixtures/catalog/packs/invalid/schema-3-with-packs.json`: `unknown field packs`). So `min_launcher_version` alone cannot gate new keys, and pack fields need a schema bump. |

From 0.1.6 on (#277, commit 2224d80), a product whose manifest fails stays apart from the other products. The failure is recorded per product (`sync.rs:116-122`), the feed keeps that product's previously cached pointer (`sync.rs:155-157`, `189-194`), and the product page shows the update requirement (`src/product/format.ts:150`, since 0.1.7, #272). The old launcher never caches the schema-4 manifest, so it can never install from it. It keeps offering the last schema-3 release it cached.

### Rules

1. A schema-4 manifest has `schema_version: 4`. A launcher that implements this spec accepts manifests with schema 3 and schema 4, and feeds with schema 3 only. Today one constant (`SCHEMA_VERSION`, `catalog/mod.rs:37`) checks both feed and manifest in `check::parse`, so the implementation must split it. The toolkit has the same issue: `CATALOG_SCHEMA` covers both documents in `release/package_release.py`.
2. On launcher 0.2.0, a manifest with schema 5 or higher is `launcher_update_required`. A manifest with schema 2 or lower stays `metadata_invalid`, whether the key is spelled `schema_version` or `schemaVersion` (the old launcher reads both spellings).
3. A schema-4 manifest carries every schema-3 field with the same rules, optional fields included (`save_format_version`, `unnumbered_compatible_releases`, `pe_timestamp`, `loader_builds`, `release_notes_header_image`). Every launcher that reads schema 4 also parses them, so the schema-3 rollout gates on those fields (#213, #290) do not apply inside schema 4.
4. `min_launcher_version` in a schema-4 manifest is at least 0.2.0, the first launcher release that reads schema 4. Old launchers never reach this check (see above). It protects launchers that read schema 4 from later additions.
5. The packager emits schema 3 unchanged in legacy mode (no packs) and schema 4 only in pack mode. A schema-4 manifest without `packs` is invalid, so the mode cannot be ambiguous.

### Publication order

1. Release the launcher that reads schema 4, and let players self-update (owner approval).
2. The owner decides when a product's first schema-4 release goes out. From then on, players on older launchers see "update the launcher" for that product and keep its last schema-3 release.
3. Upload the release's new pack assets, the optional complete archive and `release-manifest.json` to the product's release tag. Never overwrite an existing asset.
4. Verify that every pack URL the manifest references, reused ones on earlier tags included, is published with the expected `size` and `sha256`: by the host's asset API digest where available, otherwise by downloading it. A reused pack must not need a full re-download on a routine release. Run `validate-release` from a launcher that reads schema 4, with each newly built pack archive, and `--reused <content_id>...` for the reused packs verified above, so every pack is accounted for without downloading the reused ones again.
5. Replace `feed.json` last. If you stop earlier, the old feed still points at a complete release.

## Manifest changes

```json
{
  "schema_version": 4,
  "...": "every schema-3 field before install_root, unchanged",
  "install_root": "mods/Synth",
  "packs": [
    { "name": "core",
      "content_id": "d0336dde935955176ad5ce50e010361ac12d55aee3bbb3a140af7354be6f2cf0",
      "archive": { "url": "https://github.com/synpoox/example-mod/releases/download/v1.0.0/pack-d0336dde935955176ad5ce50e010361ac12d55aee3bbb3a140af7354be6f2cf0.7z",
                   "format": "7z", "size": 1608, "sha256": "982d...7671",
                   "file_count": 4, "total_size": 4413 } }
  ],
  "files": [
    { "path": "Synth.mpq/modinfo.json", "size": 61, "sha256": "12e7...cae4",
      "ownership": "managed", "pack": 0 }
  ],
  "empty_dirs": ["d2rloader/patches"],
  "...": "compatibility and saves unchanged"
}
```

| Field | Rule |
| --- | --- |
| `archive` | Optional: absent or `null` means a pack-only release. When present, it has the schema-3 rules (`file_count` and `total_size` cover all of `files`), plus `size` below 2 GiB. It keeps the schema-3 layout, `empty_dirs` included, and is for manual installs only. When `packs` is present, which is always in schema 4, the launcher never selects the complete archive itself: not for a fresh install, not when it would be smaller, and not as a fallback for missing or failing packs (#295). |
| `packs` | Required, non-empty. Each entry is `{name, content_id, archive}`. The order is free. The packager writes packs sorted by `name`, so its output is deterministic. |
| `packs[].name` | The stable group name, informational only: 1-64 of `a-z 0-9 . _ -`, starting with a letter or digit (the `product_id` rules). Unique within the manifest. Not part of the identity: renaming a group changes no pack. A group split for size gets numbered names (`art-act1.1`, `art-act1.2`), assigned deterministically by the packager. |
| `packs[].content_id` | 64 lowercase hex digits: the content identity of the pack's members (below). It is compared as a string with the computed lowercase value, not parsed as a digest, so uppercase or any other form is `content-id-mismatch`. All zeros or missing is a placeholder. |
| `packs[].archive` | The same object and rules as the complete `archive`. `file_count` and `total_size` cover this pack's members. `url` follows the HTTPS URL rules. It has no query (`?`) and no fragment (`#`), and it ends with `/pack-<content_id>.7z`, compared byte for byte with no percent-decoding. `format` is `7z`. `size` and `sha256` are the real bytes of that asset, and `size` is below 2 GiB. |
| `files[].pack` | Required integer: the index of the file's pack in `packs`. |

Why a per-file index. Each file has exactly one `pack` field, so "exactly one pack per file" cannot fail: no file can be listed twice or left out. A per-pack file list would repeat every path. PD2R's 0.1.0-alpha manifest averages 186 bytes per file entry as compact JSON (216 bytes indented) with 62-character paths. At PD2R's expected ~29.7k files, a per-pack list adds about 1.9 MB of repeated paths, an index adds about 0.3 MB (`,"pack":12`), and a name reference would add about 0.5 MB. The index is the smallest, and the validation stays an O(n) range check.

## Content identity

The bytes hashed for a pack:

```text
"d2r-pack-content-v1" LF
then, for each member file, in ascending order of the UTF-8 bytes of its path:
    path TAB size TAB sha256 LF
```

- `path` is the file's `path` string from `files`, as UTF-8: `/` separators, relative to `install_root`, case as written. No Unicode normalization, no case folding, no leading `./`. Paths are already unique ignoring case and contain no control characters (schema 3), so the order is total and TAB and LF cannot occur inside a field.
- Sort by raw UTF-8 bytes, which is the same as code-point order. Not UTF-16 order (the default string order in JavaScript, C# and Java), not locale order, not case-insensitive. The vector `non-ascii-utf8-not-utf16-order` breaks a UTF-16 sort. Upper case sorts before lower case (`B.txt` before `a-b`), and `a-b` < `a.b` < `a.txt` < `a/b`.
- `size` is the file size in decimal ASCII, with no sign and no leading zeros (`0` for an empty file).
- `sha256` is the file's SHA-256 as 64 lowercase hex digits. Uppercase input is lowercased first.
- Every line ends with LF (0x0A), the last line included. There is no CR and no BOM.
- `content_id` is the SHA-256 of those bytes, as 64 lowercase hex digits.

The identity covers only paths, sizes and file hashes. It ignores timestamps, archive entry order, compression settings, the archive's own bytes, `ownership`, the group name, the release and `install_root`. Members of a pack that has not changed keep their `content_id` from release to release.

Worked example (`r1-core` in `identity-vectors.json`):

```text
d2r-pack-content-v1
Synth.mpq/data/local/lng/strings/empty.json	0	e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855
Synth.mpq/modinfo.json	61	12e703bcca87d1087ad9a4f5fff6a3ffe3c0c05b288b638cb19a04332533cae4
d2rloader/config/d2rloader.toml	256	22d08806747c083139b3e9d7b7d8aa5163d300a24d2c45764ef4f598d7e9fc42
d2rloader/plugins/synth-core.dll	4096	f865898e55e5fcc201b39068c6b558a64fcfa0682089aa519bc59aa0de490fbb
```

`content_id` = `d0336dde935955176ad5ce50e010361ac12d55aee3bbb3a140af7354be6f2cf0`. The reference implementation is `fixtures/catalog/packs/pack_identity.py` (`canonical`, `content_id`).

## Pack archive layout

- 7z. Compression and entry order are the packager's choice. Packs do not need reproducible bytes, because `sha256` names the exact asset.
- The layout matches the complete archive: one top-level folder, the `install_root` folder (`Synth/`), with member paths below it. Unpacking every pack into `mods/` yields the release without its `empty_dirs`. The launcher can reuse `ExpectedInventory::listing_mismatches` and extraction with a per-pack inventory (the pack's files, no empty dirs).
- Entries: exactly the pack's member files, each with its manifest size, and after extraction its manifest SHA-256. Directory entries are allowed only for the top folder and the ancestors of members. Nothing else is allowed: no other file, no empty directory, no second top-level entry, no tree at the archive root.
- `empty_dirs` belong to no pack. The launcher creates them from the manifest when it applies the release.
- Zero-byte files are ordinary members (listed with size 0, SHA-256 of empty input).
- At least one member per pack. There is no limit on member count beyond the manifest size limit.
- Because the top folder is part of the archive, a pack is reusable only while `install_root` stays the same. The packager never reuses a pack across an `install_root` change. A launcher would find the wrong folder in the listing check, reject the pack, and change nothing.

## Validation (launcher and packager)

Each rule has a fixture in `fixtures/catalog/packs/invalid/`, named `<rule>.json` or `<rule>_<variant>.json`, with that defect only. A manifest with several defects may be reported under any of their classes. Tests that assert the exact rule use only these single-defect fixtures. The suggested launcher class follows the existing [rejection classes](release-manifest.md#rejection-classes). Every class maps to `metadata_invalid`.

| Rule | Fixture | `CatalogError` |
| --- | --- | --- |
| Schema 4 without `packs` | `packs-missing` | `Malformed` |
| `packs` empty | `packs-empty` | `InvalidField` |
| A file without `pack` (missing membership) | `pack-missing` | `Malformed` |
| `pack` not an index into `packs` (unknown pack) | `pack-unknown` | `InvalidField` |
| The same path twice, so it would sit in two packs: the existing duplicate rule, ignoring case | `duplicate-path` | `Inventory` |
| A pack with no member file | `pack-empty` | `InvalidField` |
| Duplicate pack name | `pack-name-duplicate` | `InvalidField` |
| Pack name outside the `product_id` rules | `pack-name-invalid` | `InvalidField` |
| `content_id` differs from the identity of its members, as a string (uppercase included: `content-id-mismatch_uppercase`) | `content-id-mismatch` | `ArchiveInconsistent` |
| `content_id` missing or all zeros | `content-id-placeholder` | `PlaceholderVerification` |
| Pack `archive.size`/`sha256` missing, zero or placeholder | `pack-archive-placeholder` | `PlaceholderVerification` |
| Pack `file_count`/`total_size` differ from its members (64-bit overflow counts as different) | `pack-totals` | `ArchiveInconsistent` |
| Complete `archive` totals differ from `files` | `archive-totals` | `ArchiveInconsistent` |
| Pack URL fails the HTTPS URL rules | `pack-url-not-https` | `NotHttps` |
| Pack URL has a query or fragment, or does not end with `/pack-<content_id>.7z` byte for byte (`pack-asset-name_query`) | `pack-asset-name` | `InvalidField` |
| Pack `format` not `7z` | `pack-format` | `Malformed` |
| Any archive `size` of 2 GiB (2,147,483,648) or more | `pack-too-large` | `InvalidField` |
| Unsafe path (existing `RelativePath` rules) | `unsafe-path` | `UnsafePath` |
| Schema 3 carrying `packs`/`pack`, even as `null` (legacy stays strict; `_null`, `_pack-null`) | `schema-3-with-packs` | `Malformed` |

The summed totals stay consistent by construction: every file is in exactly one pack, and each pack's totals equal its members, so the packs' `file_count` values add up to `files.length` and their sizes to the inventory total. The existing schema-3 rules still apply in full: placeholders, URLs, paths, ownership, `previous_default_sha256`, compatibility and saves.

Checks on the archive bytes run where the bytes are. The packager runs them before publishing, and the launcher after downloading and before it applies anything. They are: the archive `size` and SHA-256 match; the 7-Zip listing equals the pack's exact membership under the top folder (`listings/` holds a valid listing and one per failure); each extracted file matches its manifest size and SHA-256. A failure is `verification_failed` or `unsafe_archive_entry`, as for the complete archive today. Nothing is applied.

Packager-only rules:

- Its archive size limit is configurable, 1 GiB by default, and must stay below 2 GiB. Splitting is decided on uncompressed member sizes only: members in path order (the identity's sort) fill numbered parts up to a configurable uncompressed budget. It never depends on compressed size, so a 7-Zip version or setting change cannot reshuffle membership and lose reuse. If a built part still reaches the archive limit, the packager fails and the budget is lowered in config; it does not re-split on compressed size.
- The published manifest is at most 64 MiB for schema 4 (`MAX_MANIFEST_SIZE`, the feed's `manifest_size` cap) and at most 8 MiB for schema 3 (`MAX_SCHEMA3_MANIFEST_SIZE`, checked on the downloaded bytes, because the schema is known only then). Emit compact JSON for large products. A schema-4 manifest above 8 MiB is allowed: players must update to 0.2.0 before any pack release anyway. The packager may print a non-failing warning above 8 MiB, because launchers up to 0.1.9 then show a generic error for every product (see risks).
- To reuse a pack, copy the earlier manifest's pack `archive` object verbatim (`url`, `size`, `sha256`) when the `content_id` and `install_root` are equal, and only after downloading or otherwise verifying that the asset still has that size and SHA-256. Never re-upload, overwrite or delete an asset that any published manifest references. When a prior asset is unavailable, fail, or rebuild the pack from verified inputs and upload it under the current tag. That gives a new URL with the same `content_id`.

## Launcher use (informational; the next #295 lane)

Releases are compared by `content_id`. Two packs with equal `content_id` hold identical files, so if the installed files verify, nothing is downloaded. A planner requests the unique packs that contain at least one missing or changed file it needs. It verifies each pack as above, and extracts only what it needs from a verified pack. The pack's asset identity is `(url, size, sha256)`. Immutability (`release_changed`) is unchanged.

Pack extraction only stages files. Ownership, shipped-default preservation (`previous_default_sha256` included), backups, removals and the transactional apply are exactly schema 3's.

Temporary disk and the pack cache (as implemented in #297). Verified packs are kept in `<product root>.resurrected-packs/<sha256>.7z` so a retry after a failure or crash reuses them. The download figure shown before and during an operation counts a cached pack as reused when its size matches, without hashing it; the download step hashes it once before it is used, and downloads it again if it fails (#298). Temporary disk is at most the needed packs' sizes plus their staged members, which is never more than schema 3's archive plus staging. Each operation's download step first deletes every cached entry its plan does not reuse, so the cache holds at most the packs of the last attempted operation. The next committed operation on that product removes the cache, uninstall included. A cache is left only beside a product root the launcher never operates on again, for example after the D2R location changes. The launcher does not remove it then (#298): installed records stay per D2R location (#270), so the player can switch back and the next operation there reuses or removes the cache, and the launcher has no record of which roots are abandoned for good. Deciding that would need new state. Until then the player can delete the `.resurrected-packs` folder by hand; it holds only downloaded packs.

### Installed-file record (#300)

Like Steam and Battle.net, an update does not re-hash an unchanged install. For each installed product root the launcher keeps a record in State, `installed-files/<sha256 of the root's folder key>.json`: the installed release (`release_id`, manifest SHA-256), the product root, and per managed or shipped-default file the SHA-256 with the size and modified time (nanoseconds) the file had when it was hashed. An entry is written only when the size and time were the same before and after hashing, and (git's racy-time rule) the modified time is at least 3 s older than the start of the hash. A file modified just before it was read is hashed again on the next plan. That covers coarse clocks such as FAT32's 2 s, exFAT's and network shares': a same-size write in the same tick right after the hash would otherwise keep the stamp. Sizes and times always come from a stat of the file itself, never from directory-listing data, which NTFS can leave stale, for example for a hard link written through another name.

- **Use.** Install over an existing release, update (schema 3 or 4, packs or complete archive, skipped versions included) and a no-op plan take a recorded hash when the file's size and modified time match; any other file is hashed as before. Every inspection of an operation (the player's, the one the operation starts with, and the recheck before the first live change) reads only file times when nothing changed. Live verification after activation hashes the files the operation moved into place and those it moved to backup; a file it left in place is trusted by its size and time. Downloaded packs, archives and staged files are always fully hashed.
- **Repair never uses it.** Repair hashes every file at inspection, at the recheck and at live verification, and its commit rewrites the record. So an edit that keeps a file's size and modified time is missed by an update (and kept, or replaced only when the release changes that file) but found by Repair. Steam's update has the same limit; its "Verify integrity" is the Repair equivalent.
- **Trust.** The record counts only for the verified installed release at the selected D2R location, the same `release_id` and manifest SHA-256, and the same product root (case-insensitive folder key). A missing, unreadable, corrupt or mismatched record counts as no record and is never an error.
- **Without a record** (first update after upgrading the launcher, a manual install, another D2R location) the first inspection hashes every file once. It writes the record only when the product's installed release is verified and at this D2R location (an Install or Adopt inspection of a manual install can write none), and only then takes the operation lock, without waiting and without creating the lock file, and with no journal pending. So an inspection that cannot write a record never blocks the player's click. Later inspections read file times and hash only files that changed since the record. Any inspection that hashed a file anew (edited, touched, or left out by the racy-time rule) rewrites the record the same way, when the lock is free, no journal is pending and the record is still the one it planned from, so the next plan reads only file times again.
- **Invalidation.** The record is deleted right before the first live change (after staging verifies, and before uninstall or adopt start), so a rollback, crash or failed verification leaves no record and the next plan hashes everything. A successful commit rewrites it from what live verification read; uninstall leaves none. A cancelled download keeps it, since nothing live changed. Crash recovery that rolls back or forward deletes it again. It is written atomically.
- **Hashing.** Where a full hash is needed (no record, Repair, staging, moved files), files are hashed by up to `min(8, cores)` threads. Results and errors are the same as a sequential hash: a file that fails is hashed again in order so the first error wins.
- **Pre-click update size.** The product page shows `<release> available · <n> to download` from an inspection with `record_only: true` (an optional `OperationRequest` field). It reads file times and hashes only the files that changed since the record (an edited loot filter, say), holds no State lock while it does, does not touch the pack cache, and is refused, having read nothing, when there is no record to trust; the page then shows no figure. The Update click and Play never wait for it.
- **Limits.** The record trusts the file system's modified time: a same-size edit that keeps it (a deliberate restore of the old time) is missed by update and found by Repair.


## Fixtures

[`fixtures/catalog/packs/`](../../fixtures/catalog/packs/README.md): a pack-only release, packs plus the complete archive, a three-release sequence with cross-release reuse, one invalid manifest per rule, archive listings, and `identity-vectors.json`. `py -3 fixtures/catalog/packs/pack_identity.py` checks them all.

## Not established / risks

- **Launchers 0.1.2 to 0.1.5 lose every product's updates until they update themselves.** Before #277 (2224d80, first in launcher-v0.1.6), one product's failing manifest failed the whole refresh, so a schema-4 PD2R manifest freezes the cached metadata of every product on those launchers. Nothing is mis-installed. Before 0.1.7 (#272, `CHANGELOG.md:30`), a launcher that needed updating told the player they were offline instead. The current code cannot fix these old launchers. The launcher's own self-update notice is their only path forward.
- **A manifest above 8 MiB shows a generic error on launchers up to 0.1.9.** From 0.2.0 the limit is 64 MiB for schema 4 (#302). Launchers up to 0.1.9 check the feed's `manifest_size` against 8 MiB while parsing the feed (`feed.rs:139-144`), before they read the manifest's schema, and a failure there rejects the whole feed. Every product then shows a generic error, not "update the launcher": "release information couldn't be read" on 0.1.7 to 0.1.9, "Offline · <version> · can't check for updates" (or an empty offline page) on 0.1.2 to 0.1.6, and get no product updates until they self-update. A real PD2R pack manifest is already 7,052,790 B (29,723 files, about 237 B per file), 84% of 8 MiB; about 5,600 more files exceed it. This is accepted: players must update to 0.2.0 before any pack release anyway, and one feed serves every launcher. The packager must check the bytes it publishes against the 64 MiB limit.
- The fixtures' pack archive sizes and SHA-256 values are synthetic: no 7z bytes are committed. Their `content_id` values and file hashes are real. A real pack archive round trip (7-Zip listing of empty files and directory entries) is proven only in the implementation lanes.
- **Reuse depends on old releases staying up.** r3 in the fixtures needs assets on `v1.0.0` and `v1.1.0`. Deleting an old GitHub release or tag, or editing its assets, breaks every later manifest that reuses its packs. The packager verifies availability before each publication, and nobody deletes a release whose assets a published manifest references.
- The first launcher that reads schema 4 is 0.2.0 (rule 4); the version bump is in its release PR. The fixtures use `min_launcher_version: 0.1.0`, so tests pass at any launcher version; a published schema-4 manifest uses at least 0.2.0.
