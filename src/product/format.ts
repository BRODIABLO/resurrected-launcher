import LEAGUE from "../league.json";
import { isLauncherError, type LauncherError, type ReleaseNotes } from "../api/types";

const UNITS = ["B", "KB", "MB", "GB", "TB"];

/** 1288490188 → "1.2 GB"; 566231040 → "540 MB". */
export function formatBytes(bytes: number): string {
  let v = bytes;
  let u = 0;
  while (v >= 1024 && u < UNITS.length - 1) {
    v /= 1024;
    u += 1;
  }
  const digits = u >= 3 && v < 10 ? 1 : 0;
  return `${v.toFixed(digits)} ${UNITS[u]}`;
}

/** Seconds → "about 1 min left" / "about 40 s left" / "about 2 h left". */
export function formatTimeLeft(seconds: number): string {
  if (seconds < 60) return `about ${Math.max(1, Math.round(seconds))} s left`;
  if (seconds < 3600) return `about ${Math.round(seconds / 60)} min left`;
  return `about ${Math.round(seconds / 3600)} h left`;
}

const plural = (n: number, unit: string) => `${n} ${unit}${n === 1 ? "" : "s"} ago`;

/** An ISO date relative to `now`: "today", "3 days ago", "2 weeks ago". */
export function relativeDate(iso: string, now = Date.now()): string {
  const t = Date.parse(iso);
  if (Number.isNaN(t)) return iso;
  const days = Math.floor((now - t) / 86_400_000);
  if (days <= 0) return "today";
  if (days === 1) return "yesterday";
  if (days < 7) return plural(days, "day");
  if (days < 30) return plural(Math.floor(days / 7), "week");
  if (days < 365) return plural(Math.floor(days / 30), "month");
  return plural(Math.floor(days / 365), "year");
}

/** Unix seconds → "12 min ago". */
export function startedAgo(sinceSecs: number, now = Date.now()): string {
  const mins = Math.max(0, Math.floor((now / 1000 - sinceSecs) / 60));
  if (mins < 1) return "just now";
  if (mins < 60) return `${mins} min ago`;
  const h = Math.floor(mins / 60);
  return `${h} h ${mins % 60} min ago`;
}

/**
 * "alpha 0.4.2", using the status from the release notes when known. A display version that
 * already names the status ("0.2.0-alpha") is shown as it is, so the status is never repeated.
 */
export function releaseLabel(releaseId: string, version: string, notes: ReleaseNotes[]): string {
  const status = notes.find((n) => n.release_id === releaseId)?.status;
  if (!status || status === "release") return version;
  const named = new RegExp(`(^|[^a-z])${status}([^a-z]|$)`, "i").test(version);
  return named ? version : `${status} ${version}`;
}

const isSeparator = (ch: string | undefined) => ch === " " || ch === "-" || ch === "_" || ch === ".";

/**
 * The version for "Patch <version> notes": the display version without a leading or trailing
 * status ("0.2.0-alpha" → "0.2.0", "alpha 0.4.2" → "0.4.2"), which the tag shows instead.
 * A status in the middle ("0.2.0-alpha.1") is part of the version and stays.
 */
export function patchVersion(version: string, status: ReleaseNotes["status"]): string {
  const v = version.trim();
  const lower = v.toLowerCase();
  if (lower.endsWith(status) && isSeparator(v[v.length - status.length - 1])) {
    return v.slice(0, v.length - status.length - 1).trim() || v;
  }
  if (lower.startsWith(status) && isSeparator(v[status.length])) {
    return v.slice(status.length + 1).trim() || v;
  }
  return v;
}

/** The tag in the Patch Notes meta row: "Alpha", "Beta" or "Release". */
export const statusTag = (status: ReleaseNotes["status"]) => status[0].toUpperCase() + status.slice(1);

export const formatCount = (n: number) => n.toLocaleString("en-US");

const GENERIC_FAILURE =
  "Something went wrong. Try again. If it keeps happening, use Export diagnostics in Settings → Troubleshooting.";

/** The catalog line for a launcher that can't use the latest release (#272). */
const updateNeeded = (short: string) =>
  `A launcher update is needed for the latest ${short} · Settings → Launcher → Check for updates`;

/** "2147483648 bytes needed, 1073741824 free on …" (preflight.rs) → "2.0 GB needed, 1.0 GB free. ". */
function spaceText(message: string): string {
  const m = /^(\d+) bytes needed, (\d+) free/.exec(message);
  return m ? `${formatBytes(Number(m[1]))} needed, ${formatBytes(Number(m[2]))} free. ` : "";
}

