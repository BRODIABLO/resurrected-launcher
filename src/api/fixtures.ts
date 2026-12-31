// Fixture implementation of `LauncherApi`: one named scene per journey key in
// docs/specs/launcher-ui.md, plus `quit-busy`. Copy, versions and paths are illustrative.
// Nothing here talks to native code; every call is recorded in `calls` for tests.
import type {
  AccountStatus,
  AlphaAccess,
  AlphaChallenges,
  AlphaLeagueStatus,
  AlphaPublicStandings,
  AlphaSync,
  GameLocation,
  Inspection,
  LauncherApi,
  LauncherError,
  NewsState,
  OperationKind,
  OperationOutcome,
  OperationRequest,
  ProductState,
  ProgressEvent,
  ReleaseNotes,
  TrayRequest,
  Unlisten,
} from "./types";

/** What the UI opens on its own when a scene loads (a dialog, the menu, or an operation). */
export type SceneOpen = "d2r-choose" | "uninstall" | "manage" | "repair" | "clean-install" | "quit";

export interface Scene {
  key: string;
  label: string;
  /** The product the window opens on (defaults to PD2R). */
  product?: string;
  state: ProductState;
  notes: ReleaseNotes[];
  news: Record<string, NewsState>;
  locations: GameLocation[];
  /** Events replayed to `onProgress`: the first at once, then one per tick. */
  progress?: ProgressEvent[];
  /** Start at the last progress event instead of the first (replaying the ones before it). */
  progressAtEnd?: boolean;
  open?: SceneOpen;
  /** Dev and tests: what the second `refreshCatalog` (the first is startup's) changes in the state, as a newly published release would (#282). */
  afterRefresh?: Partial<ProductState>;
  /** Overrides of what `inspectOperation` answers, per kind (an existing install, issue 126). */
  inspections?: Partial<Record<OperationKind, Partial<Inspection>>>;
}

const GB = 1024 ** 3;
const MB = 1024 ** 2;
const DAY = 86_400_000;
const NOW = Date.now();
const iso = (daysAgo: number) => new Date(NOW - daysAgo * DAY).toISOString().slice(0, 10);

const NOTES_042 = `Loot filter fixes, corruption lines on items and a stash crash fix.

#### Loot filter

- Rune names highlight again in the default filter.
- Custom filters keep their colours after an update.

#### Fixes

- Fixed a crash when opening the stash with a full cube.
- Fixed mercenary equipment resetting after a zone change.`;

const NOTES_041 = `TCP/IP co-op join fixes and early Act 1 drop rates.

#### Co-op

- TCP/IP games now list correctly on the join screen.
- Players joining mid-game keep their party.

#### Balance

- Rebalanced early Act 1 drop rates.`;

const r = (version: string, daysAgo: number, notes: string | null): ReleaseNotes => ({
  release_id: `pd2r-${version}-alpha`,
  display_version: version,
  release_date: iso(daysAgo),
  status: "alpha",
  notes,
});

const installed = (version: string) => ({
  product_id: "pd2rx",
  release_id: `pd2r-${version}-alpha`,
  display_version: version,
  manifest_sha256: "0".repeat(64),
  installed_at: Math.floor(NOW / 1000) - 20 * 86_400,
  verified: true,
  d2r_location: null,
});

const summary = (version: string) => ({
  release_id: `pd2r-${version}-alpha`,
  display_version: version,
});

const LOCATION: GameLocation = {
  path: "C:\\Program Files (x86)\\Diablo II Resurrected",
  build: "3.3.0",
  store: "battle_net",
  installed_products: ["pd2rx"],
};

const LOCATIONS: GameLocation[] = [
  LOCATION,
  { path: "D:\\Games\\Diablo II Resurrected", build: "3.3.0", store: "unknown", installed_products: [] },
];

/** EOD and Classic need an older D2RLoader than PD2R, so they live in their own copy of D2R. */
const SIBLING_LOCATION: GameLocation = {
  path: "D:\\Games\\Diablo II Resurrected (1.3.1)",
  build: "3.4.95032",
  store: "unknown",
  installed_products: ["project-09", "project-classic"],
};
const siblingRelease = (id: string) => ({ release_id: `${id}-0.1.0`, display_version: "0.1.0" });
const siblingNotes = (id: string, notes: string): ReleaseNotes => ({
  ...siblingRelease(id),
  release_date: iso(1),
  status: "alpha",
  notes,
});
const SIBLING_NOTES = {
  "project-09": siblingNotes(
    "project-09",
    `Lord of Destruction 1.09d on Diablo II: Resurrected.

#### Items and drops

- Uniques, sets, runewords, affixes, cube recipes and treasure classes come from 1.09d.

#### Skills

- Skill values from 1.09d, with no synergies.`,
  ),
  "project-classic": siblingNotes(
    "project-classic",
    `Diablo II before the expansion, as it played in 1.06b.

#### Characters

- Five classes and four acts, with 1.06b's skills and no synergies.

#### Monsters

- No monster is immune, and each extra player adds a full life bar.`,
  ),
};

const NEWS: Record<string, NewsState> = {
  pd2rx: {
    status: "ok",
    items: [
      {
        tag: "Announcement",
        title: "TCP/IP co-op testing weekend",
        summary: "Two days of open direct co-op games on the alpha.",
        published: iso(7),
      },
      {
        tag: "Guide",
        title: "Backing up your saves before an update",
        summary: "Where D2R keeps characters and stash, and how to copy them somewhere safe first.",
        published: iso(14),
      },
      { tag: "Guide", title: "Setting up D2RLoader", published: iso(30) },
    ],
  },
  "project-09": { status: "ok", items: [] },
  "project-classic": { status: "ok", items: [] },
};

