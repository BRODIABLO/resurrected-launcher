import { useCallback, useEffect, useMemo, useState } from "react";
import type { LauncherApi, LauncherError, ProductState } from "../api/types";
import { isLauncherError } from "../api/types";
import { subscribe } from "../api/subscribe";
import { PRODUCTS } from "../products";
import type { Sample } from "./stats";

export interface ProductData {
  state: ProductState | null;
  error: LauncherError | null;
  samples: Sample[];
  /** Clean-install backup locations from the last outcome report (display only), until dismissed. */
  backups: string[];
}

export type ProductMap = Record<string, ProductData>;

const empty: ProductData = { state: null, error: null, samples: [], backups: [] };

const asError = (e: unknown): LauncherError =>
  isLauncherError(e) ? e : { code: "internal", message: e instanceof Error ? e.message : String(e) };

const startups = new WeakMap<LauncherApi, Promise<void>>();

/**
 * Startup, once per API: recover every product before its state (and so Play) is shown, then
 * refresh the catalog in the background. A failed recovery still shows state: readiness says
 * `recovery_required` and Check again retries.
 */
export function startup(api: LauncherApi): Promise<void> {
  let done = startups.get(api);
  if (!done) {
    done = Promise.all(PRODUCTS.map((p) => api.recoverProduct(p.id).catch(() => undefined))).then(() => {
      // A failed refresh is reported in state: every product's `catalog` says `failed`.
      api.refreshCatalog().catch(() => undefined);
    });
    startups.set(api, done);
  }
  return done;
}

/** Between background checks: a window focus within this of the last check is ignored. */
export const CHECK_DEBOUNCE_MS = 30_000;
/** How often an open launcher re-reads the feed (#282). */
export const CHECK_INTERVAL_MS = 20 * 60_000;
/** Within one step of an operation, progress re-reads state at most this often. */
export const PROGRESS_REREAD_MS = 500;
/** How long Play waits for the feed before launching what is installed (#282). */
export const PLAY_CHECK_MS = 4_000;

/**
 * Background update check (#282): refreshes the catalog when the window gains focus (native, or DOM
 * as a fallback) or is shown again, and every `CHECK_INTERVAL_MS`. Best effort: errors are ignored,
 * a refresh already running is the backend's to skip, and checks closer than `CHECK_DEBOUNCE_MS`
 * are dropped. The state event that ends a refresh re-reads product state, so a newer release shows
 * Update. Returns its cleanup.
 */
export function watchCatalog(api: LauncherApi, now: () => number = Date.now): () => void {
  let last = now(); // startup just refreshed
  const check = () => {
    if (now() - last < CHECK_DEBOUNCE_MS) return;
    last = now();
    api.refreshCatalog().catch(() => undefined);
  };
  const onVisible = () => document.visibilityState === "visible" && check();
  window.addEventListener("focus", check);
  document.addEventListener("visibilitychange", onVisible);
  const timer = setInterval(check, CHECK_INTERVAL_MS);
  const native = subscribe(api.onWindowFocus(check));
  native.ready.catch(() => undefined); // no native focus (e.g. denied): the DOM listeners above still run
  return () => {
    window.removeEventListener("focus", check);
    document.removeEventListener("visibilitychange", onVisible);
    clearInterval(timer);
    native.stop();
  };
}

const watchers = new WeakMap<LauncherApi, { users: number; stop: () => void }>();

/** One `watchCatalog` per API however many hooks mount; the last user to leave stops it. */
function shareWatch(api: LauncherApi): () => void {
  let w = watchers.get(api);
  if (!w) {
    w = { users: 0, stop: watchCatalog(api) };
    watchers.set(api, w);
  }
  w.users += 1;
  const mine = w;
  return () => {
    if (--mine.users === 0) {
      mine.stop();
      watchers.delete(api);
    }
  };
}

/**
 * Refreshes the catalog and resolves when the refresh ends or `timeoutMs` passes, whichever is first.
 * Never rejects: an unreachable feed just means the installed release is what there is (#282).
 * The end listener is armed after `refreshCatalog` answers (with one immediate read), so an
 * unrelated state event can't end the wait early.
 */
export function refreshCatalogWithin(api: LauncherApi, productId: string, timeoutMs: number): Promise<void> {
  return new Promise((resolve) => {
    let finished = false;
    let sub: ReturnType<typeof subscribe> | undefined;
    const timer = setTimeout(finish, timeoutMs);
    function finish() {
      if (finished) return;
      finished = true;
      clearTimeout(timer);
      sub?.stop();
      resolve();
    }
    // The catalog says `refreshing` until the backend's refresh ends.
    const ended = () =>
      api
        .getProductState(productId)
        .then((s) => s.catalog.status !== "refreshing" && finish())
        .catch(finish);
    api
      .refreshCatalog()
      .then(() => {
        if (finished) return;
        sub = subscribe(api.onStateChanged(() => void ended()));
        return sub.ready.then(ended);
      })
      .catch(finish);
  });
}