/** Safe player wording for `alpha_loader_settings` (#361), keyed only by Rust's fixed reason token. */
const ALPHA_LOADER_SETTINGS_FALLBACK =
  "Alpha League is blocked by a D2RLoader setting. Check D2RLoader Settings (or d2rloader/config/d2rloader.toml), then try Play again.";

// UI tab, section, and toggle labels below are verified on pinned D2RLoader 1.4.0-beta
// (`d2rloader.mpq` `data/local/lng/strings/d2rloader.json` and `D2RCore.dll`).
// Settings with no 1.4.0-beta UI control (ask_before_mod_extensions, trusted_mods,
// launch_arguments) keep concise file instructions.
const ALPHA_LOADER_SETTING_COPY: Record<string, string> = {
  enable_console:
    "Alpha League can't start while Enable Developer Console is on. Start D2RLoader (or Standard), open the D2RLoader button on the main menu → General → Modding Tools, turn off Enable Developer Console, apply changes, close the game, and try Play again.",
  launch_arguments_debug:
    "Alpha League can't start while launch_arguments includes a debug option. Remove debug flags from it in d2rloader/config/d2rloader.toml, then try Play again.",
  debug_enabled:
    "Alpha League can't start while D2RLoader debug tools are on. Turn off Enable Developer Console in D2RLoader (General → Modding Tools), and remove any debug flag from launch_arguments in d2rloader/config/d2rloader.toml if present, then try Play again.",
  allow_mod_extensions:
    "Alpha League can't start while Allow mod extensions is off. Start D2RLoader (or Standard), open the D2RLoader button on the main menu → General → Advanced, turn on Allow mod extensions, apply changes, close the game, and try Play again.",
  ask_before_mod_extensions:
    "Alpha League can't start because ask_before_mod_extensions is turned off. Set ask_before_mod_extensions = true (or remove that line) under [d2rloader.advanced] in d2rloader/config/d2rloader.toml, then try Play again.",
  trusted_mods:
    `Alpha League can't start because trusted_mods includes a wildcard or an unexpected ${LEAGUE.folder} entry. Remove wildcards (* or ?) and any ${LEAGUE.folder} entry from it in d2rloader/config/d2rloader.toml, then try Play again.`,
  mod_extensions_unchecked:
    "Alpha League can't start because a D2RLoader extension setting skips checks for Alpha League. Turn on Allow mod extensions in D2RLoader (General → Advanced), and review [d2rloader.advanced] in d2rloader/config/d2rloader.toml, then try Play again.",
  config_ambiguous:
    "Alpha League can't start because there is an extra d2rloader.toml in the D2R folder. Remove or rename that root file so only d2rloader/config/d2rloader.toml is used, then try Play again.",
  config_missing:
    "Alpha League can't start because d2rloader/config/d2rloader.toml is missing. Start D2RLoader once (or launch Standard) so it creates the file, then try Alpha League again.",
  config_not_regular:
    "Alpha League can't start because d2rloader/config/d2rloader.toml (or its folder) is a link or not a regular file. Replace it with a normal folder and file, then try Play again.",
  config_changed:
    "Alpha League couldn't finish checking d2rloader/config/d2rloader.toml because it changed during launch. Close anything editing it and try Play again.",
  config_duplicate_key:
    "Alpha League can't start because d2rloader/config/d2rloader.toml defines the same setting more than once. Remove the duplicate key, then try Play again.",
  config_malformed:
    "Alpha League can't start because d2rloader/config/d2rloader.toml isn't valid TOML. Fix or remove the syntax error, then try Play again.",
  config_bad_type:
    "Alpha League can't start because a setting in d2rloader/config/d2rloader.toml has the wrong value type. Fix the value type, then try Play again.",
  launch_arguments_mod:
    "Alpha League can't start because launch_arguments specifies a -mod option. Remove -mod from it in d2rloader/config/d2rloader.toml, then try Play again.",
  launch_arguments_invalid:
    "Alpha League can't start because launch_arguments has an invalid value. Set it to plain text (or a list of text values) in d2rloader/config/d2rloader.toml, then try Play again.",
  trusted_mods_invalid:
    "Alpha League can't start because trusted_mods couldn't be read safely. Set it to a list of mod names in d2rloader/config/d2rloader.toml, then try Play again.",
  config_invalid:
    "Alpha League can't start because d2rloader/config/d2rloader.toml is invalid or unreadable. Check it for errors, then try Play again.",
  mod_config_unsafe:
    `Alpha League can't start because its release loader config (mods/${LEAGUE.folder}/d2rloader/config/d2rloader.toml) contains a disallowed setting. Wait for an updated release or use Export diagnostics in Settings → Troubleshooting.`,
};