const OFFLINE_NEWS: Record<string, NewsState> = {
  pd2rx: { status: "offline" },
  "project-09": { status: "offline" },
};

function base(overrides: Partial<ProductState> = {}): ProductState {
  return {
    product_id: "pd2rx",
    installed: installed("0.4.2"),
    recommended: summary("0.4.2"),
    running: null,
    location: LOCATION,
    readiness: { status: "ready" },
    running_game: null,
    loader_guidance: null,
    catalog: { status: "refreshed" },
    cancelling: false,
    startup_failed: null,
    ...overrides,
  };
}

const progress = (
  kind: OperationKind,
  phase: ProgressEvent["phase"],
  bytes: [number, number] | null,
  files: [number, number] | null = null,
): ProgressEvent => ({
  product_id: "pd2rx",
  kind,
  phase,
  boundary: null,
  bytes_done: bytes?.[0] ?? null,
  bytes_total: bytes?.[1] ?? null,
  files_done: files?.[0] ?? null,
  files_total: files?.[1] ?? null,
});

const download = (startMb: number, steps: number): ProgressEvent[] =>
  Array.from({ length: steps }, (_, i) => progress("install", "downloading", [(startMb + i * 12) * MB, 1.2 * GB]));

const offlineCatalog: LauncherError = { code: "download_failed", message: "The release catalog couldn't be reached." };

const NOTES_READY = [r("0.4.2", 3, NOTES_042)];
const NOTES_UPDATE = [r("0.4.2", 3, NOTES_042), r("0.4.1", 21, NOTES_041)];

const scene = (s: Omit<Scene, "notes" | "news" | "locations"> & Partial<Scene>): Scene => ({
  notes: NOTES_READY,
  news: NEWS,
  locations: LOCATIONS,
  ...s,
});

const notInstalled = { installed: null, readiness: { status: "not_installed" } as const };

