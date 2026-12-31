# Agent instructions

## Local testing for all agents

Run targeted tests only. This applies to implementers, reviewers, and orchestrators. Select the smallest set of
named cases, files, or build targets that exercises the change and its direct regressions. For documentation
changes, check the affected instructions, links, or examples. Report what ran and any gaps.

Do not run or require a full local suite for a PR, review, merge, or milestone. If a focused check is
unavailable, report the gap. Include this rule in delegated work. Required hosted CI and applicable safety
checks remain in force.

## Where to work

Read only the rows you touch. Specs are in `docs/specs/`. Run `cargo` from `src-tauri/`, with
`T` = `cargo test --locked --lib --`, and narrow the filter to a test name where you can.

| Area | Files | Spec | Targeted test |
| --- | --- | --- | --- |
| Sign-in, appearance, whispers | `src-tauri/src/account/` | `project-account.md` | `T account::` |
| League save sync | `src-tauri/src/alpha/sync/` | `alpha-sync.md` (index: one page per topic; a refused upload: `alpha-sync-refusals.md`) | `T alpha::sync::` |
| League profile, Play, update | `src-tauri/src/alpha/`, `src-tauri/src/app/alpha*.rs` | `alpha-profile.md`, `alpha-sync-play.md`, `alpha-sync-release-builds.md` | `T alpha::tests::` (profile), `T app::alpha::` (Play) |
| Catalog, manifest | `src-tauri/src/catalog/` | `release-manifest.md` | `T catalog::` |
| Install, update, packs | `src-tauri/src/install/` | `release-packs.md`, `release-file-lists.md` | `T install::` |
| News | `src-tauri/src/catalog/news.rs`, `src-tauri/src/app/news.rs`, `news/` | `news-feed.md` | `T news::` |
| D2R detection, launch | `src-tauri/src/game/` | none | `T game::` |
| Tray, window, Quit | `src-tauri/src/lifecycle/` | `launcher-ui.md` | `T lifecycle::` |
| UI | `src/` | `launcher-ui.md`, `alpha-play-ui.md` | `npm test -- src/product` (or another folder or file) |

Frontend types and commands meet in `src/ipc.ts` and `src-tauri/src/contract/`. After changing a type either side uses, run
`T ipc_samples` and `npm run typecheck`.

## Read when needed

- `GLOSSARY.md`: when naming something or writing issues and player text.
- `docs/adr/`: when a change touches a recorded decision. Flag a contradiction; see `docs/agents/domain.md`.
- `docs/agents/web-context.md`: before changing shared identity, display names, design or website integration.
- `docs/agents/issue-tracker.md` and `docs/agents/triage-labels.md`: before tracker work.

## Changelog

Player-visible changes add a fragment in `changelog.d/` (see its README); never edit `CHANGELOG.md` except in a
release PR.