function alphaLoaderSettingsText(message: string): string {
  const m = /^([a-z_]+):/.exec(message);
  return m && Object.hasOwn(ALPHA_LOADER_SETTING_COPY, m[1]) ? ALPHA_LOADER_SETTING_COPY[m[1]] : ALPHA_LOADER_SETTINGS_FALLBACK;
}

// Alpha's HeldExtensions refusal also reaches Standard Play during recovery.
// Match only known diagnostics and keep paths and Windows errors out of the toast.
function heldExtensionsText(message: string): string {
  const restoring = message.startsWith('Alpha League refused: HeldExtensions("could not put back ');
  if (message.endsWith('; both files are kept")')) {
    return `A global D2RLoader plugin or patch has the same name as one in ${LEAGUE.held}. Both files were kept. Move the matching file from d2rloader/plugins or d2rloader/patches to a backup folder outside the game, then try Play again.`;
  }
  if (message.startsWith('Alpha League refused: HeldExtensions("could not set aside ') || restoring) {
    const action = restoring ? "restore" : "set aside";
    return `The launcher couldn't ${action} a global D2RLoader plugin or patch. The file may be locked. Close the game and any apps using the file, then try Play again.`;
  }
  return `The launcher couldn't safely move a global D2RLoader plugin or patch. Check d2rloader/plugins, d2rloader/patches and ${LEAGUE.held} for missing or changed files or links. Keep your backups and try Play again.`;
}

/** Player wording for any launcher error, by code. Rust's `message` is a diagnostic and is never
 *  shown (it carries paths and byte counts); insufficient_space only has its sizes read out of it,
 *  and Alpha refusals only select static guidance from known diagnostics.
 *  Every toast an error reaches uses this: operation outcomes, failed actions, tray requests, Settings. */
export function operationFailureText(error: unknown, short: string): string {
  const e = isLauncherError(error) ? error : null;
  switch (e?.code) {
    case "access_denied":
      return `Windows blocked a change to the ${short} folder; close Explorer windows in it and try again.`;
    case "alpha_loader_settings":
      return alphaLoaderSettingsText(e.message);
    case "inventory_mismatch":
      if (e.message.startsWith("Alpha League refused: GlobalExtensions(")) {
        return "Alpha League can't start while global D2RLoader plugins or patches are active. Close any apps adding files to d2rloader/plugins or d2rloader/patches, then try Play again.";
      }
      return `The files in the ${short} folder aren't the ones the launcher installed. Choose Repair or Clean install… in the ⋯ menu.`;
    case "mandatory_setting_conflict":
      return `Settings you changed stop this ${short} release from installing over them. Choose Clean install… in the ⋯ menu.`;
    case "insufficient_space":
      return `Not enough free disk space: ${spaceText(e.message)}Free up space, then try again.`;
    case "operation_in_progress":
      // The same code means the launcher is quitting, so the copy fits both.
      // Another product's operation refuses Play and location changes too.
      return "The launcher is busy with another change, or is closing. Wait for it to finish, then try again.";
    case "recovery_required":
      if (e.message.startsWith("Alpha League refused: HeldExtensions(")) {
        return heldExtensionsText(e.message);
      }
      return `An earlier change to ${short} didn't finish. Choose Check again to restore it.`;
    case "download_failed":
      return "The download failed. Check your connection, then try again.";
    case "verification_failed":
    case "unsafe_archive_entry":
      return "The download didn't pass its safety check, so nothing was changed. Try again.";
    case "release_changed":
      return `${short} has a newer release than the one checked. Try again.`;
    case "game_running":
      return "Quit Diablo II: Resurrected, then try again.";
    case "launcher_update_required":
      return updateNeeded(short);
    case "metadata_invalid":
    case "unsupported_contract_version":
      return `The latest ${short} release information couldn't be read. Try again later.`;
    case "product_not_installed":
      return `${short} isn't installed at this D2R location.`;
    case "d2r_not_found":
      return `Diablo II: Resurrected wasn't found. Choose its folder in Settings → ${short}.`;
    case "game_build_unsupported":
    case "loader_not_ready":
      return `${short} can't be played yet. Its page says what to do.`;
    case "launch_failed":
      return "The game couldn't be started. Try again.";
    case "cancelled":
      return "Cancelled.";
    case "clean_install_consent_required":
      return "That change needs your confirmation first. Try again.";
    default:
      return GENERIC_FAILURE;
  }
}

/** The status line for a catalog failure that isn't plain offline; null when it is. */
export function catalogProblemText(error: LauncherError, short: string): string | null {
  if (error.code === "launcher_update_required") return updateNeeded(short);
  if (error.code === "metadata_invalid" || error.code === "unsupported_contract_version") {
    return `The latest ${short} release information couldn't be read · Try again later`;
  }
  return null;
}