/** In the spec's journey table order, then the extra scenes. */
export const SCENES: readonly Scene[] = [
  scene({
    key: "d2r-missing",
    label: "D2R not found",
    state: base({ ...notInstalled, location: null, readiness: { status: "d2r_missing" } }),
    notes: [],
  }),
  scene({
    key: "d2r-choose",
    label: "Choose D2R location",
    state: base({ ...notInstalled, location: null, readiness: { status: "d2r_missing" } }),
    notes: [],
    open: "d2r-choose",
  }),
  scene({
    key: "loader-missing",
    label: "Loader not ready",
    state: base({
      readiness: { status: "loader_missing" },
      loader_guidance: { found: null, allowed: ["1.3.1-beta"], download_page: "https://www.nexusmods.com/diablo2resurrected/mods/1119?tab=files&file_id=6442", needed_by: [] },
    }),
  }),
  scene({
    key: "loader-modified",
    label: "Loader not official",
    state: base({
      readiness: { status: "loader_modified", file: "D2RLoader.exe", version: "1.3.1-beta" },
      loader_guidance: { found: "1.3.1-beta", allowed: ["1.3.1-beta"], download_page: "https://www.nexusmods.com/diablo2resurrected/mods/1119?tab=files&file_id=6442", needed_by: [] },
    }),
  }),
  scene({ key: "install", label: "Ready to install", state: base(notInstalled), notes: [r("0.4.2", 3, NOTES_042)] }),
  scene({
    key: "adopt",
    label: "Existing install to adopt",
    state: base(notInstalled),
    notes: [r("0.4.2", 3, NOTES_042)],
    inspections: { install: { files_added: 0, files_replaced_or_removed: 0, files_kept: 2341, space_needed: 0, download_bytes: 0 } },
  }),
  scene({
    key: "clean-install",
    label: "Existing install that differs",
    state: base(notInstalled),
    notes: [r("0.4.2", 3, NOTES_042)],
    inspections: {
      install: {
        files_added: 1200,
        files_replaced_or_removed: 0,
        files_kept: 1141,
        conflicts: [{ type: "unknown_file", path: "PD2Resurrected.mpq/data/global/excel/charstats.txt" }],
      },
      clean_install: {
        files_added: 2341,
        files_replaced_or_removed: 0,
        preserved: ["lootfilter/default.filter"],
        backup_only: [
          "d2rloader/config/d2rloader.toml",
          ...Array.from({ length: 100 }, (_, i) => `PD2Resurrected.mpq/data/global/excel/old-${i}.txt`),
        ],
        settings_reset: [
          {
            type: "setting",
            file: "d2rloader/config/d2rloader.toml",
            key: "d2rcore.save_format.mode",
            required: "pd2rx",
            found: "vanilla",
          },
        ],
      },
    },
    open: "clean-install",
  }),
  scene({
    key: "downloading",
    label: "Install progress",
    state: base({ ...notInstalled, running: "install" }),
    notes: [r("0.4.2", 3, NOTES_042)],
    progress: download(540, 40),
  }),
  scene({
    key: "applying",
    label: "Final application",
    state: base({ ...notInstalled, running: "install" }),
    notes: [r("0.4.2", 3, NOTES_042)],
    progressAtEnd: true,
    progress: [
      progress("install", "downloading", [1.2 * GB, 1.2 * GB]),
      { ...progress("install", "activating", null, [12_480, 29_756]), boundary: "live_moved_to_backup" },
    ],
  }),
  // issue 307: after the download, each step shows its own measure, never the download's 100%.
  scene({
    key: "unpacking",
    label: "Unpacking after download",
    state: base({ ...notInstalled, running: "install" }),
    notes: [r("0.4.2", 3, NOTES_042)],
    progressAtEnd: true,
    progress: [progress("install", "downloading", [1.2 * GB, 1.2 * GB]), progress("install", "extracting", [0.5 * GB, 1.2 * GB])],
  }),
  scene({
    key: "checking",
    label: "Checking unpacked files",
    state: base({ ...notInstalled, running: "install" }),
    notes: [r("0.4.2", 3, NOTES_042)],
    progressAtEnd: true,
    progress: [progress("install", "extracting", [1.2 * GB, 1.2 * GB]), progress("install", "verifying", null, [12_480, 29_756])],
  }),
  scene({
    key: "finishing",
    label: "Finishing up",
    state: base({ ...notInstalled, running: "install" }),
    notes: [r("0.4.2", 3, NOTES_042)],
    progressAtEnd: true,
    progress: [progress("install", "activating", null, [29_756, 29_756]), progress("install", "cleaning_up", null)],
  }),
  scene({
    key: "cancelling",
    label: "Safe stop",
    state: base({ ...notInstalled, running: "install", cancelling: true }),
    notes: [r("0.4.2", 3, NOTES_042)],
    progressAtEnd: true,
    progress: [progress("install", "downloading", [1.2 * GB, 1.2 * GB]), progress("install", "recovering", null)],
  }),
  scene({ key: "ready", label: "Ready", state: base() }),
  scene({
    key: "update",
    label: "Update vs play installed",
    state: base({ installed: installed("0.4.1"), readiness: { status: "update_available" } }),
    notes: NOTES_UPDATE,
  }),
  scene({
    key: "blocked",
    label: "Blocked prerequisites",
    state: base({ readiness: { status: "build_unsupported", found: "3.3.1" } }),
  }),
  scene({
    key: "build-unsupported-update",
    label: "Unsupported D2R build, update supports it",
    state: base({
      installed: installed("0.4.1"),
      recommended: summary("0.5.0"),
      readiness: { status: "build_unsupported", found: "3.3.1", update_fixes: true },
    }),
    notes: NOTES_UPDATE,
  }),
  scene({
    key: "loader-update",
    label: "Loader not allowed, update allows it",
    state: base({
      installed: installed("0.4.1"),
      readiness: { status: "loader_unsupported", found: "1.4.0", allowed: ["1.3.1-beta"], update_fixes: true },
      loader_guidance: { found: "1.4.0", allowed: ["1.3.1-beta"], download_page: "https://www.nexusmods.com/diablo2resurrected/mods/1119?tab=files&file_id=6442", needed_by: [] },
    }),
    notes: NOTES_UPDATE,
  }),
  scene({
    key: "recovery-required",
    label: "Recovery required",
    state: base({ readiness: { status: "recovery_required" } }),
  }),
  scene({
    key: "running",
    label: "Running",
    state: base({
      readiness: { status: "running", since: Math.floor(NOW / 1000) - 12 * 60 },
      running_game: { pid: 4242, image: "D2R.exe", since: Math.floor(NOW / 1000) - 12 * 60 },
    }),
  }),
  scene({ key: "startup-failed", label: "Startup failure", state: base({ startup_failed: { exit_code: 1 } }) }),
  scene({
    key: "startup-failed-update",
    label: "Startup failure, update available",
    state: base({ installed: installed("0.4.1"), readiness: { status: "update_available" }, startup_failed: { exit_code: 1 } }),
    notes: NOTES_UPDATE,
  }),
  scene({ key: "repair", label: "Repair", state: base(), open: "repair" }),
  scene({
    key: "mod-missing",
    label: "Mod folder deleted",
    state: base({ installed: installed("0.4.2"), readiness: { status: "repair_needed" }, mod_missing: true }),
  }),
  scene({
    key: "repair-needed",
    label: "Repair didn't finish",
    state: base({ installed: { ...installed("0.4.2"), verified: false }, readiness: { status: "repair_needed" } }),
  }),
  scene({ key: "manage", label: "Manage menu", state: base(), open: "manage" }),
  scene({ key: "uninstall", label: "Uninstall", state: base(), open: "uninstall" }),
  scene({
    key: "offline",
    label: "Offline",
    state: base({
      installed: installed("0.4.1"),
      recommended: null,
      catalog: { status: "failed", error: offlineCatalog },
    }),
    notes: [r("0.4.2", 3, null), r("0.4.1", 21, NOTES_041)],
    news: OFFLINE_NEWS,
  }),
  scene({
    key: "offline-empty",
    label: "Offline, never installed",
    state: base({ ...notInstalled, recommended: null, catalog: { status: "failed", error: offlineCatalog } }),
    notes: [],
    news: OFFLINE_NEWS,
  }),
  scene({
    key: "coming-soon",
    label: "Coming soon",
    product: "project-09",
    state: base({ ...notInstalled, product_id: "project-09", recommended: null, coming_soon: true }),
  }),
  ...(["project-09", "project-classic"] as const).flatMap((id) => {
    const key = id === "project-09" ? "09" : "classic";
    const own = { product_id: id, location: SIBLING_LOCATION, recommended: siblingRelease(id) };
    const notes = [SIBLING_NOTES[id]];
    return [
      scene({
        key: `${key}-ready`,
        label: `${key} ready`,
        product: id,
        notes,
        state: base({ ...own, installed: { ...installed("0.1.0"), ...siblingRelease(id), product_id: id } }),
      }),
      scene({ key: `${key}-install`, label: `${key} ready to install`, product: id, notes, state: base({ ...own, ...notInstalled }) }),
      scene({
        key: `${key}-shared-loader`,
        label: `${key} needs its own D2R folder`,
        product: id,
        notes,
        state: base({
          ...own,
          installed: null,
          location: LOCATION,
          readiness: { status: "loader_unsupported", found: "1.4.0-beta", allowed: ["1.3.1-beta"], update_fixes: false },
          loader_guidance: {
            found: "1.4.0-beta",
            allowed: ["1.3.1-beta"],
            download_page: "https://www.nexusmods.com/diablo2resurrected/mods/1119?tab=files&file_id=6442",
            needed_by: ["pd2rx"],
          },
        }),
      }),
    ];
  }),
  scene({
    key: "quit-busy",
    label: "Quit while busy",
    state: base({ ...notInstalled, running: "install" }),
    notes: [r("0.4.2", 3, NOTES_042)],
    progress: download(540, 40),
    open: "quit",
  }),
  scene({
    key: "ready-then-update",
    label: "Ready; the next catalog refresh finds 0.5.0",
    state: base(),
    afterRefresh: { recommended: summary("0.5.0"), readiness: { status: "update_available" } },
  }),
];

