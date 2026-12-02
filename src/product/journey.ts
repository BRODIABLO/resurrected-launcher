import type { Inspection, ProductState, ProgressEvent } from "../api/types";

/** The journey keys in docs/specs/launcher-ui.md that come from product state (dialogs and the menu
 *  — `d2r-choose`, `save-breaking`, `manage`, `uninstall` — sit on top of one of these). */
export type Journey =
  | "d2r-missing"
  | "loader-missing"
  | "install"
  | "downloading"
  | "applying"
  | "cancelling"
  | "ready"
  | "update"
  | "blocked"
  | "running"
  | "startup-failed"
  | "repair"
  | "repair-needed"
  | "offline"
  | "offline-empty";

const APPLYING: ProgressEvent["phase"][] = ["activating", "committing", "cleaning_up", "recovering"];
/** Boundaries after which files have left the live folder: checking them then is still final application (#307). */
const MOVED = ["live_moved_to_backup", "clean_install_backup_made", "staged_moved_to_live", "player_files_carried_forward"];

/** Derives the journey state from `ProductState` and the latest `ProgressEvent`. */
export function journeyOf(state: ProductState, progress: ProgressEvent | null): Journey {
  if (state.running) {
    if (state.cancelling) return "cancelling";
    if (state.running === "repair") return "repair";
    if (state.running === "uninstall") return "applying";
    if (progress && APPLYING.includes(progress.phase)) return "applying";
    if (progress?.phase === "verifying" && MOVED.includes(progress.boundary ?? "")) return "applying";
    return "downloading";
  }
  const offline = state.catalog.status === "failed";
  switch (state.readiness.status) {
    case "d2r_missing":
      return "d2r-missing";
    case "running":
      return "running";
    case "loader_unsupported":
    case "loader_modified":
      // The recommended release allows this loader: Update fixes it (#267).
      if (state.readiness.update_fixes && state.recommended) return "update";
      return "loader-missing";
    case "loader_missing":
      return "loader-missing";
    case "build_unsupported":
      // The recommended release supports this D2R build: Update fixes it (#249).
      return state.readiness.update_fixes && state.recommended ? "update" : "blocked";
    case "recovery_required":
      return "blocked";
    case "repair_needed":
      return "repair-needed";
    case "not_installed":
      return state.recommended ? "install" : "offline-empty";
    case "update_available":
      return "update"; // a startup failure shows as a notice on the update row (#267)
    case "ready":
      if (state.startup_failed) return "startup-failed";
      return offline ? "offline" : "ready";
  }
}

/** Sidebar badge: progress %, ↑ update, ● running, ! error. */
export type Badge = { kind: "progress"; text: string } | { kind: "update" } | { kind: "running" } | { kind: "error" };

export function badgeOf(journey: Journey, percent: number | null): Badge | null {
  switch (journey) {
    case "downloading":
    case "applying":
    case "repair":
    case "cancelling":
      return { kind: "progress", text: percent === null ? "…" : `${percent}%` };
    case "update":
      return { kind: "update" };
    case "running":
      return { kind: "running" };
    case "blocked":
    case "startup-failed":
    case "repair-needed":
      return { kind: "error" };
    default:
      return null;
  }
}

/** True when the state shows a notice on Overview (Patch Notes points to it with a red dot). */
export function hasNotice(journey: Journey): boolean {
  return ["d2r-missing", "loader-missing", "blocked", "startup-failed", "repair-needed"].includes(journey);
}

/** What the install inspection found in the product folder while no release is installed (issue 126):
 *  - `none`: nothing of the release yet (or not inspected yet): a plain Install.
 *  - `adoptable`: every release file is already there with its bytes: Adopt, no download.
 *  - `incomplete`: some release files are there, none differ, some are missing: Install adds them.
 *  - `different`: files differ from the release (an older version or edited managed files), so
 *    Install is refused; only Clean install, with consent, replaces them. */
export type Existing = "none" | "adoptable" | "incomplete" | "different";

export function existingOf(inspection: Inspection | null): Existing {
  if (!inspection) return "none";
  if (inspection.conflicts.length > 0) return "different";
  if (inspection.files_kept === 0) return "none";
  return inspection.files_added === 0 && inspection.files_replaced_or_removed === 0 ? "adoptable" : "incomplete";
}
