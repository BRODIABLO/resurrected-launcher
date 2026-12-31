import { useEffect, useId, useState } from "react";
import { useApi } from "../api/context";
import type { Folder, ProductState } from "../api/types";
import { isLauncherError } from "../api/types";
import { LocationDialog } from "../product/dialogs";
import type { Product } from "../products";
import { Notice } from "../ui/Notice";
import { BusyButton, usePending } from "../ui/pending";
import { Switch } from "../ui/Switch";
import { useSelfUpdate } from "../selfupdate/SelfUpdate";
import { SelfUpdateRows } from "../selfupdate/SettingsRows";
import { useToast } from "../ui/Toast";
import {
  folderFailureText,
  folderName,
  GAME_RUNNING_REASON,
  OPERATION_NAME,
  STATE_FAILED_REASON,
  recheckText,
  STORE_NAME,
} from "./copy";
import { DiagnosticsDialog } from "./DiagnosticsDialog";
import { Row, Section } from "./Row";

// ---- One product ----

export interface ProductPanelProps {
  product: Product;
  state: ProductState | null;
  stateFailed?: boolean;
  /** Short names of the other installed products that use this product's D2R folder. */
  sharedWith: string[];
  /** Rereads Settings' product state, so the location row shows the new choice (issue 123). */
  refresh: () => Promise<void>;
}

/** Everything Settings holds for one product: nothing here changes another product. */
export function ProductPanel(props: ProductPanelProps) {
  return (
    <>
      <GameSection {...props} />
      <FoldersSection {...props} />
    </>
  );
}

function GameSection({ product, state, stateFailed = false, sharedWith, refresh }: ProductPanelProps) {
  const api = useApi();
  const [choosing, setChoosing] = useState(false);
  const [recheck, setRecheck] = useState<ProductState | null>(null);
  const location = state?.location ?? null;
  const running = state?.readiness.status === "running";
  const operating = state?.running ?? null;
  // The location can't be changed until product state has loaded; say so if loading failed.
  const reason = running
    ? GAME_RUNNING_REASON
    : operating
      ? `Wait for the ${OPERATION_NAME[operating]} to finish`
      : state === null && stateFailed
        ? STATE_FAILED_REASON
        : null;
  const why = useId();

  const closed = async (chosen: boolean) => {
    setChoosing(false);
    if (!chosen) return;
    // The row reads Settings' copy of product state: reread it, don't only show the recheck.
    void refresh();
    try {
      setRecheck(await api.getProductState(product.id));
    } catch {
      setRecheck(null);
    }
  };

  return (
    <Section title="Game installation">
      <Row
        label="Diablo II: Resurrected location"
        hint={
          state === null ? (
            stateFailed ? "The D2R location couldn't be read." : "Checking…"
          ) : location ? (
            <>
              <code className="path">{location.path}</code>
              <br />
              {STORE_NAME[location.store]} · build {location.build}
              {sharedWith.length > 0 && (
                <>
                  <br />
                  {joinNames(sharedWith)} {sharedWith.length > 1 ? "use" : "uses"} this folder too. Changing it here moves {product.short} only.
                </>
              )}
            </>
          ) : (
            "D2R wasn't found on this PC. Choose the folder that contains D2R.exe."
          )
        }
      >
        <button
          type="button"
          className="btn ghost small"
          disabled={running || operating !== null || state === null}
          aria-describedby={reason ? why : undefined}
          onClick={() => setChoosing(true)}
        >
          {location ? "Change…" : "Choose…"}
        </button>
        {reason && (
          <span id={why} className="why">
            {reason}
          </span>
        )}
      </Row>
      {recheck && (
        <Notice>
          <b>Rechecked {recheck.location ? <code className="path">{recheck.location.path}</code> : "D2R"}.</b>{" "}
          {recheckText(recheck, product)} Nothing was moved, copied or deleted.
        </Notice>
      )}
      {choosing && <LocationDialog product={product} onClose={(chosen) => void closed(chosen)} />}
    </Section>
  );
}

// ---- Folders and plugins ----

