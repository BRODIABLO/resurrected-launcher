# Alpha League save sync (native)

Issue [#329](https://github.com/Project-Resurrected/resurrected-launcher/issues/329), part of [#325](https://github.com/Project-Resurrected/resurrected-launcher/issues/325). Code: `src-tauri/src/alpha/sync/`, `src-tauri/src/app/alpha.rs`. Profile checks: [alpha-profile.md](alpha-profile.md). Account: [project-account.md](project-account.md). UI contract: `docs/specs/alpha-play-ui.md` in #333 (held for owner approval).

Status: connected to the Play UI (#330): `get_alpha_league_status`, `get_alpha_access` and `play_alpha` are registered and allowed (build.rs, `capabilities/default.json`), and `src/api/live.ts` calls them. Shipped builds pin no season and no service, so Alpha stays `unavailable` and Play refuses before any account, network or disk step. Standard play, its saves and its readiness are unchanged.

Read only the page you need:

| Topic | Page |
|---|---|
| Build pins, Play, checks before publication, profile folders and kept copies | [alpha-sync-play.md](alpha-sync-play.md) |
| When saves are captured, the outbox and what may be sent | [alpha-sync-upload.md](alpha-sync-upload.md) |
| A refused or failed upload: retries, what is set aside, the log and what the player reads | [alpha-sync-refusals.md](alpha-sync-refusals.md) |
| `get_alpha_league_status`, public standings, eligibility cache | [alpha-sync-status.md](alpha-sync-status.md) |
| `get_alpha_challenges`, the track and catalog files, tracked Play | [alpha-sync-challenges.md](alpha-sync-challenges.md) |
| Release builds, provisioning from Standard, direct Update | [alpha-sync-release-builds.md](alpha-sync-release-builds.md) |
| Private staging builds | [alpha-sync-private-staging.md](alpha-sync-private-staging.md) |
| What the tests cover and what still needs a real run | [alpha-sync-evidence.md](alpha-sync-evidence.md) |
