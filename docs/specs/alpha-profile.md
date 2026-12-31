# Alpha League profile

Status: native interface implemented ([#326](https://github.com/Project-Resurrected/resurrected-launcher/issues/326), `src-tauri/src/alpha/`); Play integration is [#328](https://github.com/Project-Resurrected/resurrected-launcher/issues/328) and [#329](https://github.com/Project-Resurrected/resurrected-launcher/issues/329). Game build stamp, sync and launch: [alpha-sync.md](alpha-sync.md). Decision: [ADR 0005](../adr/0005-alpha-league-loads-only-release-extensions.md).

Alpha League runs from its own mod folder, `mods/PD2RLeague`, on the same D2R installation as Standard's `mods/PD2Resurrected`. Nothing here adds a second installation, reads or writes anything outside the game folder, or starts a process; the loader's global configuration is edited only to remove Alpha's own trust entry ([below](#alpha-trust-entry)), and global plugins and patches move only to be [held for an Alpha game](#global-extensions-held-for-alpha). Every check fails closed: a file or setting that is missing where required, unreadable, malformed or ambiguous refuses Alpha. Standard's readiness and Play are unchanged. PD2R's names used here and by [sync](alpha-sync.md) (product ids, folders, `modinfo.json` bytes, file names, service project) are one record, `alpha::LEAGUE` (`src-tauri/src/alpha/league.rs`, with the UI's part in `src/league.json`).

## Interface

- `alpha::check_release(alpha, standard)`: run before staging, with the installed Standard release's manifest. The trusted Alpha release manifest must be product `pd2r-alpha` (Standard is `pd2r`) with a release id other than Standard's, install to `mods/PD2RLeague` and declare the save folder `PD2RLeague` (never Standard's). It must ship both `modinfo.json` (mod root) and `PD2RLeague.mpq/modinfo.json` as `managed`, each exactly `ALPHA_MODINFO`: the 55 bytes `{"name": "PD2RLeague", "savepath": "PD2RLeague/"}` with two-space indent and LF that PD2R's `tools/alpha_stage.py` writes (SHA-256 `d7575871…3f96fed`). It must also ship its own `d2rloader/config/d2rloader.toml` and every plugin and patch (`d2rloader/plugins/…`, `d2rloader/patches/…`) as `managed`, and be the same PD2R build as Standard (below).
- Staging is the ordinary install transaction with that manifest, run by the first eligible Alpha Play. A release build derives the manifest from the verified Standard's cached manifest and seeds the install from Standard's matching files, downloading only the Standard packs it lacks; it updates Alpha when Standard updates (#354, [alpha-sync-release-builds.md](alpha-sync-release-builds.md)). A build pinning local inputs installs them, or updates when a later build pins a new distinct Alpha release (#338, [alpha-sync-private-staging.md](alpha-sync-private-staging.md)). A healthy installed record matching the wanted release skips staging; a pending journal on a current record recovers on authorized Play from the trusted cached manifest. It writes only under `mods/PD2RLeague` and keeps every `WriteGuard` rule. The distinct product gives Alpha its own installed-release record in the same launcher state, so Standard's folder, record and saves are untouched. An unpublished Standard build that Alpha must match is staged first by a private staging build (#340, [alpha-sync-private-staging.md](alpha-sync-private-staging.md)).
- `alpha::preflight(d2r, alpha, standard, readiness, state)`: read-only, immediately before an Alpha launch. `readiness` is the Alpha product's result from `game::readiness::assess`. `state` is the launcher's `Mutex<StateStore>`, locked only to read Alpha's installed-release record and its installed-file record path. On success it returns `AlphaProfile { root, save_folder, args }`, with `args` exactly `["-mod", "PD2RLeague"]`; otherwise a `Refusal` naming the reason. It always checks against `ALPHA_LOADER`; no public entry point takes another loader build (unit tests reach a private one).

## Same PD2R build

Alpha is the Standard release's build under a separate product: the same `display_version` and `game_builds`, and the same files with the same sizes and SHA-256, compared across the two `.mpq` folder names. Only each release's two `modinfo.json` files (mod root and `<folder>.mpq/`) may differ. `d2rloader/config/d2rloader.toml` keeps Standard's bytes; only its ownership changes from `shipped_default` to `managed`. Alpha keeps its own product id, release id, install root, save folder, installed-release record and journal.

## Preflight checks

1. `check_release` again.
2. `readiness` is `ready` or `update_available`: the existing readiness boundary verified the game build, the loader's ProductVersion against the Alpha release, and the installed release. `repair_needed` and every refusal refuse Alpha. `state` must also hold Alpha's own installed-release record for this release id, verified and at this D2R location.
3. Loader identity is checked last (step 11), so a fixture install without the official loader files still runs every other check.
4. The global `<game>/d2rloader/config/d2rloader.toml`, parsed as TOML (any spelling: dotted keys, inline tables, literal and multi-line strings, multi-line arrays):
   - Missing, a link, not valid TOML, a duplicate key, two keys differing only in letter case, a setting of the wrong type, or another `d2rloader.toml` in the game folder: refused as invalid. Keys compare ignoring letter case.
   - `[d2rloader.developer] enable_console = true`, or any `[d2rloader] launch_arguments` token containing `debug` (text or a list of text): refused as debug. A `-mod` token is refused as ambiguous.
   - `[d2rloader.advanced] allow_mod_extensions = false` or `ask_before_mod_extensions = false`: refused, as the loader would not load or not check Alpha's files.
   - `trusted_mods` naming `PD2RLeague` (ignoring case and trailing dots and spaces) or holding `*` or `?`: refused. Alpha Play alone lets the exact entry through, then removes it ([below](#alpha-trust-entry)).
   - Absent keys take the 1.4.0-beta defaults, which are safe: console off, mod extensions loaded and checked, `trusted_mods = []`.
5. No `*.dll` directly in `<game>/d2rloader/plugins` and no `*.json` directly in `<game>/d2rloader/patches`, whatever `allow_global_extensions` or a mod's `suppress_global_extensions` says. Play's preflight lets them through and [holds them](#global-extensions-held-for-alpha) under the operation lock, which requires none left before the game starts.
6. `mods/PD2RLeague` is a real folder (not a link or junction). The `*.dll` files directly in its `d2rloader/plugins` and the `*.json` files directly in its `d2rloader/patches` are exactly the release's, each with its published size and SHA-256.
7. Its `d2rloader/config/d2rloader.toml` has the release's bytes (or is the loader's startup rewrite of them, below) and sets only `[d2rcore.*]` tables and, in `[d2rloader.advanced]`, `entity_pool_mb` (integer) and `suppress_global_extensions` (boolean). Any other key, such as `trusted_mods`, `developer` or `launch_arguments`, refuses Alpha. It is never player-editable, so no override can skip these checks.
8. Both `modinfo.json` and `PD2RLeague.mpq/modinfo.json` have the release's bytes and parse as JSON with `name` `PD2RLeague` and `savepath` `PD2RLeague/`, so saves go to `Saved Games\Diablo II Resurrected\mods\PD2RLeague`.
9. Nothing in `PD2RLeague.mpq` is missing from the release inventory; links and junctions there are refused.
10. Every `managed` release file, game data included, has its published size and SHA-256, apart from the two startup rewrites below. A file the installed-file record (#300) vouches for by size and modified time is not read again. Without a record every managed file is hashed, which takes about as long as a Repair's check. An edit that keeps a file's size and modified time is not caught, as in #300.
11. Loader identity: the release allows exactly `loader_versions = ["1.4.0-beta"]` (no `loader_series`), pins `D2RLoader.exe`, and every `loader_builds` pin is a file of `ALPHA_LOADER`. The installed `D2RLoader.exe` (22834520 bytes) and `D2RCore.dll` (23290712 bytes) must have exactly the SHA-256 in `ALPHA_LOADER`, whatever their version resource says. Any other build, 1.4 patches included, refuses Alpha.

## Alpha trust entry

D2RLoader 1.4.0-beta offers Allow, which approves the current set of a mod's plugins and patches, and Always allow this mod, which adds the mod to the global `trusted_mods` and skips every later check. Alpha needs the check at each start, so an authorized Alpha Play removes that entry instead of refusing ([#347](https://github.com/Project-Resurrected/resurrected-launcher/issues/347), the one exception in [ADR 0005](../adr/0005-alpha-league-loads-only-release-extensions.md)). The player then sees one ordinary Allow prompt per changed set of release plugins and patches, and an unchanged set starts without a prompt.

- Only `play_alpha`, after sign-in, access, readiness, the game build, every preflight check other than this entry, the pull, the operation lock and a check that no game runs. Standard, inspection and preflight write nothing.
- Only entries equal to `PD2RLeague` ignoring letter case. A wildcard, a name differing in trailing dots or spaces, a duplicate or case-variant key, or any other failed check refuses Alpha and writes nothing; no entry to remove writes nothing.
- Only the entries, their commas and lines holding nothing else are cut. The result must parse to the same settings minus those entries and pass the strict check; the BOM, comments, line endings and other mods keep their bytes.
- The `d2rloader` and `d2rloader/config` folders must be real folders and the file a regular file. The new text is written to a sibling file, synced and renamed over the configuration only if it still has the bytes read; a failure removes the sibling and refuses.
- The strict global check runs again right before the save set is published and the game starts.
- Windows blocks in-place writers during the final comparison and rename. Another process can still replace the file by rename in that interval. The replacement inherits the folder's default attributes. If the file system cannot replace the open file, Alpha refuses to launch. Removing trust restores normal loader checks even if a later save conflict prevents launch.

## Global extensions held for Alpha

Global plugins and patches load with every mod, so an authorized Alpha Play sets them aside for the game and puts them back afterwards ([#353](https://github.com/Project-Resurrected/resurrected-launcher/issues/353), ADR 0005), in `alpha::held`.

- **Hold**: in `play_alpha`, under the operation lock, after the running check and before the trust entry is removed. A leftover journal is put back first; any refusal there refuses Alpha. Every `*.dll` directly in `<game>/d2rloader/plugins` and `*.json` directly in `<game>/d2rloader/patches` (extension ignoring case) is hashed, the journal `<game>/d2rloader/pd2r-league-held/held.json` (name, kind, size, SHA-256) is written and synced, and then each file moves to `pd2r-league-held/plugins` or `pd2r-league-held/patches`. Then none may be left, or everything goes back and Alpha refuses.
- **Moves** are renames (`MoveFileExW` without `MOVEFILE_REPLACE_EXISTING` or `MOVEFILE_COPY_ALLOWED`): never a copy, never across drives, never over an existing file.
- **Refusals** (`recovery_required`, nothing launched, both files kept): `d2rloader`, `plugins`, `patches`, `pd2r-league-held` or one of its folders, or a candidate file, is a link, junction or other reparse point; a candidate's name has trailing dots or spaces or is not valid Unicode; its name already exists in `pd2r-league-held`; a move fails (a locked file or access denied), in which case what moved goes back and, if that fails too, the journal stays for the next restore.
- **Restore** checks each held file's size and SHA-256 and that its global name is free, then moves it back, removes the journal and the held folders if empty. A changed held file, a collision or a malformed journal refuses and keeps both files and the journal; a file already back is skipped, so an interrupted hold or restore finishes on the next try.
- **When**: right after a launch that fails once held (trust removal, the strict re-check, publish or spawn); when the exit watch sees the game gone, under the operation lock before the final save capture; on launcher start and every background retry with no game under the root and no exit watch; before Standard Play, which refuses (`recovery_required`) rather than start without the player's extensions; and before the next Alpha Play. A failed exit watch leaves them held until the background retry finds nothing running.
- Standard's `mods/PD2Resurrected` files and the saves are never touched.

## Startup rewrites of managed configuration

Two managed files change when the game starts, without any player edit, so a second Play would otherwise fail ([#346](https://github.com/Project-Resurrected/resurrected-launcher/issues/346)). Preflight undoes each rewrite exactly and accepts the file only when the result has the release's size and SHA-256; it writes nothing and every other managed file must still have the release's bytes.

- `d2rloader/config/d2rloader.toml`: D2RLoader 1.4.0-beta adds commented defaults, blank lines and tables holding only comments (such as `[d2rcore.automap]` and `[d2rloader.plugins]`). Without comment lines, blank lines and table headers with no key below them, the file must be the release's, and it must parse to the release's settings apart from those empty tables. Any added, changed or removed setting, a comment after a setting, or a release configuration with comments or blank lines of its own refuses Alpha. The release's text is then held to the allowed keys of check 7.
- `d2rloader/config/controller-qol-updates.toml`: Controller QOL's first start puts a two-line note on top and moves the trailing per-skill `[aim.*]` sections, with the comment and blank lines above them, into the player's skill profile under `controller-qol-skills/`, keeping the original beside it as `controller-qol-updates.toml.<…>.bak`. A backup with the release's bytes must be present, and the file must be exactly the note followed by that backup up to those sections. The skill profile is the player's and is not checked.

## Staging from the PD2R release

PD2R's `tools/alpha_stage.py` ([PD2R #3475](https://github.com/Project-Resurrected/pd2-resurrected/pull/3475)) stages Alpha locally from a verified Standard release:

- `PD2Resurrected.mpq/` becomes `PD2RLeague.mpq/`, and both `modinfo.json` files are rewritten to `ALPHA_MODINFO`. Every other byte is Standard's (data, plugins, patches, `d2rloader.toml`).
- A schema-3 manifest: product `pd2r-alpha`, release id `pd2r-alpha-<version>`, Standard's version, date, game builds and `D2RLoader.exe` pin, `d2rloader.toml` `managed`, `required_settings = []`, save folder `PD2RLeague`.
- Checked on 0.8.1: the published Standard manifest (`pd2r-0.8.1-alpha`, 32558 files) and a diagnostic Alpha manifest from the stager (with an earlier CRLF-check patch) pass `check_release`. Run `real_release_manifest_pair_passes_check_release` with `--ignored` and `PD2R_STANDARD_MANIFEST` and `PD2R_ALPHA_MANIFEST` pointing at local copies. Neither file is in Git. The fixture `pd2r-league-fixture-1` mirrors that layout over `pd2r-real-layout-1`.
- The toolkit does not pin `D2RCore.dll` yet; `ALPHA_LOADER` covers it.

The companions' `loader_settings` write only `[d2rcore.*]` and `[d2rloader.advanced] entity_pool_mb` today, which preflight allows.

## Loader behaviour relied on

From the PluginSDK README (pinned in the toolkit as a submodule), the default `d2rloader.toml` that D2RLoader 1.4.0-beta writes, and PD2R's loader 1.4.0 binary research (file sizes and hashes, trust strings):

- Global plugins (`<game>/d2rloader/plugins`) and patches (`<game>/d2rloader/patches`) load with every mod and never prompt.
- A mod loads only the `.dll` files directly in its `d2rloader/plugins` and the `.json` files directly in its `d2rloader/patches`. With `ask_before_mod_extensions = true` D2RCore hashes them against the set the player allowed and loads none if they changed. A mod in `trusted_mods` skips that check; `allow_mod_extensions = false` loads none.
- A mod's own `d2rloader.toml` overrides `[d2rcore.*]`, the plugin load order and some `[d2rloader.advanced]` keys (`entity_pool_mb`, `suppress_global_extensions`).
- Debug tools need `enable_console = true` or `-debug_mode`.

## Residual gates

- Not runtime proof. None of this was run against a real game. On a disposable D2R copy with loader 1.4.0-beta, still to confirm: that the global configuration alone decides debug tools and extension trust (debug off in a real game), that `suppress_global_extensions` or `allow_global_extensions = false` keeps a global plugin out (until then any global plugin or patch refuses Alpha), and that saves land in the `PD2RLeague` folder.
- `ALPHA_LOADER`'s hashes come from PD2R's research copy of the official 1.4.0-beta files; the toolkit should also pin `D2RCore.dll` in the release.
- Preflight is not enforcement. A player can still change files after it runs; hosted standings must not trust it.
- The global `d2rloader.toml`'s `[d2rcore.*]` keys (and `[d2rloader]` keys preflight does not name) apply to Alpha wherever Alpha's own configuration does not set them. Preflight checks only the debug, trust and extension keys above; a player can still change other D2RCore behaviour this way, as with Standard.
- A plugin may load further DLLs at run time (`LoadLibrary`); the loader's check and this preflight cover only the files the loader loads at start.
