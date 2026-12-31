//! Explicit product launch (#58): `<root>\D2RLoader.exe -mod <folder>`, offline
//! single-player only.

use std::io;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use super::process::running_under;
use super::GameHost;
use crate::account::companion::Companion;
use crate::account::grant::NONE;
use crate::catalog::ReleaseManifest;
use crate::contract::{ErrorCode, GameLocation, LauncherError, Readiness, RunningGame};
use crate::install::journal::refuse_pending_journal;
use crate::install::plan::product_root;

/// The signed account grant (#432).
const GRANT: &str = "RESURRECTED_ACCOUNT_GRANT";
/// What older games read instead; never set any more, still stripped.
const RETIRED: [&str; 2] = ["PD2R_ACCOUNT_APPEARANCE", "PD2R_GENESIS_FOOTSTEPS"];
/// The per-launch account companion's pipe (#400).
const PRESENTATION_PIPE: &str = "PD2R_PRESENTATION_PIPE";
/// The whisper pipe of one League game (#405).
pub(crate) const CHAT_PIPE: &str = "PD2R_CHAT_PIPE";

/// One PD2R game's account variables: its signed grant, or [`NONE`], as
/// `RESURRECTED_ACCOUNT_GRANT` (#432) and, when `companion` runs, its pipe name: the game
/// asks it for later grants and for presentations (#400).
pub(crate) fn grant_env(grant: String, companion: Option<&Companion>) -> Vec<(String, String)> {
    let mut env = vec![(GRANT.to_owned(), grant)];
    if let Some(c) = companion {
        env.push((PRESENTATION_PIPE.to_owned(), c.name().to_owned()));
    }
    env
}

/// What a signed-out PD2R game gets: owns nothing.
pub(crate) fn no_grant_env() -> Vec<(String, String)> {
    grant_env(NONE.into(), None)
}

#[test]
fn inherited_account_values_never_reach_a_game() {
    for name in [
        "resurrected_account_grant",
        "RESURRECTED_ACCOUNT_GRANT",
        "PD2R_ACCOUNT_APPEARANCE",
        "pd2r_genesis_footsteps",
        "pd2r_presentation_pipe",
        "PD2R_CHAT_PIPE",
    ] {
        assert!(not_inherited(name), "{name}");
    }
    assert_eq!(no_grant_env(), [(GRANT.to_owned(), "null".to_owned())]);
}

/// Starts the installed release of `manifest`'s product at `location` through
/// [`GameHost::spawn`]: exe `<root>\D2RLoader.exe`, args exactly
/// `["-mod", manifest.mod_folder()]`, working directory the root.
///
/// `manifest` is the installed release's manifest and `readiness` the product's
/// assessment just made. Refuses with `readiness.play_refusal()` when set, then
/// rechecks immediately before spawning: a journal under the product root
/// ([`crate::contract::ErrorCode::RecoveryRequired`]) or anything
/// [`super::process::running_under`] the root
/// ([`crate::contract::ErrorCode::GameRunning`]).
///
/// Returns the started loader process. Errors from spawning are
/// [`crate::contract::ErrorCode::LaunchFailed`].
pub fn play(
    location: &GameLocation,
    manifest: &ReleaseManifest,
    readiness: &Readiness,
    host: &dyn GameHost,
) -> Result<RunningGame, LauncherError> {
    play_env(location, manifest, readiness, host, &[])
}

/// [`play`] with `env` added to the game's environment ([`GameHost::spawn_env`]);
/// empty `env` is exactly [`play`].
pub fn play_env(
    location: &GameLocation,
    manifest: &ReleaseManifest,
    readiness: &Readiness,
    host: &dyn GameHost,
    env: &[(String, String)],
) -> Result<RunningGame, LauncherError> {
    if let Some(code) = readiness.play_refusal() {
        return Err(LauncherError::new(
            code,
            format!("not playable: {readiness:?}"),
        ));
    }
    let root = &location.path;
    refuse_pending_journal(&product_root(root, manifest))?;
    if let Some(game) = running_under(root, host)?.first() {
        return Err(LauncherError::new(
            ErrorCode::GameRunning,
            format!("{} (pid {}) is running", game.image.display(), game.pid),
        ));
    }
    let exe = root.join("D2RLoader.exe");
    let args = ["-mod".to_owned(), manifest.mod_folder().to_owned()];
    let spawned = if env.is_empty() {
        host.spawn(&exe, &args, root)
    } else {
        host.spawn_env(&exe, &args, root, env)
    };
    let pid = spawned.map_err(|e| {
        LauncherError::new(
            ErrorCode::LaunchFailed,
            format!("starting {}: {e}", exe.display()),
        )
    })?;
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    Ok(RunningGame {
        pid,
        image: exe,
        since,
    })
}

