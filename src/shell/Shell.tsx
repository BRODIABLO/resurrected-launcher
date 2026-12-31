import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useApi } from "../api/context";
import { AccountProvider } from "../account/account";
import { subscribe } from "../api/subscribe";
import type { SceneOpen } from "../api/fixtures";
import { DEFAULT_PRODUCT_ID, PRODUCTS, productById } from "../products";
import { badgeOf, journeyOf, type Badge } from "../product/journey";
import { ProductPage, type TrayFocus, type Tab } from "../product/ProductPage";
import { operationFailureText } from "../product/format";
import { progressStats } from "../product/stats";
import { useProducts } from "../product/store";
import { RestartingScreen } from "../selfupdate/RestartingScreen";
import { useSelfUpdate } from "../selfupdate/SelfUpdate";
import { Settings, type SettingsTab } from "../settings";
import { useToast } from "../ui/Toast";
import { AccountControl } from "./AccountControl";
import { QuitDialog } from "./QuitDialog";
import { Sidebar } from "./Sidebar";
import { TitleBar } from "./TitleBar";

/** localStorage: the product the window last showed. */
export const LAST_PRODUCT_KEY = "launcher.lastProduct";

function initialProduct(preferred?: string): string {
  if (preferred && productById(preferred)) return preferred;
  const last = localStorage.getItem(LAST_PRODUCT_KEY);
  return last && productById(last) ? last : DEFAULT_PRODUCT_ID;
}

export interface ShellProps {
  /** Opens on this product instead of the last one (fixture scenes). */
  product?: string;
  open?: SceneOpen;
  /** Dev fixtures: open the first product page on this tab. */
  tab?: Tab;
}

/** The window: seamless title bar, header row below window controls, sidebar, the product page, and Settings over them. */
/** The one Project account (#328) is shared by the header menu and every product page. */
export function Shell(props: ShellProps) {
  return (
    <AccountProvider>
      <Window {...props} />
    </AccountProvider>
  );
}

function Window({ product, open, tab }: ShellProps) {
  const api = useApi();
  const { products, refresh, dismissBackups } = useProducts(api);
  const [currentId, setCurrentId] = useState(() => initialProduct(product));
  /** The section Settings shows, or null while it is closed. */
  const [settings, setSettings] = useState<SettingsTab | null>(null);
  /** The Quit dialog: for the product a tray Quit asked about, or (null) the busy one. */
  const [quit, setQuit] = useState<{ productId: string | null } | null>(open === "quit" ? { productId: null } : null);
  // A scene's dialog or menu opens once, on the product the window opened on.
  const [sceneOpen, setSceneOpen] = useState(open);
  const [trayFocus, setTrayFocus] = useState<TrayFocus | null>(null);
  const traySeq = useRef(0);
  const toast = useToast();

  const select = useCallback((id: string) => {
    localStorage.setItem(LAST_PRODUCT_KEY, id);
    setSceneOpen(undefined);
    setTrayFocus(null);
    setSettings(null);
    setCurrentId(id);
  }, []);

  // Tray requests: Rust has already shown the window (except for Quit while busy, which asks here).
  useEffect(() => {
    return subscribe(
      api.onTrayRequest((r) => {
        if (!productById(r.product_id)) return;
        if (r.action === "quit_while_busy") {
          setQuit({ productId: r.product_id });
          return;
        }
        select(r.product_id);
        traySeq.current += 1;
        setTrayFocus({ product_id: r.product_id, action: r.action, seq: traySeq.current });
        if (r.error) toast.show({ tone: "error", text: operationFailureText(r.error, productById(r.product_id)!.short) });
        void refresh();
      }),
    ).stop;
  }, [api, select, toast, refresh]);

  const badges = useMemo(() => {
    const out: Record<string, Badge | null> = {};
    for (const p of PRODUCTS) {
      const d = products[p.id];
      if (!d?.state) {
        out[p.id] = null;
        continue;
      }
      // A game in a shared D2R folder is only the badge of the product being played.
      const other = d.state.running_product ? d.state.running_product !== p.id : !d.state.installed;
      const j = journeyOf(d.state, d.samples.at(-1)?.event ?? null);
      out[p.id] = other && j === "running" ? null : badgeOf(j, progressStats(d.samples).percent);
    }
    return out;
  }, [products]);

  // Opening Settings clears the launcher-update dot (and keeps it clear while Settings is open).
  const selfUpdate = useSelfUpdate();
  const clearDot = selfUpdate?.clearDot;
  const dot = selfUpdate?.dot;
  useEffect(() => {
    if (settings !== null && dot) clearDot?.();
  }, [settings, dot, clearDot]);
  // The Updating the launcher screen covers everything; Settings returns if the update fails.
  const installing = selfUpdate?.status?.phase === "restarting" || selfUpdate?.status?.phase === "quitting";

  const closeQuit = useCallback(() => setQuit(null), []);

  const current = productById(currentId)!;
  // The product tray Quit asked about while it is busy, then any other busy one: each needs its own answer.
  const running = PRODUCTS.filter((p) => products[p.id]?.state?.running);
  const asked = quit?.productId ? productById(quit.productId) : undefined;
  const busy = running.find((p) => p.id === asked?.id) ?? running[0] ?? asked;
  return (
    <div className="window">
      <TitleBar />
      <div className="launcher-header">
        <AccountControl settingsOpen={settings !== null} onOpenSettings={() => setSettings(current.id)} />
      </div>
      <Sidebar current={current.id} badges={badges} onSelect={select} />
      <main className="main" aria-label={current.name}>
        {/* Switching product swaps at once; only the hero art crossfades (Hero.tsx). */}
        <div key={current.id} className="view">
          <ProductPage
            product={current}
            data={products[current.id]}
            refresh={refresh}
            open={sceneOpen}
            tab={sceneOpen === open ? tab : undefined}
            trayFocus={trayFocus?.product_id === current.id ? trayFocus : undefined}
            onOpenSettings={(tab) => setSettings(tab ?? current.id)}
            onDismissBackups={dismissBackups}
          />
        </div>
        <RestartingScreen />
        {quit && busy && (
          <QuitDialog
            key={`quit-${busy.id}`}
            product={busy}
            othersBusy={running.some((p) => p.id !== busy.id)}
            hasInstalled={Boolean(products[busy.id]?.state?.installed)}
            onClose={closeQuit}
          />
        )}
      </main>
      {settings !== null && !installing && (
        <Settings tab={settings} onTab={setSettings} products={products} refresh={refresh} onClose={() => setSettings(null)} />
      )}
    </div>
  );
}