export const DEFAULT_SCENE = "ready";

export function sceneByKey(key: string): Scene | undefined {
  return SCENES.find((s) => s.key === key);
}

export interface Call {
  name: keyof LauncherApi;
  args: unknown[];
}

export interface FixtureApi extends LauncherApi {
  scene: Scene;
  calls: Call[];
  /** Stops the progress timer. */
  dispose(): void;
  /** Sends one progress event to every subscriber (tests). */
  emitProgress(event: ProgressEvent): void;
  /** Sends an operation outcome to every subscriber (tests). */
  emitOutcome(outcome: OperationOutcome): void;
  /** Sends a tray request to every subscriber (tests). */
  emitTrayRequest(request: TrayRequest): void;
  /** Reports the native window gaining focus (tests). */
  emitWindowFocus(): void;
  /** The folder the next `chooseGameLocation` picker returns; null cancels (the default). */
  picked: GameLocation | null;
  /** Ends an open fixture sign-in: signed in, or refused (tests). */
  finishSignIn(ok: boolean): void;
  /** Changes what the Alpha role check answers (tests: role removed, outage over). */
  setAccess(access: NonNullable<AccountFixture["access"]>): void;
  /** The service ends the session: the next role check or Alpha play answers "signed out" and native clears it (tests). */
  loseSession(): void;
}

/** Dev and tests: the account and Alpha League side of a fixture (#328), orthogonal to the scene. */
export interface AccountFixture {
  /** Default "signed_out". */
  account?: (typeof ACCOUNT_STATES)[number];
  /** The Discord display name native reports once signed in (#375); read at each sign-in, so tests can switch accounts.
   *  `account=signed_in_named` / `signed_in_long` set a normal or 32-character one. */
  displayName?: string;
  /** What the Alpha role check answers once signed in. Default "eligible". */
  access?: "eligible" | "not_eligible" | "unavailable";
  /** The #329 league status: "unavailable" (default: a build without a League season, #437) or the sync state. */
  league?: "unavailable" | AlphaSync["state"];
  /** Whose Alpha data this PC holds and whether its eligibility is current: "own" (default), "other" account, or "expired". */
  cache?: "own" | "other" | "expired";
  /** The public board native last fetched, the same for every account: "rows" (default), "empty" ladders,
   *  "none" (no active board), "old" (a previous season's board), "long" (a long season label) or "unknown"
   *  (a board while this build's season is not known). */
  board?: "rows" | "empty" | "none" | "old" | "long" | "unknown";
  /** Dev and tests: simulated first Alpha setup flow (#365). */
  alphaSetup?: "preparing" | "ready" | "error";
  /** Dev and tests: simulated direct Alpha update flow (#367). */
  alphaUpdate?: "updating" | "partial_error" | "standard_error" | "alpha_only";
}

export const ACCOUNT_STATES = ["unavailable", "signed_out", "signed_in", "signed_in_named", "signed_in_long"] as const;
const FIXTURE_NAMES: Partial<Record<(typeof ACCOUNT_STATES)[number], string>> = {
  signed_in_named: "Ember Wanderer",
  signed_in_long: "Abcdefghijklmnopqrstuvwxyz ABCDE",
};
export const ACCESS_STATES = ["eligible", "not_eligible", "unavailable"] as const;
export const LEAGUE_STATES = ["unavailable", "none", "pending", "committed", "kept_local"] as const;
export const CACHE_STATES = ["own", "other", "expired"] as const;
export const BOARD_STATES = ["rows", "empty", "none", "old", "long", "unknown"] as const;
export const ALPHA_SETUP_STATES = ["preparing", "ready", "error"] as const;
export const ALPHA_UPDATE_STATES = ["updating", "partial_error", "standard_error", "alpha_only"] as const;
const FIXTURE_ACCOUNT = "fixture-account";
/** Illustrative season id, like the one a #329 build pins. */
export const FIXTURE_SEASON = "alpha-1";
/** A season label far wider than the news column (`board=long`). */
export const FIXTURE_LONG_SEASON = "alpha-1-extended-winter-preseason-provisional-ladder-test";

export interface FixtureOptions {
  /** Milliseconds between progress events (default 1000). */
  tick?: number;
  account?: AccountFixture;
  /** Milliseconds until a fixture sign-in completes (default 1500); null waits for `finishSignIn` (tests). */
  signInMs?: number | null;
}

/** Illustrative public provisional standings; every name is made up. */
const STANDINGS: Omit<AlphaPublicStandings, "season"> = {
  fetched_at: Math.floor(NOW / 1000) - 300,
  softcore: [
    { rank: 1, character: "Ashwalker", class: "Sorceress", level: 84, fallen: false },
    { rank: 2, character: "Quietbolt", class: "Amazon", level: 81, fallen: false },
    { rank: 3, character: "Moorlight", class: "Druid", level: 77, fallen: false },
  ],
  hardcore: [
    { rank: 1, character: "Grimvale", class: "Paladin", level: 72, fallen: false },
    { rank: 2, character: "Thornreach", class: "Barbarian", level: 69, fallen: true },
    { rank: 3, character: "Emberwake", class: "Necromancer", level: 64, fallen: false },
  ],
};