/// See [`GameHost::spawn`] (`std::process::Command`, never a shell).
///
/// The game must outlive the launcher, holding none of its handles. Std spawns
/// with handle inheritance on, so the launcher's own std handles (pipes when it
/// was started by a script, CI or `tauri dev`) are made non-inheritable first;
/// otherwise a parent reading such a pipe would wait for the game to exit (#71).
/// The game gets null stdio and the environment of [`game_command`] (#169), and dropping the `Child` closes our handle without killing
/// it. If the launcher runs in a job object that kills its processes on close, the
/// game is created with `CREATE_BREAKAWAY_FROM_JOB`; a job that forbids breakaway
/// makes that fail with access denied, and the game is started inside it instead.
///
/// No `DETACHED_PROCESS` or `CREATE_NEW_PROCESS_GROUP`: D2RLoader.exe is a GUI
/// program (PE subsystem 2, checked on the owner's copy), so it never attaches to
/// the launcher's console or receives its Ctrl+C.
pub(super) fn system_spawn(
    exe: &Path,
    args: &[String],
    cwd: &Path,
    env: &[(String, String)],
) -> io::Result<u32> {
    #[cfg(windows)]
    stop_inheriting_std_handles();
    let spawn = |flags: u32| {
        let mut cmd = game_command(exe, args, cwd);
        cmd.envs(env.iter().map(|(k, v)| (k, v)));
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut cmd, flags);
        #[cfg(not(windows))]
        let _ = flags;
        cmd.spawn().map(|child| child.id())
    };
    match spawn(CREATE_BREAKAWAY_FROM_JOB) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => spawn(0),
        result => result,
    }
}

const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

/// Variables the launcher may have inherited that a game started from Explorer
/// does not get, which the game must not see either (#169). A launcher started by
/// an installer run from a Firefox download inherits Firefox's environment:
/// `__COMPAT_LAYER` (e.g. `DetectorsAppHealth`) applies Windows compatibility
/// shims to every descendant, and under it D2R fails its offline licence check
/// ("not been online in the last 30 days"); `MOZ_*` is Firefox's own state.
/// The account grant and the pipes come only from this launch's account (#432,
/// #400, #405), never an inherited value.
fn not_inherited(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    name == GRANT
        || RETIRED.contains(&name.as_str())
        || name == PRESENTATION_PIPE
        || name == CHAT_PIPE
        || name == "__COMPAT_LAYER"
        || name.starts_with("MOZ_")
}

/// The game's command: exe, args, working directory, null stdio, and the
/// launcher's environment without the variables [`not_inherited`] names.
fn game_command(exe: &Path, args: &[String], cwd: &Path) -> Command {
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for (name, _) in std::env::vars_os() {
        if not_inherited(&name.to_string_lossy()) {
            cmd.env_remove(name);
        }
    }
    cmd
}

/// Clears `HANDLE_FLAG_INHERIT` on this process's std handles. Missing or
/// unusable handles (a GUI build started from Explorer has none) are skipped.
#[cfg(windows)]
fn stop_inheriting_std_handles() {
    type Handle = isize;
    const STD_HANDLES: [u32; 3] = [-10i32 as u32, -11i32 as u32, -12i32 as u32];
    const HANDLE_FLAG_INHERIT: u32 = 0x1;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(which: u32) -> Handle;
        fn SetHandleInformation(handle: Handle, mask: u32, flags: u32) -> i32;
    }

    for which in STD_HANDLES {
        // SAFETY: plain Win32 calls; a null or invalid handle only makes
        // SetHandleInformation fail, which is ignored.
        unsafe {
            let handle = GetStdHandle(which);
            if handle != 0 && handle != -1 {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}
