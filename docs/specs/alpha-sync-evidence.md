# Alpha League integration evidence and remaining gates

Part of the [League save sync spec](alpha-sync.md).

## Integration evidence (#330)

Unit tests on disposable fixtures (`src-tauri/src/app/alpha_play_tests.rs`): verified Alpha and Standard install records in one root and state store, D2R 3.4.95032 by stamp, the loopback HTTPS league mock with the real `Account` client, a fake game host, and the real `Launcher::play_alpha` from readiness and preflight to publish, spawn, departure and exit. The only test substitutes are the injected game host and the fixture loader bytes, trusted through a `#[cfg(test)]` field; release builds always check `alpha::ALPHA_LOADER`.

- Commands over the registered handler and capability ACL: status, the noting role check, signed-out board, signed-out Play and an inert build.
- Play: automatic pull of both modes, one spawn of `D2RLoader.exe -mod PD2RLeague` with a 32-hex `PD2R_ALPHA_RUN`, a second Play refused while it runs, a departure hint upload, a process-exit upload, the committed status and an untouched Standard tree and record.
- A pull held at the service while account A signs out, or signs out and B signs in: `not_signed_in`, nothing spawned, and the whole launcher data and save folder byte-identical to what the pull left.
- Restart, outage, receipt-only commits, rejoin, conflicts and second-account isolation are covered at the sync layer (`alpha/sync/tests.rs`).

## Remaining real gates

No real game, loader, service, Discord sign-in or second PC was used. Before inviting players:

- Distribution of the staged inputs (#338 provisions only from local files placed by hand; release builds derive Alpha from Standard instead, #354).
- A real private build (#340) run in a disposable Windows profile: its separate identifier, the staging mutex refusing while the private launcher runs, and WebView2 storage under the private data folder. Unit tests cover the logic, not a built app.
- The production season and service host, and an Alpha release staged after PD2R's departure hint (the 7f90fc58 staging predates it).
- Runtime on a disposable install with the official D2RLoader 1.4.0-beta: `PD2R_ALPHA_RUN` reaching the game, the hint written in order with the saves, saves landing in `PD2RLeague`, Debug settings and extension isolation as observed at runtime, and Standard's profile unchanged.
- Live Discord sign-in, an automatic sync to the real service, and a second PC restoring the same characters.