/** Like native: the cache owner, an eligibility that counts only while that account is signed in and eligible,
 *  and the public board, which never depends on either. */
function leagueStatus({ league, cache, board }: AccountFixture, eligibleNow: boolean): AlphaLeagueStatus {
  const sync: Record<AlphaSync["state"], AlphaSync> = {
    none: { state: "none" },
    pending: { state: "pending", retry_after: null },
    committed: { state: "committed", at: Math.floor(NOW / 1000) - 600 },
    kept_local: { state: "kept_local", reason: "conflict" },
  };
  if (!league || league === "unavailable") return { state: "unavailable" };
  const nowS = Math.floor(Date.now() / 1000);
  const eligible_until = cache === "expired" ? nowS - 60 : cache !== "other" && eligibleNow ? nowS + 3600 : null;
  const account_id = cache === "other" ? "other-fixture-account" : FIXTURE_ACCOUNT;
  const season = board === "long" ? FIXTURE_LONG_SEASON : FIXTURE_SEASON;
  const rows = board === "empty" ? { softcore: [], hardcore: [] } : structuredClone(STANDINGS);
  return {
    state: "available",
    season: board === "unknown" ? null : season,
    account_id,
    eligible_until,
    sync: sync[league],
    public_standings: board === "none" ? null : { ...rows, season: board === "old" ? "alpha-0" : season, fetched_at: STANDINGS.fetched_at },
  };
}

/** Illustrative account-wide challenge track; every id and label is made up. */
function challengeTrack(completed: number): AlphaChallenges {
  return {
    season: FIXTURE_SEASON,
    build: "pd2r-alpha-fixture",
    frozen: false,
    end: null,
    catalog: { revision: 1, sha256: "0".repeat(64) },
    completed,
    objectives: Array.from({ length: 12 }, (_, i) => ({
      id: `fixture-${i + 1}`,
      label: `Fixture objective ${i + 1}`,
      value: i < completed ? 1 : 0,
      target: 1,
      done: i < completed,
    })),
    rewards: [3, 6, 9, 12].map((objectives, i) => ({
      id: `fixture-milestone-${i + 1}`,
      label: `Fixture milestone ${i + 1}`,
      objectives,
      reward: null,
      unlocked: completed >= objectives,
    })),
    facts: { level: 85 },
  };
}

const refuse = (code: LauncherError["code"], message: string): Promise<never> =>
  Promise.reject({ code, message } satisfies LauncherError);

