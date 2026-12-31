// Picks the LauncherApi implementation: live under Tauri, fixtures in tests and a plain browser.
// In dev builds, `?fixture=<key>` selects a fixture scene even under Tauri.
import {
  ACCESS_STATES,
  ACCOUNT_STATES,
  ALPHA_SETUP_STATES,
  ALPHA_UPDATE_STATES,
  createFixtureApi,
  DEFAULT_SCENE,
  LEAGUE_STATES,
  CACHE_STATES,
  BOARD_STATES,
  SCENES,
  sceneByKey,
  type AccountFixture,
} from "./fixtures";
import { createLiveApi } from "./live";
import { withDelay } from "./slow";
import type { LauncherApi } from "./types";

export interface SelectedApi extends LauncherApi {
  dispose(): void;
}

export type Selection =
  | { ok: true; mode: "live"; api: SelectedApi }
  | { ok: true; mode: "fixture"; api: SelectedApi; key: string }
  | { ok: false; error: string };

export const FIXTURE_KEYS: readonly string[] = SCENES.map((s) => s.key);

export function selectApi(search: string, dev: boolean, live = false): Selection {
  const asked = dev ? new URLSearchParams(search).get("fixture") : null;
  if (asked === null && live) {
    return { ok: true, mode: "live", api: { ...createLiveApi(), dispose: () => {} } };
  }
  const key = asked ?? DEFAULT_SCENE;
  if (!sceneByKey(key)) {
    return { ok: false, error: `Unknown fixture "${key}". Known fixtures: ${FIXTURE_KEYS.join(", ")}.` };
  }
  const params = new URLSearchParams(search);
  // `&slow=<ms>` delays click-driven calls, to preview busy states (issue 138).
  const slow = dev ? Number(params.get("slow")) : 0;
  // `&account=`, `&access=`, `&league=`, `&cache=` and `&board=` pick the fixture's account and Alpha League side (#328).
  const pick = <T extends string>(name: string, known: readonly T[]): T | undefined =>
    known.find((v) => v === params.get(name));
  const account: AccountFixture = {
    account: pick("account", ACCOUNT_STATES) ?? "unavailable", // like every pd2rX build: no account service
    access: pick("access", ACCESS_STATES),
    league: pick("league", LEAGUE_STATES),
    cache: pick("cache", CACHE_STATES),
    board: pick("board", BOARD_STATES),
    alphaSetup: pick("alpha_setup", ALPHA_SETUP_STATES),
    alphaUpdate: pick("alpha_update", ALPHA_UPDATE_STATES),
  };
  const api = createFixtureApi(key, { account });
  return { ok: true, mode: "fixture", api: slow > 0 ? withDelay(api, slow) : api, key };
}

export type { LauncherApi } from "./types";
