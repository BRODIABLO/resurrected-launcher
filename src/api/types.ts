// The one seam between the UI and native code: everything the UI calls is on `LauncherApi`.
// `src/api/live.ts` implements it over `src/ipc.ts`; `src/api/fixtures.ts` implements it for
// tests, screenshots and `?fixture=` in dev.
//
// Every native type has one definition, in `src/ipc.ts`; these are type-only re-exports, so
// nothing here loads `@tauri-apps/api`.
import type {
  AccountStatus,
  AlphaAccess,
  AlphaChallenges,
  AlphaLeagueStatus,
  AlphaUpdateResult,
  DiagnosticsPreview,
  Folder,
  GameLocation,
  Inspection,
  LauncherError,
  NewsState,
  OperationOutcome,
  OperationRequest,
  ProductState,
  ProgressEvent,
  Recovery,
  ReleaseNotes,
  RunningGame,
  TrayRequest,
} from "../ipc";

export type {
  AccountStatus,
  AlphaAccess,
  AlphaChallenges,
  AlphaKeptReason,
  AlphaLeagueStatus,
  AlphaStanding,
  AlphaPublicStandings,
  AlphaSync,
  AlphaUpdateResult,
  CatalogState,
  DiagnosticsPreview,
  ErrorCode,
  Folder,
  GameLocation,
  Inspection,
  InstalledRelease,
  LauncherError,
  LoaderGuidance,
  NewsItem,
  NewsState,
  OperationKind,
  OperationOutcome,
  OperationRequest,
  OutcomeReport,
  Phase,
  ProductState,
  ProgressEvent,
  Readiness,
  Recovery,
  ReleaseNotes,
  ReleaseSummary,
  RunningGame,
  TrayRequest,
} from "../ipc";

/** Stops a subscription. Compatible with Tauri's `UnlistenFn`. */
export type Unlisten = () => void;

export interface LauncherApi {
  // Product state and operations (#40, #60)
  getProductState(productId: string): Promise<ProductState>;
  inspectOperation(request: OperationRequest): Promise<Inspection>;
  startOperation(request: OperationRequest, inspection: Inspection): Promise<void>;
  cancelOperation(productId: string): Promise<void>;
  recoverProduct(productId: string): Promise<Recovery>;
  playProduct(productId: string): Promise<RunningGame>;
  refreshCatalog(): Promise<void>;

  // D2R location (#60, #74)
  /** Valid D2R locations, this product's first. Selecting or choosing moves only this product. */
  detectGameLocations(productId: string): Promise<GameLocation[]>;
  /** Selects entry `index` of the latest detectGameLocations() reply. */
  selectGameLocation(productId: string, index: number): Promise<GameLocation>;
  chooseGameLocation(productId: string): Promise<GameLocation | null>;
  openLoaderDownloadPage(productId: string): Promise<void>;

  // Patch Notes, folders, diagnostics, Start with Windows (#74)
  getReleaseNotes(productId: string): Promise<ReleaseNotes[]>;
  /** `true` when the call created the (plugins) folder. */
  openFolder(productId: string, folder: Folder): Promise<boolean>;
  previewDiagnostics(includeLog: boolean): Promise<DiagnosticsPreview>;
  saveDiagnostics(includeLog: boolean): Promise<boolean>;
  showDiagnosticsInFolder(): Promise<void>;
  /** Redacted, size-capped launcher log text (#186); empty when there is none. */
  copyLauncherLog(): Promise<string>;
  openLogsFolder(): Promise<void>;
  getStartWithWindows(): Promise<boolean>;
  setStartWithWindows(enabled: boolean): Promise<void>;

  // Window (#74)
  minimizeWindow(): Promise<void>;
  closeWindow(): Promise<void>;
  startWindowDrag(): Promise<void>;
  quitLauncher(): Promise<void>;

  // News (#80)
  getNews(productId: string): Promise<NewsState>;
  /** By index into the last getNews reply, never a URL. */
  openNewsLink(productId: string, index: number): Promise<void>;
  /** "About <product>". */
  openProductPage(productId: string): Promise<void>;
  /** The project Discord (issue 135), from "Follow for updates on Discord" on products without a page. */
  openCommunityPage(): Promise<void>;
  openSocialLink(link: "github" | "discord" | "kofi" | "account" | "wheel" | "wiki"): Promise<void>;

  // Project account (#327, #328)
  getAccountStatus(): Promise<AccountStatus>;
  signIn(): Promise<AccountStatus>;
  cancelSignIn(): Promise<boolean>;
  signOut(): Promise<AccountStatus>;
  getAlphaAccess(): Promise<AlphaAccess>;

  // Alpha League play (#329 contract; live answers "unavailable" until it is connected)
  getAlphaLeagueStatus(): Promise<AlphaLeagueStatus>;
  playAlpha(): Promise<RunningGame>;
  updateAlpha(): Promise<AlphaUpdateResult>;
  getAlphaChallenges(): Promise<AlphaChallenges>;

  // Events
  onStateChanged(handler: () => void): Promise<Unlisten>;
  onProgress(handler: (event: ProgressEvent) => void): Promise<Unlisten>;
  onOutcome(handler: (outcome: OperationOutcome) => void): Promise<Unlisten>;
  onTrayRequest(handler: (request: TrayRequest) => void): Promise<Unlisten>;
  /** The native window gained focus (also after a tray restore, which DOM focus may not report; #282). */
  onWindowFocus(handler: () => void): Promise<Unlisten>;
}

export function isLauncherError(e: unknown): e is LauncherError {
  return typeof e === "object" && e !== null && "code" in e && "message" in e;
}
