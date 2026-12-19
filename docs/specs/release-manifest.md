# Release feed and release manifest, schema 3

Status: implemented by the Catalog module (`src-tauri/src/catalog/`, [#33](https://github.com/synpoox/resurrected-launcher/issues/33)). Semantics come from the [release manifest and safe-update contract](https://github.com/synpoox/resurrected-launcher/issues/6) and the [architecture resolution](https://github.com/synpoox/resurrected-launcher/issues/8); this page fixes the wire format. Fixtures: `fixtures/catalog/valid/` (a complete example of each document), `fixtures/catalog/invalid/` (one file per rejection class) and `fixtures/catalog/real/pd2r-0.1.0-alpha/` (the documents for the published PD2R 0.1.0-alpha, with a listing of its archive).

Both documents are UTF-8 JSON with snake_case keys. Every object rejects unknown and duplicate keys. Metadata is declarative: no commands, scripts, hooks or launch arguments. The boundary that enforces this is the rejection of unknown keys. A key containing `command`, `cmd`, `script`, `execute`, `shell`, `hook` or `argument` (case-insensitive, at any depth) is reported as `ExecutableMetadata` instead of `Malformed`; that list only selects the error, it is not the guard. Schema 3 is new; the toolkit packager's current `schemaVersion: 2` output is rejected, not read as complete. Schema 4 (content-addressed packs, optional complete archive) is specified in [release-packs.md](release-packs.md); schema 3 stays valid unchanged. The proposed [schema-5 contract](release-file-lists.md) moves inventories into per-pack documents.

## Release feed

A public static file, initially a GitHub release asset. It says which products exist and which release the publisher recommends. Display names and descriptions are bundled with the launcher, not in the feed.

```json
{
  "schema_version": 3,
  "products": [
    { "product_id": "pd2r", "availability": "available",
      "recommended": { "release_id": "pd2r-0.4.0-alpha.1",
                       "manifest_url": "https://.../release-manifest.json",
                       "manifest_size": 3072, "manifest_sha256": "<64 hex>" } },
    { "product_id": "project-09", "availability": "upcoming" }
  ]
}
```

| Field | Rule |
| --- | --- |
| `product_id` | Stable machine ID: 1-64 of `a-z 0-9 . _ -`, starting with a letter or digit. Unique in the feed. Never a display name. |
| `availability` | `available` requires `recommended`. `upcoming` must not carry `recommended` (no artifacts). |
| `recommended.release_id` | Immutable release identity, same character rules as `product_id`. |
| `recommended.manifest_url` | An HTTPS URL as defined below. |
| `recommended.manifest_size`, `manifest_sha256` | Required, non-zero, not a placeholder. `manifest_size` is at most 64 MiB (`MAX_MANIFEST_SIZE`), checked before anything is fetched. A schema-3 manifest is at most 8 MiB (`MAX_SCHEMA3_MANIFEST_SIZE`), checked on the downloaded bytes, where its schema is known: that one product fails with `metadata_invalid`. Launchers up to 0.1.9 refuse any `manifest_size` above 8 MiB and show a generic error for every product until they self-update: "release information couldn't be read" on 0.1.7 to 0.1.9, "Offline" on 0.1.2 to 0.1.6 ([release-packs.md](release-packs.md#what-an-old-launcher-does)). The downloader verifies the manifest bytes against them. |

**HTTPS URLs** (every URL in both documents): `https://` followed by a public DNS host name, meaning at least one dot and only letters, digits, `-` and `.`. User info, explicit ports, IP literals, `localhost`/`*.localhost`, whitespace and control characters are rejected. The path may not contain a `.` or `..` segment or `%2e` in any case.

The recommendation is the publisher's choice. The launcher never infers it from GitHub Latest or prerelease flags.

**Location** ([#62](https://github.com/synpoox/resurrected-launcher/issues/62)): the default feed URL is `https://github.com/synpoox/resurrected-launcher/releases/download/catalog/feed.json` (`catalog::DEFAULT_FEED_URL`, [#119](https://github.com/synpoox/resurrected-launcher/issues/119)). One feed serves every product. It is mutable: the publisher replaces the `feed.json` asset of the launcher repo's `catalog` release in place, and GitHub redirects the download to its object storage. Each product release, in that product's own repository, carries its durable `release-manifest.json` (which the feed points at by its tag URL), its archive and its checksums; the `catalog` release holds only the feed and the news file (`news.json`, `docs/specs/news-feed.md`, [#162](https://github.com/synpoox/resurrected-launcher/issues/162)). Never mark the `catalog` release as GitHub Latest: the launcher updater reads `releases/latest/download/latest.json` from this repository, so Latest must stay on the newest `launcher-v*` release.

**Refresh** (`catalog::refresh`, [#56](https://github.com/synpoox/resurrected-launcher/issues/56)) downloads the feed (at most 1 MiB, `MAX_FEED_SIZE`), then each recommended manifest with its exact size and SHA-256, validates everything, and only then caches it in State: manifests as `manifest/<product_id>/<release_id>`, then the feed as `feed`. A failed individual manifest download or validation preserves that product's last valid pointer while other products can refresh. Offline, on a failed feed download or invalid feed, or on `release_changed`, the cache keeps the last valid metadata.

## Release manifest

One per release, published as a durable public asset next to the archive. See `fixtures/catalog/valid/release-manifest.json` for a complete example.

### Identity

| Field | Rule |
| --- | --- |
| `schema_version` | `3` or `4` (see [release-packs.md](release-packs.md); read by launchers from 0.2.0). Higher: "a launcher update is required" (`launcher_update_required`). Lower or `schemaVersion` (schema 2): `metadata_invalid`. |
| `product_id`, `release_id` | As in the feed. The manifest must match the feed entry that pointed to it. |
| `display_version` | Non-empty text shown to players. |
| `release_date` | `YYYY-MM-DD`. |
| `status` | `alpha`, `beta` or `release`. |
| `release_notes` | Non-empty text, shown as Patch Notes. Inline so they work offline. A Markdown subset: ATX headings (the shallowest level used starts a section, deeper ones are sub-headings), `-`/`*`/`+` and numbered lists nested by indent (up to three levels), `>` quotes, paragraphs, fenced code, `**strong**`, `*em*`/`_em_` and `` `code` ``. An opening paragraph is the summary. HTML is shown as text; links and images show only their text. Patch Notes parse at most the first 100,000 characters (cut at a line break) and then say the notes were too long to show in full. |
| `release_notes_header_image` | Optional. The Patch Notes banner for this release: an `https` URL on `github.com` or `objects.githubusercontent.com` (exact host; otherwise `metadata_invalid`), usually a release asset. The launcher shows the newest release's image, and the product's hero art when the field is absent or the image fails to load. |
| `min_launcher_version` | `MAJOR.MINOR.PATCH`. Newer than this launcher: a launcher update is required. |

### Payload and installation

| Field | Rule |
| --- | --- |
| `install_root` | `mods/<folder>`, relative to the selected D2R installation, for example `mods/PD2Resurrected`. The folder may not start with `-`, so `-mod <folder>` cannot read as a loader switch. No absolute or publisher-chosen destinations. Launch selects the product only as `-mod <folder>`, so no `default_mod` loader setting is required. The schema-2 `launch.launch_arguments` are dropped on purpose: publisher-supplied arguments are not allowed. |
| `archive` | `{url, format, size, sha256, file_count, total_size}`. One complete archive; in schema 3, repairs and updates download all of it, no deltas (schema 4 downloads only the packs it needs, see [release-packs.md](release-packs.md)). `url` is HTTPS; `format` is `7z`; `size` and `sha256` are required and real. `file_count` and `total_size` must equal the count and size sum of `files`, and a sum that overflows 64 bits is inconsistent. |
| `files` | Every file the archive unpacks into `install_root`: `{path, size, sha256, ownership}`, plus the optional `previous_default_sha256` described under Ownership. Must not be empty. |
| `empty_dirs` | Directories that must exist although they hold no file. |
| `retired_files` | Optional ([BRODIABLO/Diablo#1226](https://github.com/BRODIABLO/Diablo/issues/1226)); absent, `null` or `[]` means none. Paths relative to `install_root`, with the same `RelativePath` rules as `files` (no absolute path, `..`, drive, backslash), unique ignoring case, and none may equal a listed file or empty dir or be a folder that holds one. Files the release does not ship and the launcher never installed, such as a stray plugin DLL an earlier manual install left in `d2rloader/plugins/`, that must not stay active. Install, update and repair move each one that exists in the live root to the labelled backup beside the product root (`<folder>.clean-install-backup-<time>`, the folder uninstall and clean install use), whatever bytes it holds; a path that is absent, or not a regular file, is skipped. A path the installed release lists keeps the update rule (only its exact bytes go). Clean install and adopt need no list: clean install already moves the whole old folder to the backup, and adopt changes no file. **Rollout:** launchers before this field was added reject unknown keys (`metadata_invalid`), and `schema_version` stays 3 or 4, so the toolkit must not emit it until the minimum supported launcher parses it (the launcher release that first contains this field is not cut yet). |

Paths use `/`, are relative to `install_root`, and must pass the contract's `RelativePath` rules (no absolute, drive, `..`, `.`, stream, device name, trailing dot/space, forbidden character or 8.3 alias). The list must have no duplicates ignoring case and nothing may lie under a file or an empty dir (`ExpectedInventory`). Extraction later checks the unpacked tree against exactly this inventory.

**Archive layout.** The published archive holds one top-level folder, the `install_root` folder (`PD2Resurrected/`), so a player can unpack it into `mods/`; `files` and `empty_dirs` are relative to that folder. One check, `ExpectedInventory::listing_mismatches`, compares a 7-Zip listing with this layout; `ReleaseManifest::archive_mismatches` (used by the `validate-release` tool) and launcher-side extraction (`install::extract`) both call it. Extraction refuses anything else at the top level (a stray entry, a second folder, or the tree at the archive root), then strips the folder so staging mirrors the product root, and checks the unpacked tree against the inventory again ([#68](https://github.com/synpoox/resurrected-launcher/issues/68)).

A file `size` and `sha256` must always be present. `size: 0` is allowed only with the SHA-256 of empty input (`e3b0c442...b855`), and that hash only with `size: 0`; any other combination is a placeholder.

### Ownership

| `ownership` | Meaning |
| --- | --- |
| `managed` | Supplied by the release. Repair restores it; update replaces it. Required mod plugins and patches are managed and recognized by path and hash. |
| `shipped_default` | Initial configuration, including the loot filter and loader configuration. Update replaces it only while it still has the previous release's published hash; once edited it is a player file. |

**`previous_default_sha256`** ([#134](https://github.com/synpoox/resurrected-launcher/issues/134)): optional, only on a `shipped_default`. It lists the SHA-256 of this file in earlier releases (64 hex characters each; a zero or missing entry is a placeholder). Omitting it means none. A manifest that puts it on a `managed` file is `metadata_invalid`. The toolkit fills it from the earlier published manifests. Clean install uses it when there is no installed record: a shipped default whose bytes match one of these hashes is an older release's untouched default, not a player edit. So the new default goes live, and the old file stays only in the labelled backup. The launcher also counts as older-release bytes any file that matches a cached manifest of the same product (refresh never drops them). Any other differing shipped default is carried forward.

Anything on disk that the manifest does not list is unknown (player files, optional plugins) and is never managed implicitly. `unknown` is not a valid value in the manifest.

### Compatibility

| Field | Rule |
| --- | --- |
| `compatibility.game_builds` | Non-empty. Each `{build, platform, executable, size, sha256}`: `platform` is `windows_x64`; `executable` is relative to the D2R installation; size and hash are real fingerprints of that file. A marketing label alone is not enough. Size and hash are informational only: Steam and Battle.net ship different bytes for the same patch, so the launcher never refuses Play on them. Optional `pe_timestamp` (integer, the executable's PE file header TimeDateStamp, identical per patch across stores, e.g. 3.3.93847 = `0x6a6b96a4`, 3.4.95032 = `0x6ad81202`) is what gates the build: when any entry has one, the installed executable's stamp must equal a listed stamp; when none has one, the build is not checked. Absent means `null`, so schema-3 manifests published before it still parse. Launchers before this field reject it as unknown, so packagers emit it only once players have a launcher that reads it. |
| `compatibility.loader_series` | [#313](https://github.com/synpoox/resurrected-launcher/issues/313). Non-empty list of unique supported D2RLoader series, each canonical `MAJOR.MINOR` (`1.4`; not `1.4.0`, `1.04` or `1.4-beta`). A manifest carries exactly one of `loader_series` and `loader_versions`; `loader_builds` only with `loader_versions`. See [Loader series](#loader-series). |
| `compatibility.loader_versions` | Without `loader_series`: non-empty list of allowed loader versions: `MAJOR.MINOR.PATCH` with an optional `-prerelease` (`1.3.1-beta`), compared as exact strings. |
| `compatibility.loader_builds` | Only with `loader_versions`. Optional ([#121](https://github.com/synpoox/resurrected-launcher/issues/121)); absent means `[]`, so schema-3 manifests published before it still parse. Each `{version, file, size, sha256}` pins one official D2RLoader file by version and bytes: `version` is one of `loader_versions`; `file` is relative to the D2R installation (`D2RLoader.exe`, `D2RCore.dll`); `size` and `sha256` are real fingerprints of the official download, with the same placeholder rules as `game_builds`. A `(version, file)` pair appears once, `file` compared ignoring case. When the list is non-empty, every `loader_versions` entry has at least one build. The packager always emits it. |
| `compatibility.required_settings` | `{file, key, value}` settings the product needs. `file` must be a `shipped_default` of this release, compared ignoring case as Windows does. A plain `key` is read INI-style (the first `key=value` line in any section, value as written). A dotted `key` such as `d2rcore.save_format.mode` is read as TOML: the enclosing `[table]` plus the line's key must spell it, and a quoted string value is compared unquoted. An edited conflicting value pauses the update instead of being overwritten. |

Loader versions outside `loader_series`, or not in `loader_versions` when it has none, loader files whose bytes differ from a `loader_builds` pin, and a `D2R.exe` whose TimeDateStamp matches no listed `pe_timestamp` block Play. The `D2R.exe` size and hash never do.

### Saves

| Field | Rule |
| --- | --- |
| `saves.folder` | One folder name under D2R's per-user mod save directory. Saves are never part of the payload. |
| `saves.save_breaking` | Whether characters from the previous release may not load (ADR 0001). |
| `saves.incompatibility_notice` | Non-empty text exactly when `save_breaking` is true, otherwise `null`. Shown and acknowledged before updating. |
| `saves.save_format_version` | Optional integer >= 1: the release's character-save format, which only rises. The launcher prompts before an update when the target's value differs from the installed release's, so a save-breaking release the update skips over is still caught. Also prompts on a lower value (downgrade) and when any cached release between the installed one and the target is `save_breaking` or declares a different value. Absent on either side counts as compatible. **Rollout:** launchers before this field was added reject unknown keys (`metadata_invalid`), and `schema_version` stays 3, so the toolkit must not emit it until the minimum supported launcher parses it (#213). |
| `saves.unnumbered_compatible_releases` | Optional list of release ids (#290); only with `save_format_version`. The earlier releases of this product that declare no `save_format_version` but write the saves this release reads. When the installed release declares no format and is not listed, the update prompts, so the first numbered release still catches a break that came before numbering (for PD2 Resurrected: 0.2.5 broke saves, so 0.2.7 lists 0.2.5 and 0.2.6 and an update from 0.2.4 prompts). Absent: an unnumbered install counts as compatible. Same rollout rule as `save_format_version`. |
| `saves.loader_save_format` | Optional `{file, key, value}`, same rules as a required setting. |

### Loader

There is no loader installer pin: the launcher never downloads or runs the D2RLoader installer ([#59](https://github.com/synpoox/resurrected-launcher/issues/59)). It reads the installed loader's version, checks it against `compatibility.loader_series` (or the exact `compatibility.loader_versions`), and when it is missing or unsupported links the player to the official download page. A manifest that still carries the earlier `loader` block is rejected as an unknown field.

`compatibility.loader_builds` records the publisher's SHA-256 of each official loader file, so a loader the player downloaded can be checked against the verified copy. PD2R pins D2RLoader 1.3.1-beta as `D2RLoader.exe`, 23,331,160 B, sha256 `93021dad48533bcfca8a95c69a0cc00cdb9008a3ce6ceba1d04c7aca71985a10`. Readiness checks it ([#148](https://github.com/synpoox/resurrected-launcher/issues/148)): after the version check, each installed loader file whose `(version, file)` is pinned must match one of those pins by size and SHA-256, or readiness is `loader_modified` and Play is refused with the official-download guidance. A file the list does not pin, and every file when the list is empty, is checked by version alone. A `loader_series` release has no `loader_builds`: it checks the version only.

### Loader series

`compatibility.loader_series` ([#313](https://github.com/synpoox/resurrected-launcher/issues/313), shared with the toolkit packager, [synpoox/d2rAI-toolkit#391](https://github.com/synpoox/d2rAI-toolkit/issues/391)) declares which D2RLoader series a release supports, so a new loader patch or prerelease needs no new release. Players install and update D2RLoader themselves from the official page.

- **Accepted:** the ProductVersion of both `D2RLoader.exe` and `D2RCore.dll` is `MAJOR.MINOR.PATCH[-prerelease]` (the `loader_versions` syntax) and its `MAJOR.MINOR`, compared as numbers, is a listed series. With `["1.4"]`: `1.4.0-beta`, `1.4.0`, `1.4.12`, `1.4.2-rc.1`.
- **Refused** (`loader_unsupported`): any other series (`1.3.1-beta`, `1.5.0`, `1.40.0`, `2.4.0`) and any version that is not valid (`1.4`, `1.4.0+build`, `v1.4.0`). `loader_missing` as before when a file or its ProductVersion is absent.
- **Guidance** lists each series as `1.4.x` in `allowed`.
- Each file is checked on its own, so `D2RLoader.exe` and `D2RCore.dll` may be different patches of one series. A null `loader_series`, `loader_versions` or `loader_builds` is `Malformed`.
- The series is what the publisher supports, not what was tested: release notes name the tested loader builds separately. Runtime safety (a plugin's own image and ABI checks at load) still applies on every patch.
- **Published manifests** keep their rules: a manifest with `loader_versions` is checked against those exact versions (and `loader_builds`) and never widens to a series. Published releases keep the compatibility they shipped with.
- **Rollout**, as for `pe_timestamp` and `save_format_version`: the field adds no schema version (schema 5 is [release-file-lists.md](release-file-lists.md)). Launcher 0.2.0 and older reject it as an unknown field (`metadata_invalid` for that product only): refresh keeps that product's last valid release and its exact pins, and other products still refresh. The signed launcher self-update does not read the feed, so those players can always update the launcher first. Launcher 0.2.1 is the first that reads it: packagers emit `loader_series` only once 0.2.1 is released, with `min_launcher_version` at least `0.2.1`.
- Shared fixtures: [`fixtures/catalog/loader-series/`](../../fixtures/catalog/loader-series/README.md), including `versions.json`, the accepted and refused versions.

## Immutability

A release ID and its bytes never change. Refresh compares new metadata with what it cached for the same `release_id` (State, #34): a feed pointer with a different manifest size/hash, or a cached manifest whose bytes differ from the new pointer, is `release_changed`. The new metadata is not used and the cache is kept. Corrected content needs a new `release_id`.

## Rejection classes

Each maps to a `CatalogError` variant and, over IPC, to an `ErrorCode`.

| Class | `CatalogError` | `ErrorCode` |
| --- | --- | --- |
| Not JSON, wrong type, missing non-verification field, unknown field | `Malformed` | `metadata_invalid` |
| Newer schema / too-new `min_launcher_version` | `UnsupportedSchema` / `LauncherTooOld` | `launcher_update_required` |
| Older schema | `UnsupportedSchema` | `metadata_invalid` |
| Command, script, hook or argument key | `ExecutableMetadata` | `metadata_invalid` |
| Missing, null, zero or placeholder size/hash | `PlaceholderVerification` | `metadata_invalid` |
| Non-HTTPS URL | `NotHttps` | `metadata_invalid` |
| Absolute, escaping or Windows-unsafe path | `UnsafePath` | `metadata_invalid` |
| Duplicate or Windows-conflicting paths | `Inventory` | `metadata_invalid` |
| Archive counts disagree with the file list | `ArchiveInconsistent` | `metadata_invalid` |
| Upcoming product with a release | `UpcomingHasArtifacts` | `metadata_invalid` |
| Manifest is not the release the feed recommends | `ManifestMismatch` | `metadata_invalid` |
| Same release ID, different metadata | `ReleaseChanged` | `release_changed` |
| Any other unusable field | `InvalidField` | `metadata_invalid` |

## Not covered here

- Byte verification of downloaded manifests and archives, HTTPS and the public-host rule above on every redirect hop, and the extracted-tree check (download/extract, #35).
- The cache files themselves and their integrity checks (State, #34). Refresh fills them (#56).
- Publisher signatures on game-release metadata: deferred by the owner (#6). HTTPS and hashes detect mismatches, not a malicious publisher.
- Open question: if D2RLoader reads a required or save-format setting from a file outside the product's `install_root`, the setting needs a scope field in a later schema.