function FoldersSection({ product, state }: ProductPanelProps) {
  const api = useApi();
  const toast = useToast();
  // Issue 138: an open button is busy until File Explorer opens or the error arrives.
  const pending = usePending();

  const open = async (folder: Folder) => {
    const name = folderName(folder, product);
    try {
      const created = await api.openFolder(product.id, folder);
      toast.show({
        tone: "info",
        text: created
          ? `Opened the ${name} in File Explorer. It didn't exist yet, so the launcher created it empty.`
          : `Opened the ${name} in File Explorer.`,
      });
    } catch (e) {
      toast.show({ tone: "error", text: folderFailureText(isLauncherError(e) ? e : null, name, product) });
    }
  };

  const openButton = (folder: Folder, label: string) => (
    <BusyButton
      className="ghost small"
      busy={pending.key === folder}
      blocked={pending.key !== null}
      onClick={() => void pending.run(folder, () => open(folder))}
    >
      {label}
    </BusyButton>
  );

  if (!state) return null;
  return (
    <>
      <Section title={`${product.short} folders`}>
        {state.installed && (
          <>
            <Row label={`${product.short} saves`} hint="Your characters. Back them up before an update.">
              {openButton("saves", "Open folder")}
            </Row>
            <Row label={`${product.short} settings and filters`} hint="Your loot filters and the mod's settings.">
              {openButton("settings", "Open folder")}
            </Row>
            <Row
              label={`${product.short} plugins`}
              hint={`Loads only with ${product.short}. Keep the plugins it came with.`}
            >
              {openButton("product_plugins", "Open plugins folder")}
            </Row>
          </>
        )}
        <Row label="Global plugins" hint="Loads for every product in this D2R folder.">
          {state.location ? (
            openButton("global_plugins", "Open global plugins")
          ) : (
            <span className="why">Choose the D2R location first</span>
          )}
        </Row>
      </Section>
      <p className="fine">
        {!state.installed && `${product.short} isn't installed, so it has no folders of its own yet. `}
        Plugins are allowed offline and in direct TCP/IP co-op only.
      </p>
    </>
  );
}

function joinNames(names: string[]): string {
  return names.length <= 1 ? names.join("") : `${names.slice(0, -1).join(", ")} and ${names.at(-1)}`;
}

// ---- Launcher ----

export function LauncherPanel() {
  const api = useApi();
  const toast = useToast();
  const [startup, setStartup] = useState<boolean | null>(null);
  const updates = useSelfUpdate() !== null;

  useEffect(() => {
    let live = true;
    api.getStartWithWindows().then(
      (on) => live && setStartup(on),
      () => live && setStartup(false),
    );
    return () => {
      live = false;
    };
  }, [api]);

  const change = async (on: boolean) => {
    setStartup(on);
    try {
      await api.setStartWithWindows(on);
    } catch {
      setStartup(!on);
      toast.show({ tone: "error", text: "Couldn't change Start with Windows. Try again." });
    }
  };

  return (
    <>
      <Section title="Startup">
        <Row
          label="Start with Windows"
          hint="Opens in the tray when you sign in to Windows, with no window. Closing the window always keeps the launcher in the tray; use Quit in the tray menu to exit."
        >
          <Switch label="Start with Windows" checked={startup ?? false} onChange={(on) => void change(on)} />
        </Row>
      </Section>
      {updates && (
        <Section title="Updates">
          <SelfUpdateRows />
        </Section>
      )}
    </>
  );
}

// ---- Troubleshooting ----

export function TroubleshootingPanel() {
  const api = useApi();
  const toast = useToast();
  const [reviewing, setReviewing] = useState(false);
  const pending = usePending();

  const copyLog = async () => {
    try {
      const text = await api.copyLauncherLog();
      if (!text) {
        toast.show({ tone: "info", text: "The launcher log is empty, so there was nothing to copy." });
        return;
      }
      await navigator.clipboard.writeText(text);
      toast.show({
        tone: "info",
        text: "Copied the end of the launcher log. Your Windows user name and any credentials were removed.",
      });
    } catch {
      toast.show({ tone: "error", text: "The launcher log couldn't be copied. Try Open logs folder instead." });
    }
  };

  const openLogs = async () => {
    try {
      await api.openLogsFolder();
    } catch {
      toast.show({ tone: "error", text: "The logs folder couldn't be opened." });
    }
  };

  return (
    <>
      <Section title="Reports and logs">
        <Row
          label="Diagnostics"
          hint="A report of launcher logs and your setup, for bug reports. Nothing is sent: you review it, then save it as a file to share yourself."
        >
          <button type="button" className="btn ghost small" onClick={() => setReviewing(true)}>
            Export diagnostics…
          </button>
        </Row>
        <Row
          label="Launcher log"
          hint="Copy log puts the end of the log on your clipboard, with your user name and credentials removed like in Export diagnostics."
        >
          <BusyButton
            className="ghost small"
            busy={pending.key === "copy"}
            blocked={pending.key !== null}
            onClick={() => void pending.run("copy", copyLog)}
          >
            Copy log
          </BusyButton>
          <BusyButton
            className="ghost small"
            busy={pending.key === "open"}
            blocked={pending.key !== null}
            onClick={() => void pending.run("open", openLogs)}
          >
            Open logs folder
          </BusyButton>
        </Row>
      </Section>
      <p className="fine">
        For game problems, Repair is in the product's ⋯ Manage menu next to Play.
      </p>
      {reviewing && <DiagnosticsDialog onClose={() => setReviewing(false)} />}
    </>
  );
}
