# Resurrected Launcher

Resurrected Launcher installs, updates and starts Diablo II: Resurrected mods. It runs on top of your own Diablo II: Resurrected installation.

[![CI](https://github.com/BRODIABLO/resurrected-launcher/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/BRODIABLO/resurrected-launcher/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

## Products

- **pd2rX**: the maintained Project Diablo 2: Resurrected build, available now.

## pd2rX fork

This repository is a fork of [Project-Resurrected/resurrected-launcher](https://github.com/Project-Resurrected/resurrected-launcher) (MIT) that installs, updates and starts pd2rX instead of PD2R. The fork changes values and identifiers and little else, so it stays syncable with upstream. Releases, the `catalog` feed and the launcher's update files live in this fork's own releases, [BRODIABLO/resurrected-launcher](https://github.com/BRODIABLO/resurrected-launcher).

Fork changes:

- Release feed: `DEFAULT_FEED_URL` in `src-tauri/src/catalog/sync.rs` and `DEFAULT_NEWS_URL` in `src-tauri/src/app/news.rs` point at the `catalog` release of `BRODIABLO/resurrected-launcher`.
- Launcher self-update: `plugins.updater.pubkey` and `plugins.updater.endpoints` in `src-tauri/tauri.conf.json` are the fork's own minisign public key and `https://github.com/BRODIABLO/resurrected-launcher/releases/latest/download/latest.json`. The private key stays outside every repository. `RELEASE_PAGE` in `src-tauri/src/app/selfupdate.rs` and the signed-artifact URL check in `src-tauri/tests/slice5_gate/signed_artifacts.rs` follow it.
- Product id `pd2r` becomes `pd2rx`: `src/products.ts`, `src/products.json`, `DEFAULT_PRODUCT` in `src-tauri/src/contract/mod.rs` (which the tray and the D2R folder choice use instead of upstream's `STANDARD_PRODUCT`), the product named in `src-tauri/src/app/game.rs`, and the frontend fixtures and tests. The hero art key stays `pd2r`.
- Names: the product is "pd2rX" and the launcher is "pd2rX Launcher" (`productName` in `tauri.conf.json`, `UMBRELLA_DISPLAY_NAME`, `src/shell/branding.ts`, `index.html`). The diagnostics header line no longer repeats the word "launcher".
- Links: the About page and the sidebar GitHub icon open `https://github.com/BRODIABLO/resurrected-launcher`. `news/news.json` has no items yet.
- Sidebar: the Discord and Ko-fi links are removed (they pointed at upstream's); only the GitHub link stays. The product page's "Follow for updates on Discord" button, for a product the feed has no release of, stays and opens Project Resurrected's server, so players can follow the main project.
- One product: `src/products.ts` lists only pd2rX, not upstream's Era of Destruction and Resurrected Classic. Upstream tests that need a second product are skipped while the list has one.
- No accounts or Alpha League: both need service settings that upstream passes at build time (`PROJECT_ACCOUNT_URL`, `PROJECT_ALPHA_SEASON`). The fork sets none, so the launcher shows only the Settings gear. Alpha League is also tied to the product id `pd2r`, so `src/product/alpha.ui.test.tsx` stays as upstream has it and is excluded in `vite.config.ts`.
- Packed installs and read-ahead: upstream enables both only for the product id `pd2r`, so pd2rX installs as loose files.
- Changelog: `CHANGELOG.md` and `changelog.d/` hold only this fork's entries, and the fork has its own version numbers. `docs/release/notes/` holds only this fork's notes too: delete the ones a sync brings in, or a pd2rX release with that version number would ship them.
- Icons: the icons in `src-tauri/icons/` stay upstream's (decision of 2026-12-09).
- Look: pd2rX has its own hero art and sidebar mark (`src/art/pd2rx.webp`, `src/art/mark-pd2rx.svg`, named in `src/art/index.ts`) and all text is in Exocet (`src/ui/fonts/exocet.woff2`). Its styles are in `src/pd2rx.css`, apart from the font on `body` in `src/styles.css` and two rules in `src/shell/shell.css` (the window buttons' font and the mark's hover mask).
- Link cards: `src/product/LinkCards.tsx` puts the Wheel of Fate and the pd2rX wiki under the news in `ProductPage.tsx`; their addresses are in `src-tauri/src/app/news.rs`.
- App identifier: `com.brodiablo.pd2rx.launcher` (`tauri.conf.json`, `PUBLIC_IDENTIFIER` in `src-tauri/src/app/private_stage.rs`, which the launcher checks at every start, their tests and `docs/specs/launcher-ui.md`), so this launcher's per-user data directory is separate from an upstream install's.
- Debug feed override: a debug build (`cargo tauri dev`, `cargo test`) reads the environment variable `PD2RX_FEED_URL`, such as `http://127.0.0.1:8123/feed.json`, as its feed, and then the feed, manifest and archive URL checks and the downloader accept plain HTTP on exactly that `127.0.0.1:<port>` origin, nothing else. It exists for local live checks and is compiled out of release builds (`#[cfg(debug_assertions)]`).
- Kept as upstream: the binary name `resurrected-launcher`, and all other code.

Sync from upstream:

```sh
git remote add upstream https://github.com/Project-Resurrected/resurrected-launcher.git   # once
git fetch upstream
git switch -c sync/upstream-<date> origin/main
git merge upstream/main
```

Resolve conflicts by keeping the fork values listed above, then run the checks in [CONTRIBUTING](CONTRIBUTING.md#tests-and-lint). Merge the pull request with a merge commit, never a squash: a squash drops the link to upstream, and the next sync then meets the same conflicts again. Never push to `upstream`.

## Features

- Installs and updates mods, and checks every download against published hashes.
- Keeps your saves, loot filters and settings. The launcher does not convert saves.
- Rolls back a failed or cancelled update.
- Repair restores missing or damaged mod files.
- Shows Patch Notes for each release, including the installed release offline.

## Download

Download `pd2rX-Launcher_<version>_x64-setup.exe` from the [Releases page](https://github.com/BRODIABLO/resurrected-launcher/releases/latest) and run it.

- The installer installs for your user only. It needs no administrator rights.
- The installer needs an internet connection only if Microsoft WebView2 is missing from your PC.
- The installer is not Authenticode-signed. Windows SmartScreen may warn you. Choose **More info**, then **Run anyway**.

## Requirements

- Windows 10 (22H2) or Windows 11, 64-bit
- Your own Diablo II: Resurrected installation
- [D2RLoader](https://d2rloader.net/download.html). The launcher tells you if it is missing or the wrong version.
- An internet connection to install and update.

## Updates

- The launcher updates itself.
- Back up your saves before you update. Use Settings → pd2rX → pd2rX saves → Open folder.
- A new game version can still reject or change saves. Going back to an older version does not restore them.

## Troubleshooting

- **Game won't start or files look damaged:** open the **⋯** menu next to Play and choose **Repair**. Repair keeps your saves, loot filters and settings.
- **Still not working:** go to Settings → Troubleshooting → Export diagnostics. A review dialog shows the report before you save it. The report is saved to a file on your PC. Nothing is sent.

## Plugins

You can install plugins yourself. Plugins are allowed in offline play and in direct TCP/IP co-op, where the mod supports it. They are not allowed in project-hosted multiplayer or ladder play.

## Build from source

To build from source, see [CONTRIBUTING.md](CONTRIBUTING.md).

## Documentation

- [CONTRIBUTING.md](CONTRIBUTING.md): developer guide, tests and project layout
- [GLOSSARY.md](GLOSSARY.md): terms used in the launcher
- [docs/third-party.md](docs/third-party.md): third-party components

## License

[MIT](LICENSE). The bundled 7-Zip keeps its own license ([details](docs/third-party.md)).