/** A fresh fixture API for one scene. Mutations stay inside this instance. */
export function createFixtureApi(key: string, options: FixtureOptions = {}): FixtureApi {
  const found = sceneByKey(key);
  if (!found) throw new Error(`Unknown fixture "${key}"`);
  const s: Scene = structuredClone(found);
  const tick = options.tick ?? 1000;
  const calls: Call[] = [];
  let state = s.state;
  let detected: GameLocation[] = [];
  let refreshes = 0;
  let script = s.progress ?? [];
  let step = s.progressAtEnd ? script.length - 1 : 0;
  let timer: ReturnType<typeof setInterval> | undefined;
  const changed = new Set<() => void>();
  const progressed = new Set<(e: ProgressEvent) => void>();
  const outcomes = new Set<(o: OperationOutcome) => void>();
  const trays = new Set<(r: TrayRequest) => void>();
  const windowFocus = new Set<() => void>();
  const acct = options.account ?? {};
  if (acct.account?.startsWith("signed_in")) acct.displayName ??= FIXTURE_NAMES[acct.account];
  const signedIn = (): AccountStatus =>
    acct.displayName === undefined
      ? { state: "signed_in", account_id: FIXTURE_ACCOUNT }
      : { state: "signed_in", account_id: FIXTURE_ACCOUNT, display_name: acct.displayName };
  let account: AccountStatus = acct.account?.startsWith("signed_in")
    ? signedIn()
    : { state: (acct.account as "unavailable" | "signed_out" | undefined) ?? "signed_out" };
  let access = acct.access ?? "eligible";
  let sessionLost = false;
  let alphaNeedsUpdate = acct.alphaUpdate === "alpha_only" || state.readiness.status === "update_available";
  let alphaUpdateAttempts = 0;
  const league = (): AlphaLeagueStatus => {
    const baseLeague = leagueStatus(acct, account.state === "signed_in" && access === "eligible");
    return baseLeague.state === "available" ? { ...baseLeague, update_available: alphaNeedsUpdate } : baseLeague;
  };
  const endSession = () => {
    sessionLost = false;
    account = { state: "signed_out" };
  };
  let signingIn: { finish: (ok: boolean) => void; cancel: () => void } | null = null;
  const signInMs = options.signInMs === undefined ? 1500 : options.signInMs;

  const record = (name: keyof LauncherApi, ...args: unknown[]) => calls.push({ name, args });
  const alphaTimers: ReturnType<typeof setTimeout>[] = [];
  let alphaSetupRunning = false;
  const emitAlphaProgress = (
    phase: ProgressEvent["phase"],
    bytes: [number, number] | null = null,
    files: [number, number] | null = null,
    kind: OperationKind = "install",
  ) =>
    progressed.forEach((h) =>
      h({
        product_id: "pd2r-alpha",
        kind,
        phase,
        boundary: null,
        bytes_done: bytes?.[0] ?? null,
        bytes_total: bytes?.[1] ?? null,
        files_done: files?.[0] ?? null,
        files_total: files?.[1] ?? null,
      }),
    );
  const laterAlpha = (ms: number, fn: () => void) => {
    alphaTimers.push(setTimeout(fn, ms));
  };
  const set = (next: Partial<ProductState>) => {
    state = { ...state, ...next };
    changed.forEach((h) => h());
  };
  const emit = (o: OperationOutcome) => outcomes.forEach((h) => h(o));
  const run = () => {
    clearInterval(timer);
    if (script.length > 1) {
      timer = setInterval(() => {
        if (step < script.length - 1) {
          step += 1;
          progressed.forEach((h) => h(script[step]));
        } else clearInterval(timer);
      }, tick);
    }
  };
  const subscribe = <T>(set: Set<T>, handler: T): Promise<Unlisten> => {
    set.add(handler);
    return Promise.resolve(() => void set.delete(handler));
  };
  const productOnly = (id: string) =>
    id === state.product_id ? null : refuse("unknown_product", `No release for ${id}.`);
  const openedPlugins = new Set<string>();
  const done = (name: keyof LauncherApi, ...args: unknown[]) => {
    record(name, ...args);
    return Promise.resolve();
  };

  const inspection = (request: OperationRequest): Inspection => {
    const release = state.recommended ?? {
      release_id: state.installed?.release_id ?? "",
      display_version: state.installed?.display_version ?? "",
    };
    return {
      product_id: request.product_id,
      kind: request.kind,
      release,
      files_replaced_or_removed: request.kind === "repair" ? 3 : 120,
      files_to_backup: request.kind === "uninstall" ? 2 : 0,
      files_added: request.kind === "install" ? 2341 : 4,
      files_kept: 0,
      preserved: request.kind === "uninstall" ? ["d2rloader/config.ini", "lootfilter/default.filter"] : [],
      backup_only: [],
      settings_reset: [],
      conflicts: [],
      space_needed: Math.round(3.6 * GB),
      download_bytes: Math.round(1.2 * GB),
      token: `${request.kind}-token`,
      ...s.inspections?.[request.kind],
    };
  };

  const api: FixtureApi = {
    scene: s,
    calls,
    emitProgress: (e) => progressed.forEach((h) => h(e)),
    emitOutcome: emit,
    emitTrayRequest: (r) => trays.forEach((h) => h(r)),
    emitWindowFocus: () => windowFocus.forEach((h) => h()),
    dispose: () => {
      clearInterval(timer);
      timer = undefined;
      alphaTimers.forEach(clearTimeout);
      alphaTimers.length = 0;
    },

    getProductState(id) {
      record("getProductState", id);
      return productOnly(id) ?? Promise.resolve(structuredClone(state));
    },
    inspectOperation(request) {
      record("inspectOperation", request);
      if (state.running) return refuse("operation_in_progress", "An operation is running.");
      return productOnly(request.product_id) ?? Promise.resolve(inspection(request));
    },
    startOperation(request, insp) {
      record("startOperation", request, insp);
      if (insp.token !== `${request.kind}-token`) return refuse("release_changed", "Inspect again.");
      if (insp.conflicts.length > 0) {
        return refuse("inventory_mismatch", "The product folder has files the launcher did not install.");
      }
      if (request.kind === "clean_install" && !request.consent_clean_install) {
        return refuse("clean_install_consent_required", "Clean install needs the player's consent.");
      }
      if (request.kind === "uninstall") {
        set({ installed: null, readiness: { status: "not_installed" } });
        emit({
          status: "succeeded",
          product_id: request.product_id,
          kind: "uninstall",
          report: { preserved: insp.preserved, remaining: ["lootfilter/my-filter.filter"], clean_install_backups: [] },
        });
        return Promise.resolve();
      }
      script =
        request.kind === "repair"
          ? Array.from({ length: 12 }, (_, i) => progress("repair", "verifying", null, [Math.min(2341, 1478 + i * 120), 2341]))
          : download(0, 100).map((e) => ({ ...e, kind: request.kind }));
      step = 0;
      set({ running: request.kind });
      progressed.forEach((h) => h(script[0]));
      run();
      return Promise.resolve();
    },
    cancelOperation(id) {
      record("cancelOperation", id);
      if (!state.running) return refuse("invalid_request", `${id} has no operation running`);
      const kind = state.running;
      set({ cancelling: true });
      setTimeout(() => {
        clearInterval(timer);
        set({ running: null, cancelling: false });
        emit({ status: "cancelled", product_id: id, kind });
      }, tick);
      return Promise.resolve();
    },
    recoverProduct(id) {
      record("recoverProduct", id);
      return Promise.resolve("nothing");
    },
    playProduct(id) {
      record("playProduct", id);
      const game = { pid: 4242, image: "D2R.exe", since: Math.floor(Date.now() / 1000) };
      set({ readiness: { status: "running", since: game.since }, running_game: game, startup_failed: null });
      return Promise.resolve(game);
    },
    refreshCatalog() {
      record("refreshCatalog");
      // The first call is startup's; the scene's release appears on the next.
      const found = ++refreshes > 1 ? s.afterRefresh : undefined;
      s.afterRefresh = found ? undefined : s.afterRefresh;
      set(found ?? {}); // like the backend, a state event always ends a refresh
      return Promise.resolve();
    },

    detectGameLocations(id) {
      record("detectGameLocations", id);
      detected = structuredClone(s.locations);
      return Promise.resolve(structuredClone(detected));
    },
    selectGameLocation(id, index) {
      record("selectGameLocation", id, index);
      if (state.readiness.status === "running") return refuse("game_running", "Quit the game first.");
      const chosen = detected[index];
      if (!chosen) return refuse("invalid_request", "No such detected location.");
      set({ location: chosen, readiness: state.installed ? { status: "ready" } : { status: "not_installed" } });
      return Promise.resolve(structuredClone(chosen));
    },
    chooseGameLocation(id) {
      record("chooseGameLocation", id);
      if (state.readiness.status === "running") return refuse("game_running", "Quit the game first.");
      const chosen = api.picked;
      if (!chosen) return Promise.resolve(null);
      // Like the backend, a remembered choice is followed by product-state-changed.
      set({ location: chosen, readiness: state.installed ? { status: "ready" } : { status: "not_installed" } });
      return Promise.resolve(structuredClone(chosen));
    },
    openLoaderDownloadPage: (productId) => done("openLoaderDownloadPage", productId),

    getReleaseNotes(id) {
      record("getReleaseNotes", id);
      return productOnly(id) ?? Promise.resolve(structuredClone(s.notes));
    },
    openFolder(id, folder) {
      record("openFolder", id, folder);
      // Like the backend: a plugins folder is created on its first open only.
      const key = `${id}/${folder}`;
      const created = folder.endsWith("plugins") && !openedPlugins.has(key);
      openedPlugins.add(key);
      return Promise.resolve(created);
    },
    previewDiagnostics(includeLog) {
      record("previewDiagnostics", includeLog);
      return Promise.resolve({
        text: `Launcher diagnostics (fixture)\nUser: <you>\nLog included: ${includeLog ? "yes" : "no"}`,
        never_included: ["Saves", "Account details"],
      });
    },
    saveDiagnostics(includeLog) {
      record("saveDiagnostics", includeLog);
      return Promise.resolve(true);
    },
    showDiagnosticsInFolder: () => done("showDiagnosticsInFolder"),
    copyLauncherLog() {
      record("copyLauncherLog");
      return Promise.resolve("[1760000000] launcher started by <you>\n");
    },
    openLogsFolder: () => done("openLogsFolder"),
    getStartWithWindows() {
      record("getStartWithWindows");
      return Promise.resolve(false);
    },
    setStartWithWindows: (enabled) => done("setStartWithWindows", enabled),

    minimizeWindow: () => done("minimizeWindow"),
    closeWindow: () => done("closeWindow"),
    startWindowDrag: () => done("startWindowDrag"),
    quitLauncher() {
      record("quitLauncher");
      if (state.running) return refuse("operation_in_progress", "An operation is running.");
      return Promise.resolve();
    },

    getNews(id) {
      record("getNews", id);
      return Promise.resolve(structuredClone(s.news[id] ?? { status: "ok", items: [] }));
    },
    openNewsLink: (id, index) => done("openNewsLink", id, index),
    openProductPage: (id) => done("openProductPage", id),
    openCommunityPage: () => done("openCommunityPage"),
    openSocialLink: (link) => done("openSocialLink", link),

    getAccountStatus() {
      record("getAccountStatus");
      return Promise.resolve(signingIn ? { state: "signing_in" } : structuredClone(account));
    },
    signIn() {
      record("signIn");
      if (account.state === "unavailable") return refuse("account_unavailable", "No account service in this build.");
      if (account.state === "signed_in") return refuse("invalid_request", "Already signed in.");
      if (signingIn) return refuse("operation_in_progress", "A sign-in is already open.");
      return new Promise<AccountStatus>((resolve, reject) => {
        let timer: ReturnType<typeof setTimeout> | undefined;
        const end = () => {
          clearTimeout(timer);
          signingIn = null;
        };
        signingIn = {
          finish: (ok) => {
            end();
            if (!ok) return reject({ code: "sign_in_refused", message: "Sign-in did not complete." } satisfies LauncherError);
            account = signedIn();
            resolve(structuredClone(account));
          },
          cancel: () => {
            end();
            reject({ code: "cancelled", message: "Sign-in cancelled." } satisfies LauncherError);
          },
        };
        const open = signingIn;
        if (signInMs !== null) timer = setTimeout(() => open.finish(true), signInMs);
      });
    },
    cancelSignIn() {
      record("cancelSignIn");
      const open = signingIn;
      open?.cancel();
      return Promise.resolve(open !== null);
    },
    signOut() {
      record("signOut");
      signingIn?.cancel();
      if (account.state !== "unavailable") account = { state: "signed_out" };
      return Promise.resolve(structuredClone(account));
    },
    getAlphaAccess() {
      record("getAlphaAccess");
      if (sessionLost) endSession();
      const answer: AlphaAccess =
        account.state !== "signed_in"
          ? { status: "signed_out" }
          : access === "unavailable"
            ? { status: "unavailable", retry_after: null }
            : { status: access };
      return Promise.resolve(answer);
    },
    getAlphaLeagueStatus() {
      record("getAlphaLeagueStatus");
      return Promise.resolve(league());
    },
    playAlpha() {
      record("playAlpha");
      if (sessionLost) endSession();
      if (league().state === "unavailable") return refuse("launch_failed", "Alpha League play isn't available in this launcher build.");
      if (account.state !== "signed_in") return refuse("not_signed_in", "Sign in first.");
      if (alphaSetupRunning) return refuse("operation_in_progress", "Alpha League setup is already running.");
      if (acct.alphaSetup === "preparing") {
        alphaSetupRunning = true;
        emitAlphaProgress("reusing");
        return new Promise(() => {
          laterAlpha(400, () => emitAlphaProgress("downloading", [175 * MB, 175 * MB]));
          laterAlpha(900, () => emitAlphaProgress("packing", null, [14_200, 32_558]));
        });
      }
      if (acct.alphaSetup === "ready") {
        alphaSetupRunning = true;
        emitAlphaProgress("reusing");
        return new Promise((_, reject) => {
          laterAlpha(200, () => emitAlphaProgress("packing", null, [32_558, 32_558]));
          laterAlpha(400, () => emitAlphaProgress("verifying", null, [32_558, 32_558]));
          laterAlpha(600, () => {
            alphaSetupRunning = false;
            emit({
              status: "succeeded",
              product_id: "pd2r-alpha",
              kind: "install",
              report: { preserved: [], remaining: [], clean_install_backups: [] },
            });
            reject({ code: "cancelled", message: "Alpha setup completed without launching." } satisfies LauncherError);
          });
        });
      }
      if (acct.alphaSetup === "error") {
        alphaSetupRunning = true;
        emitAlphaProgress("reusing");
        return new Promise((_, reject) => {
          laterAlpha(200, () => emitAlphaProgress("packing", null, [1_200, 32_558]));
          laterAlpha(450, () => {
            alphaSetupRunning = false;
            const error: LauncherError = {
              code: "insufficient_space",
              message: "4294967296 bytes needed, 1073741824 free on C:\\",
            };
            emit({ status: "failed", product_id: "pd2r-alpha", kind: "install", error });
            reject(error);
          });
        });
      }
      const game = { pid: 4343, image: "D2R.exe", since: Math.floor(Date.now() / 1000) };
      set({ readiness: { status: "running", since: game.since }, running_game: game, startup_failed: null });
      return Promise.resolve(game);
    },
    updateAlpha() {
      record("updateAlpha");
      if (sessionLost) endSession();
      if (league().state === "unavailable") return refuse("account_unavailable", "Alpha League isn't available in this launcher build.");
      if (account.state !== "signed_in") return refuse("not_signed_in", "Sign in first.");
      if (alphaSetupRunning) return refuse("operation_in_progress", "Alpha League update is already running.");
      const attempt = ++alphaUpdateAttempts;
      const target = state.recommended ?? { release_id: "pd2r-0.4.2-alpha", display_version: "0.4.2" };
      const needsStandard = state.readiness.status !== "ready" || state.installed?.release_id !== target.release_id;
      const finishStandard = () => {
        if (!needsStandard) return;
        set({
          installed: installed(target.display_version),
          readiness: { status: "ready" },
          startup_failed: null,
        });
      };

      if (acct.alphaUpdate === "updating") {
        alphaSetupRunning = true;
        emitAlphaProgress("planning", null, null, "update");
        return new Promise(() => {
          laterAlpha(150, () => emitAlphaProgress("downloading", [820 * MB, Math.round(1.2 * GB)], null, "update"));
          laterAlpha(350, () => emitAlphaProgress("reusing", null, null, "update"));
          laterAlpha(550, () => emitAlphaProgress("packing", null, [14_200, 32_558], "update"));
        });
      }

      if (acct.alphaUpdate === "partial_error" && attempt === 1) {
        alphaSetupRunning = true;
        emitAlphaProgress("downloading", [Math.round(1.2 * GB), Math.round(1.2 * GB)], null, "update");
        return new Promise((_, reject) => {
          laterAlpha(150, () => {
            finishStandard();
            alphaNeedsUpdate = true;
            emitAlphaProgress("reusing", null, null, "update");
          });
          laterAlpha(350, () => emitAlphaProgress("packing", null, [1_200, 32_558], "update"));
          laterAlpha(500, () => {
            alphaSetupRunning = false;
            const error: LauncherError = {
              code: "insufficient_space",
              message: "4294967296 bytes needed, 1073741824 free on C:\\",
            };
            emit({ status: "failed", product_id: "pd2r-alpha", kind: "update", error });
            reject(error);
          });
        });
      }

      if (acct.alphaUpdate === "standard_error" && attempt === 1) {
        alphaSetupRunning = true;
        emitAlphaProgress("downloading", [240 * MB, Math.round(1.2 * GB)], null, "update");
        return new Promise((_, reject) => {
          laterAlpha(250, () => {
            alphaSetupRunning = false;
            const error: LauncherError = {
              code: "download_failed",
              message: "Connection reset while downloading update.",
            };
            emit({ status: "failed", product_id: "pd2r-alpha", kind: "update", error });
            reject(error);
          });
        });
      }

      alphaSetupRunning = true;
      if (needsStandard) {
        emitAlphaProgress("downloading", [Math.round(1.2 * GB), Math.round(1.2 * GB)], null, "update");
      } else {
        emitAlphaProgress("reusing", null, null, "update");
      }
      return new Promise((resolve) => {
        laterAlpha(100, () => {
          finishStandard();
          emitAlphaProgress("reusing", null, null, "update");
        });
        laterAlpha(200, () => emitAlphaProgress("packing", null, [32_558, 32_558], "update"));
        laterAlpha(300, () => emitAlphaProgress("verifying", null, [32_558, 32_558], "update"));
        laterAlpha(400, () => {
          alphaSetupRunning = false;
          alphaNeedsUpdate = false;
          changed.forEach((h) => h());
          emit({
            status: "succeeded",
            product_id: "pd2r-alpha",
            kind: "update",
            report: { preserved: [], remaining: [], clean_install_backups: [] },
          });
          resolve({
            standard_updated: needsStandard,
            alpha_updated: true,
            release_id: `pd2r-alpha-${target.display_version}`,
            display_version: target.display_version,
          });
        });
      });
    },
    getAlphaChallenges() {
      record("getAlphaChallenges");
      if (sessionLost) endSession();
      if (league().state === "unavailable") return refuse("account_unavailable", "Alpha League isn't available in this launcher build.");
      if (account.state !== "signed_in") return refuse("not_signed_in", "Sign in first.");
      return Promise.resolve(challengeTrack(5));
    },
    finishSignIn: (ok) => signingIn?.finish(ok),
    setAccess: (next) => {
      access = next;
    },
    loseSession: () => {
      sessionLost = true;
    },

    onStateChanged: (h) => subscribe(changed, h),
    onProgress(h) {
      const un = subscribe(progressed, h);
      if (state.running && script.length) {
        script.slice(0, step + 1).forEach(h);
        if (!timer) run();
      }
      return un;
    },
    onOutcome: (h) => subscribe(outcomes, h),
    onTrayRequest: (h) => subscribe(trays, h),
    onWindowFocus: (h) => subscribe(windowFocus, h),
    picked: null,
  };
  return api;
}
