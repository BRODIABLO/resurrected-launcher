# Launcher v1 specification

Status: built and released; the [v1 build map (#41)](https://github.com/Project-Resurrected/resurrected-launcher/issues/41) is closed. This page indexes the decisions v1 was built from. The area specs in this folder describe current behaviour and win where they differ. The canonical decision index is the [launcher map](https://github.com/Project-Resurrected/resurrected-launcher/issues/2). Detailed answers live in the linked resolution comments, not duplicated in this index.

## Read in order

1. [First-release journeys and acceptance boundaries](https://github.com/Project-Resurrected/resurrected-launcher/issues/5).
2. [Release manifest and safe-update contract](https://github.com/Project-Resurrected/resurrected-launcher/issues/6).
3. [Accounts and online-service contracts](https://github.com/Project-Resurrected/resurrected-launcher/issues/7).
4. [Architecture, explicit policy revisions and phased implementation order](https://github.com/Project-Resurrected/resurrected-launcher/issues/8).

The architecture resolution records later choices that supersede earlier proposals: a tray presence is required; optional game plugins are manually installed and allowed in direct TCP/IP co-op; Tauri artifact signatures are required for launcher updates, while signed game-release metadata and paid Windows publisher certificates remain deferred. Use those explicit revisions when reading earlier contracts.

## Supporting evidence and vocabulary

- [D2R installation, launch and save-isolation research](https://github.com/Project-Resurrected/resurrected-launcher/blob/migration-evidence/002/docs/research/d2r-launcher-constraints.md). Read its limitations and the later installer-availability correction in the release/update resolution.
- [Project glossary](../../GLOSSARY.md).
- [Launcher UI design spec](launcher-ui.md): look and feel for these journeys.
- [Save-breaking releases](../adr/0001-warn-on-save-breaking-updates-without-forced-isolation.md).
- [Authoritative hosted inventory](../adr/0002-hosted-services-own-tradeable-inventory.md).
- [Tauri and signed launcher updates](../adr/0003-tauri-with-signed-launcher-updates.md).
- [Manual plugins and direct co-op](../adr/0004-manual-plugins-allowed-in-direct-coop.md).

## Scope

Game content, website/backend implementation and detailed asynchronous settlement remain outside this repo's launcher implementation scope. No old launcher code is to be reused.
