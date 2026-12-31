# Handoff: d2rAI-toolkit packager changes for schema 3

For the maintainers of [d2rAI-toolkit](https://github.com/Project-Resurrected/d2rAI-toolkit) (`release/package_release.py`, `release/release_config.py` and the publish step). This repo does not edit the toolkit; this note lists what its output must become so the launcher can read it. Wire format: [release-manifest.md](../specs/release-manifest.md). Example output: `fixtures/catalog/valid/`. Decision: [#6](https://github.com/Project-Resurrected/resurrected-launcher/issues/6), slice 1 of [#8](https://github.com/Project-Resurrected/resurrected-launcher/issues/8), implemented launcher-side by [#33](https://github.com/Project-Resurrected/resurrected-launcher/issues/33).

Extend the existing packager; do not add a second pipeline.

## Manifest output (schema 3)

Compared with today's `schemaVersion: 2` output (reviewed at [707f9df](https://github.com/Project-Resurrected/d2rAI-toolkit/blob/707f9df317021dad885ddd44329588742723d259/release/package_release.py)):

1. Write `schema_version: 3` and switch all keys to snake_case (`emptyDirs` -> `empty_dirs`, `launcherMin` -> `min_launcher_version`, ...). Unknown keys are rejected, so drop `name`, `modFolder`, `complete`, `pluginVersion` and `fileCount`/`totalSize` at top level.
2. Identity: add `product_id` (stable, e.g. `pd2r`) and `release_id` (immutable, unique per published bytes, e.g. `pd2r-0.4.0-alpha.1`), `display_version`, `release_date` (`released`), `status` (`alpha`/`beta`/`release`), inline `release_notes` text, and a required `min_launcher_version`.
3. Archive: `archive.url` is the final HTTPS download URL; add `file_count` and `total_size` inside `archive`, computed from `files`. Keep `format: "7z"`, `size` and `sha256` generated from the actual output.
4. Files: add `ownership` to every entry: `managed`, or `shipped_default` for files listed in `package.preserve` (loot filter, loader configuration). Keep sizes and hashes generated from the actual staged files. Keep `empty_dirs`.
5. Replace `modFolder` with `install_root: "mods/<folder>"` (PD2R: `mods/PD2Resurrected`). Keep the archive's one top-level `<folder>/` directory; `files` paths are relative to it.
6. Replace `d2r` with `compatibility.game_builds`: `{build, platform: "windows_x64", executable, size, sha256}` per verified D2R build, from the real executable. A version label alone is rejected.
7. Add `compatibility.loader_versions` (PD2R 0.1.0-alpha: `["1.3.1-beta"]`) and move the loader settings from `launch` into `compatibility.required_settings` as `{file, key, value}` pointing at a `shipped_default` file. Use dotted TOML keys for `d2rloader.toml`: PD2R needs `{file: "d2rloader/config/d2rloader.toml", key: "d2rcore.save_format.mode", value: "extended"}`. Do not emit `default_mod`: Play passes `-mod <folder>`. Remove `launch` and any launch arguments: metadata may not carry commands or arguments.
   Also emit `compatibility.loader_builds` ([#121](https://github.com/Project-Resurrected/resurrected-launcher/issues/121)): `{version, file, size, sha256}` for each official loader file of each allowed version, read from the real files. PD2R: `{version: "1.3.1-beta", file: "D2RLoader.exe", size: 23331160, sha256: "93021dad48533bcfca8a95c69a0cc00cdb9008a3ce6ceba1d04c7aca71985a10"}`. Every `loader_versions` entry needs at least one build.
   Superseded for new releases by [#313](https://github.com/Project-Resurrected/resurrected-launcher/issues/313): `compatibility.loader_series` (`["1.4"]`) replaces `loader_versions` and `loader_builds`; see the spec's [Loader series](../specs/release-manifest.md#loader-series).
8. Replace `saveFolder` with `saves: {folder, save_breaking, incompatibility_notice, loader_save_format}`. Require the notice exactly when the release is save-breaking.
   Also emit `saves.save_format_version` ([#213](https://github.com/Project-Resurrected/resurrected-launcher/issues/213)): an integer >= 1 on every release, the version of the character-save format that release reads and writes. Start at 1 and raise it by one in the release that breaks existing saves (the same release that sets `save_breaking: true`); keep the value unchanged in later releases that load the same saves. The launcher compares the installed and target values, so an update that skips the breaking release still warns. Never lower it, and never omit it once a product has emitted it (a missing value is treated as compatible). Validation: `save_format_version >= 1`; it must be greater than the previous release's exactly when `save_breaking` is true.
   **Rollout gate: do NOT emit `saves.save_format_version` yet.** Every manifest object is `deny_unknown_fields`, so launchers released before this change (0.1.x, `schema_version` 3) reject any manifest carrying the key as `metadata_invalid` and players on them could no longer see or update that product. The schema version is not bumped (the field is optional), so there is no built-in fallback. Emit it only once the minimum supported launcher is the first release that parses it; until then, rely on `save_breaking` alone. Ship that launcher first, then raise the feed's minimum supported launcher, then start emitting.
   Also emit `saves.unnumbered_compatible_releases` ([#290](https://github.com/Project-Resurrected/resurrected-launcher/issues/290)) in a product's numbered releases while any of its releases from before numbering may still be installed: the ids of the unnumbered releases whose saves this release reads (those after the last save-breaking unnumbered release, that one included). An installed unnumbered release not listed then prompts. Validation: release ids, only together with `save_format_version`. Same rollout gate as `save_format_version`: launchers before 0.1.9 reject the key while parsing (`metadata_invalid`, not "launcher too old"), so `min_launcher_version` alone does not protect them; emit only when the product accepts that players on those launchers must update the launcher first.
   Also emit `retired_files` ([BRODIABLO/Diablo#1226](https://github.com/BRODIABLO/Diablo/issues/1226)), optional: a list of `install_root`-relative paths of files the release does not ship that install, update and repair must move to the labelled backup (for pd2rX: `d2rloader/plugins/Controller QOL Updates.dll` and `d2rloader/controller-qol-updates.toml`). Validation: safe relative paths, unique ignoring case, none a listed file, empty dir or folder holding one.
   **Rollout gate: do NOT emit `retired_files` yet.** Same reason as `saves.save_format_version`: every manifest object is `deny_unknown_fields`, so launchers released before this field reject the manifest as `metadata_invalid`, and no schema bump covers an optional field. Emit it only once the minimum supported launcher is the first release that parses it; ship that launcher first, then raise the feed's minimum supported launcher, then start emitting. pd2rX must not add the key before then.
9. Drop `d2rloader` and write no `loader` block. The launcher never downloads or runs the loader installer ([#59](https://github.com/Project-Resurrected/resurrected-launcher/issues/59)); a `loader` key is rejected as unknown.

## Validation before anything is written

The packager must refuse to produce or publish a manifest that the launcher would reject:

- No missing, zero, empty or all-zero sizes/hashes.
- Only `https://` URLs on public DNS host names, with no port, no IP literal and no dot segments.
- No absolute, drive, `..`, Windows-reserved, trailing dot/space or case-duplicate paths; nothing under a file.
- `archive.file_count`/`total_size` match `files`, and the 7z's actual entry list matches `files` + `empty_dirs` exactly.
- No command, script, hook or argument keys.
- The manifest is at most 8 MiB (schema 3) or 64 MiB (schema 4), and the feed at most 1 MiB. A schema-4 manifest above 8 MiB is allowed. Optionally print a non-failing warning: launchers up to 0.1.9 show a generic error for every product until they self-update ("release information couldn't be read" on 0.1.7 to 0.1.9, "Offline" on 0.1.2 to 0.1.6) ([release-packs.md](../specs/release-packs.md#not-established--risks)).
- `--incomplete` builds are never published to the recommended track.

### `validate-release`

Run the launcher's own validator on the output before publishing. From a checkout of this repo (Windows, Rust toolchain):

```text
cd src-tauri
cargo run --locked --example validate-release -- <release-manifest.json> <feed.json> [<archive.7z>...] [--reused <content_id>...]
```

It parses both documents with `ReleaseManifest::parse` (manifest schema 3 or 4) and `Feed::parse`, and checks that the feed recommends this manifest with its exact `manifest_size` and `manifest_sha256`. Each archive given is checked for its size and SHA-256 and listed with the launcher's pinned 7-Zip. The validator finds it at run time, so its exe (`src-tauri/target/<profile>/examples/validate-release.exe`) also works copied outside the checkout: `VALIDATE_RELEASE_7ZA` if set, else `7za.exe` or `resources/7zip/7za.exe` beside the exe, else the build checkout's `src-tauri/resources/7zip/7za.exe`. Copy `src-tauri/resources/7zip/7za.exe` next to a copied exe. A 7-Zip that does not match the pin is refused (`invalid: 7-Zip: ...`); `cargo test --example validate-release` checks this lookup.
 A file named `pack-<content_id>.7z` is that pack of a schema-4 manifest: its entries must be exactly the pack's member files under the one top-level `<folder>/`, with matching sizes, and no empty dirs. Any other file is the complete archive: exactly `files` + `empty_dirs`. For a schema-4 manifest, pass each newly built pack file, and name every reused pack (an asset of an earlier tag, already verified on the host by its size and SHA-256) after `--reused` by its `content_id`. Once any pack is given or reused, every pack must be exactly one of the two. A pack that is neither, a reused `content_id` that is not a pack of the release, or a pack that is both is a problem. It then prints `valid: <n> of <total> packs checked, <m> declared reused`. With every pack declared reused and none given, which an unchanged release legitimately does, it still exits 0 but adds a line `note: no pack bytes were checked; ...`: confirm that no pack of that release was newly built. With no pack given and none reused, it prints `valid, but pack archives not checked: ...`, which checks the metadata only. A pack-only release needs no complete archive. It prints `valid: ...` and exits 0, or prints one `invalid: ...` line per problem and exits 1. Wrong arguments exit 2.

## Feed

Add a feed file (`schema_version: 3`, see the spec) listing every product with `available` or `upcoming`. `available` products carry `recommended: {release_id, manifest_url, manifest_size, manifest_sha256}` for the published manifest bytes. Upcoming products carry no artifacts. The recommendation is chosen by the publisher, not derived from GitHub Latest or prerelease flags.

The launcher's default feed URL is `https://github.com/Project-Resurrected/resurrected-launcher/releases/download/catalog/feed.json` ([#62](https://github.com/Project-Resurrected/resurrected-launcher/issues/62), [#119](https://github.com/Project-Resurrected/resurrected-launcher/issues/119)): one feed for every product, an asset of the launcher repo's `catalog` release (which also holds the owner's `news.json`; leave it alone). Publishing replaces `feed.json` in place; do not attach `feed.json` to product releases. Each product release keeps its own archive, manifest and `SHA256SUMS`. `manifest_url` is the tag's durable asset, for example `https://github.com/Project-Resurrected/pd2-resurrected/releases/download/v0.1.0-alpha/release-manifest.json`. `fixtures/catalog/real/pd2r-0.1.0-alpha/` holds the generated pair for the published 0.1.0-alpha, which the packager's output should reproduce.

## Publication order

1. Upload the archive and the manifest as durable public release assets (not short-lived Actions artifacts). Never overwrite an asset of an existing `release_id`; corrected content gets a new `release_id`. The 0.1.0-alpha `SHA256SUMS` listed a `release-manifest.json` and `RELEASE_NOTES` that were never uploaded; list only uploaded assets.
2. Download them back and verify size and SHA-256 against what was generated; run `validate-release` on them.
3. Only then replace `feed.json` on the launcher repo's `catalog` release with the new `recommended` pointer, as the last step.

If publication stops at any point before step 3, the old feed still points at the old, complete release, so players keep a usable recommended track. The launcher rejects a known `release_id` whose pointer or manifest changed (`release_changed`), so republishing in place breaks updates rather than silently changing installed releases.

## Pack mode (schema 4)

For [Project-Resurrected/d2rAI-toolkit#352](https://github.com/Project-Resurrected/d2rAI-toolkit/issues/352). The wire contract is [release-packs.md](../specs/release-packs.md); the shared fixtures, identity vectors and reference `content_id` implementation are [`fixtures/catalog/packs/`](../../fixtures/catalog/packs/README.md) (copy rules in its README). In short:

1. Legacy mode stays exactly as above (schema 3, required `archive`). Pack mode writes `schema_version: 4` for the manifest only; the feed stays `schema_version: 3`. `CATALOG_SCHEMA` currently covers both documents and must split.
2. Every file gets `pack`: the index of its pack in `packs`. Each pack is `{name, content_id, archive: {url, format: "7z", size, sha256, file_count, total_size}}`; `content_id` per the spec's byte-exact canonicalization; the asset is named `pack-<content_id>.7z`. The complete `archive` is optional.
3. Archive size: a configurable limit, 1 GiB by default, always below 2 GiB; split oversized groups deterministically. The manifest stays at most 64 MiB, so prefer compact JSON for large products.
4. Reuse an earlier pack (same `content_id` and `install_root`) by copying its `archive` object verbatim after verifying the asset's size and SHA-256; never re-upload, overwrite or delete a referenced asset; rebuild under the current tag only from verified inputs.
5. Write `min_launcher_version` of at least `0.2.0`, the first launcher that reads schema 4. Do not publish a schema-4 manifest until that launcher has shipped and the owner approves. Publication order and old-launcher behavior: the spec's "Versioning and old launchers".

## Per-pack file-list mode (proposed schema 5)

The [schema-5 specification](../specs/release-file-lists.md) and its [shared fixtures](../../fixtures/catalog/file-lists/README.md) define the proposed addition for [launcher #304](https://github.com/Project-Resurrected/resurrected-launcher/issues/304). The toolkit issue follows once the specification merges. Preserve the existing schema-3 and schema-4 packaging modes.

1. Select schema 5 from release configuration. Use the existing configured product, paths, pack groups, save metadata and compatibility. Keep the feed at schema 3, including when its products use different manifest schemas.
2. Write a strict file-list document per pack and pin its exact bytes in the manifest. Preserve the schema-4 pack content ID and archive rules. List shipped defaults and their prior hashes in release metadata. Read earlier manifest and file-list formats to derive that same-product history, including prior managed files at the same path.
3. Enforce per-document and aggregate limits before publishing. Carry forward exact verified file-list descriptors for unchanged content IDs independently of archive reuse. Follow the spec's replacement rule if an asset is unavailable. Retain assets that any published release references, and publish the feed last.
4. Copy and verify the schema-5 fixtures alongside the schema-4 fixtures. Use the schema-5-aware launcher validator with every local list. Reuse the existing archive validation and supply explicit reuse evidence for earlier archive assets.
5. Set the minimum launcher version from the first released schema-5-capable launcher. Obtain owner approval for product feed promotion after that launcher ships.

## Not established

No packager change has been made or run. The 0.1.0-alpha manifest and feed in `fixtures/catalog/real/` were generated launcher-side from the published archive, with D2R.exe 3.3.93847 fingerprinted from the owner's copy (#62). 7z reproducibility with the bundled 7-Zip is still to be proven before promotion.