/**
 * Coalesces state reads: at most one in flight and one queued, so reads never overlap and an older
 * reply can't overwrite a newer one. Every read waits for startup recovery first.
 */
function coalesce(read: () => Promise<void>, gate: () => Promise<void>): () => Promise<void> {
  let inFlight: Promise<void> | null = null;
  let queued: Promise<void> | null = null;
  const run = (): Promise<void> => {
    const p = gate()
      .then(read)
      .finally(() => {
        if (inFlight === p) inFlight = null;
      });
    inFlight = p;
    return p;
  };
  return () => {
    if (queued) return queued;
    if (inFlight) {
      queued = inFlight.then(() => {
        queued = null;
        return run();
      });
      return queued;
    }
    return run();
  };
}

export interface Products {
  products: ProductMap;
  /** Re-reads every product's state, after startup recovery and coalesced with event re-reads. */
  refresh: () => Promise<void>;
  /** Clears the product's backup notice; with `only`, just when it still shows those backups. */
  dismissBackups: (productId: string, only?: string[]) => void;
}

/**
 * Product state and progress for every product. After startup recovery, re-reads
 * state on `product-state-changed`, `operation-progress` (at once for a new step, else within
 * `PROGRESS_REREAD_MS`) and `operation-outcome`, collects
 * progress events while an operation runs, and keeps clean-install backup locations until dismissed.
 */
export function useProducts(api: LauncherApi): Products {
  const [products, setProducts] = useState<ProductMap>(() =>
    Object.fromEntries(PRODUCTS.map((p) => [p.id, empty])),
  );

  const refresh = useMemo(() => {
    const readAll = async () => {
      await Promise.all(
        PRODUCTS.map(async (p) => {
          try {
            const state = await api.getProductState(p.id);
            setProducts((m) => ({
              ...m,
              [p.id]: { ...m[p.id], state, error: null, samples: state.running ? m[p.id].samples : [] },
            }));
          } catch (e) {
            setProducts((m) => ({ ...m, [p.id]: { ...m[p.id], error: asError(e) } }));
          }
        }),
      );
    };
    return coalesce(readAll, () => startup(api));
  }, [api]);

  const dismissBackups = useCallback(
    (id: string, only?: string[]) =>
      setProducts((m) =>
        m[id] && (only === undefined || m[id].backups === only) ? { ...m, [id]: { ...m[id], backups: [] } } : m,
      ),
    [],
  );

  useEffect(() => {
    const reread = () => void refresh();
    // Counts arrive up to ten times a second and carry their own figures; a state read lists every
    // process and checks files, so counts of one step share a re-read.
    const steps = new Map<string, string>();
    let later: ReturnType<typeof setTimeout> | undefined;
    const sub = subscribe(
      api.onStateChanged(reread),
      api.onProgress((event) => {
        if (!PRODUCTS.some((p) => p.id === event.product_id)) return;
        setProducts((m) => {
          const cur = m[event.product_id];
          if (!cur) return m;
          const kept = cur.samples.filter((s) => s.event.kind === event.kind).slice(-30);
          return { ...m, [event.product_id]: { ...cur, samples: [...kept, { at: Date.now(), event }] } };
        });
        const step = `${event.kind}/${event.phase}/${event.boundary}`;
        if (steps.get(event.product_id) !== step) {
          steps.set(event.product_id, step);
          reread();
        } else {
          later ??= setTimeout(() => {
            later = undefined;
            reread();
          }, PROGRESS_REREAD_MS);
        }
      }),
      api.onOutcome((o) => {
        if (!PRODUCTS.some((p) => p.id === o.product_id)) return;
        steps.delete(o.product_id);
        if (o.status === "succeeded" && o.report.clean_install_backups.length > 0) {
          const backups = o.report.clean_install_backups;
          setProducts((m) => (m[o.product_id] ? { ...m, [o.product_id]: { ...m[o.product_id], backups } } : m));
        }
        reread();
      }),
    );
    reread();
    const unwatch = shareWatch(api);
    return () => {
      clearTimeout(later);
      sub.stop();
      unwatch();
    };
  }, [api, refresh]);

  return { products, refresh, dismissBackups };
}

export { asError };
