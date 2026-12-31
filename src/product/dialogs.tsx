import { useEffect, useRef, useState } from "react";
import { useApi } from "../api/context";
import type { GameLocation, Inspection, OutcomeReport } from "../api/types";
import { isLauncherError } from "../api/types";
import type { Product } from "../products";
import { Dialog } from "../ui/Dialog";
import { BusyButton, Spinner } from "../ui/pending";
import { useToast } from "../ui/Toast";
import { operationFailureText } from "./format";

const STORE: Record<GameLocation["store"], string> = { battle_net: "Battle.net", unknown: "Store not recognised" };

/** `d2r-choose`: a radio list from detectGameLocations, chosen by index. Choosing moves nothing. */
export function LocationDialog({ product, onClose }: { product: Product; onClose: (chosen: boolean) => void }) {
  const api = useApi();
  const [locations, setLocations] = useState<GameLocation[] | null>(null);
  const [picked, setPicked] = useState(0);
  const [error, setError] = useState<string | null>(null);
  // Issue 138: Use and Browse are busy separately; either blocks both.
  const [using, setUsing] = useState(false);
  const [browsing, setBrowsing] = useState(false);
  const busy = using || browsing;
  const firstRadio = useRef<HTMLInputElement>(null);
  const hasLocations = Boolean(locations?.length);

  // Detection answers after the dialog opened: move focus to the selected installation.
  useEffect(() => {
    if (hasLocations) firstRadio.current?.focus();
  }, [hasLocations]);

  useEffect(() => {
    let live = true;
    api.detectGameLocations(product.id).then(
      (l) => live && setLocations(l),
      () => live && setLocations([]),
    );
    return () => {
      live = false;
    };
  }, [api, product.id]);

  /** Why the location can't change now, or `other`. */
  const refusal = (e: unknown, other: string) => {
    const code = isLauncherError(e) ? e.code : null;
    if (code === "game_running") return "Quit the game to change this.";
    if (code === "operation_in_progress") return "Wait for the running operation to finish, then try again.";
    return other;
  };

  const use = async () => {
    setUsing(true);
    setError(null);
    try {
      await api.selectGameLocation(product.id, picked);
      onClose(true);
    } catch (e) {
      setError(refusal(e, "That installation can't be used any more. Pick another, or browse for one."));
      setUsing(false);
    }
  };

  const browse = async () => {
    if (busy) return;
    setBrowsing(true);
    setError(null);
    try {
      if (await api.chooseGameLocation(product.id)) return onClose(true);
    } catch (e) {
      setError(
        isLauncherError(e) && e.code === "d2r_not_found"
          ? "That folder doesn't contain D2R.exe. Choose the folder Diablo II: Resurrected is installed in."
          : refusal(e, "That folder can't be used."),
      );
    }
    setBrowsing(false);
  };

  const count = locations?.length ?? 0;
  return (
    <Dialog
      title={`Choose ${product.short}'s D2R installation`}
      onClose={() => onClose(false)}
      actions={
        <>
          {count === 0 ? (
            <button type="button" className="btn primary" disabled>
              Use this installation
            </button>
          ) : (
            <BusyButton className="primary" busy={using} blocked={busy} onClick={() => void use()}>
              Use this installation
            </BusyButton>
          )}
          <button type="button" className="btn ghost" onClick={() => onClose(false)}>
            Cancel
          </button>
        </>
      }
    >
      <p>
        {locations === null
          ? "Looking for installations…"
          : count === 0
            ? "No installations were found. Browse for the folder that contains D2R.exe."
            : `${count === 1 ? "One installation was" : `${count} installations were`} found. ${product.short} uses the one you pick, and you can change it later in Settings. Nothing is moved or copied.`}
      </p>
      {count > 0 && (
        <div className="choices" role="radiogroup" aria-label="D2R installations">
          {locations!.map((l, i) => (
            <label key={l.path}>
              <input
                type="radio"
                name="d2r-location"
                checked={picked === i}
                onChange={() => setPicked(i)}
                ref={i === 0 ? firstRadio : undefined}
              />
              <span>
                <b className="path">{l.path}</b>
                <em>
                  {STORE[l.store]} · build {l.build} ·{" "}
                  {l.installed_products.includes(product.id) ? `${product.short} is installed here` : `${product.short} isn't installed here`}
                </em>
              </span>
            </label>
          ))}
        </div>
      )}
      <button
        type="button"
        className="link browse"
        aria-busy={browsing || undefined}
        aria-disabled={busy || undefined}
        onClick={() => void browse()}
      >
        {browsing && <Spinner />}
        Browse for another folder…
      </button>
      {error && (
        <p className="inline-error" role="alert">
          {error}
        </p>
      )}
    </Dialog>
  );
}

/** A consent dialog's body while its inspection runs (issue 138: the dialog opens on the click). */
function Inspecting({ text }: { text: string }) {
  return (
    <p className="inspecting" role="status">
      <Spinner />
      {text}
    </p>
  );
}

export interface UninstallProps {
  product: Product;
  /** Null while the inspection runs: the dialog shows a loading state and Uninstall waits. */
  inspection: Inspection | null;
  /** Set once the uninstall succeeded: the dialog then reports what was kept. */
  report: OutcomeReport | null;
  /** Uninstall was chosen and hasn't answered yet. */
  busy?: boolean;
  onConfirm: (inspection: Inspection) => void;
  onClose: () => void;
}

/** Removes the product's files only. Kept: saves and settings. Not touched: D2R, D2RLoader, other products.
 *  Once it succeeded, a short result with Open folder actions and no file lists (issue 156). */
export function UninstallDialog({ product, inspection, report, busy, onConfirm, onClose }: UninstallProps) {
  const api = useApi();
  const toast = useToast();
  const open = (folder: "saves" | "settings" | "clean_install_backup") =>
    void api.openFolder(product.id, folder).catch((e: unknown) => toast.show({ tone: "error", text: operationFailureText(e, product.short) }));
  if (report) {
    return (
      <Dialog
        title={`${product.short} was uninstalled`}
        tone="info"
        onClose={onClose}
        actions={
          <>
            <button type="button" className="btn primary" onClick={onClose} data-autofocus="">
              Done
            </button>
            <button type="button" className="btn ghost" onClick={() => open("saves")}>
              Open saves folder
            </button>
            {report.remaining.length > 0 && (
              <button type="button" className="btn ghost" onClick={() => open("settings")}>
                Open {product.short} folder
              </button>
            )}
            {report.clean_install_backups.length > 0 && (
              <button type="button" className="btn ghost" onClick={() => open("clean_install_backup")}>
                Open backup folder
              </button>
            )}
          </>
        }
      >
        <p>Your saves and settings were kept.</p>
        {report.remaining.length > 0 && (
          <p>
            {report.remaining.length === 1 ? "1 file stayed" : `${report.remaining.length} files stayed`} in the{" "}
            {product.short} folder: your edited settings and files the launcher didn't install.
          </p>
        )}
      </Dialog>
    );
  }
  const kept = inspection?.preserved ?? [];
  const waiting = inspection === null || busy;
  return (
    <Dialog
      title={`Uninstall ${product.name}?`}
      tone="risk"
      onClose={onClose}
      actions={
        <>
          <BusyButton className="primary" busy={busy} blocked={waiting} onClick={() => inspection && onConfirm(inspection)}>
            Uninstall
          </BusyButton>
          <button type="button" className="btn ghost" onClick={onClose} data-autofocus="">
            Cancel
          </button>
        </>
      }
    >
      <p>{`This removes ${product.short}'s game files only.`}</p>
      {inspection && inspection.files_to_backup > 0 && (
        <p>
          {inspection.files_to_backup === 1 ? "1 changed file moves" : `${inspection.files_to_backup} changed files move`} to a
          backup folder next to the {product.short} folder.
        </p>
      )}
      {!inspection && <Inspecting text={`Checking ${product.short}'s files…`} />}
      <ul className="kept">
        <li>
          <b>Kept:</b> your saves and settings.{" "}
          <button type="button" className="link" onClick={() => open("saves")}>
            Open saves
          </button>
          {kept.length > 0 && (
            <ul className="paths">
              {kept.map((p) => (
                <li key={p}>
                  <code>{p}</code>
                </li>
              ))}
            </ul>
          )}
        </li>
        <li>
          <b>Not touched:</b> Diablo II: Resurrected, D2RLoader and other products.
        </li>
      </ul>
    </Dialog>
  );
}

export interface CleanInstallProps {
  product: Product;
  /** Null while the inspection runs: the dialog shows a loading state and Clean install waits. */
  inspection: Inspection | null;
  onConfirm: (inspection: Inspection) => void;
  /** Names a release as the action row does ("alpha 0.4.2"). */
  label: (releaseId: string, version: string) => string;
  onClose: () => void;
  /** Opened from the ⋯ menu of an installed product, whose files may already match the release. */
  installed?: boolean;
  /** Opened from Update or Install because edited files or settings stop the release going over them. */
  changed?: boolean;
}

/** issue 126: the product folder holds files the offered release doesn't (an older version, or edited
 *  managed files), so Install would be refused. Clean install, with this consent, moves the folder
 *  aside as a labelled backup, installs the release and carries edited settings forward. Settings
 *  the release can't run with are named (issue 134, #6 item 4); they are reset, not carried. */
export function CleanInstallDialog({ product, inspection, label, onConfirm, onClose, installed, changed }: CleanInstallProps) {
  const actions = (
    <>
      <BusyButton className="primary" blocked={!inspection} onClick={() => inspection && onConfirm(inspection)}>
        Clean install
      </BusyButton>
      <button type="button" className="btn ghost" onClick={onClose} data-autofocus="">
        Not now
      </button>
    </>
  );
  const title = `Replace the ${product.short} files in your game folder?`;
  if (!inspection) {
    return (
      <Dialog title={title} tone="risk" onClose={onClose} actions={actions}>
        <Inspecting text={`Checking the ${product.short} files in your game folder…`} />
      </Dialog>
    );
  }
  const version = label(inspection.release.release_id, inspection.release.display_version);
  const kept = inspection.preserved;
  const resets = inspection.settings_reset.flatMap((c) => (c.type === "setting" ? [c] : []));
  const resetFiles = new Set(resets.map((c) => c.file));
  const backupOnly = inspection.backup_only.filter((p) => !resetFiles.has(p)).length;
  return (
    <Dialog
      title={title}
      tone="risk"
      onClose={onClose}
      actions={actions}
    >
      {changed && installed && (
        <p>
          {version} can't be installed over the files or settings in your {product.short} folder that were changed.
        </p>
      )}
      {installed ? (
        <p>
          Clean install moves your {product.short} folder aside and installs {version} fresh.
        </p>
      ) : (
        <p>
          {product.short} is already in your game folder, but it doesn't match {version}: it's an older version, or some of
          its files were changed. It can't be updated in place.
        </p>
      )}
      <ul className="kept">
        <li>
          <b>Backup:</b> clean install moves the whole {product.short} folder aside, next to it in <code>mods</code>, and
          never deletes it. Then it installs {version}.
        </li>
        <li>
          <b>Carried forward:</b>{" "}
          {kept.length > 0
            ? "settings that match no published default, usually your edits."
            : "nothing; no edited settings were found."}
          {kept.length > 0 && (
            <ul className="paths">
              {kept.map((p) => (
                <li key={p}>
                  <code>{p}</code>
                </li>
              ))}
            </ul>
          )}
        </li>
        {resets.length > 0 && (
          <li>
            <b>Reset to {version}'s default:</b> {version} can't run with{" "}
            {resets.length === 1 ? "this setting" : "these settings"}. Your file stays in the backup.
            <ul className="paths">
              {resets.map((c) => (
                <li key={`${c.file}:${c.key}`}>
                  <code>{c.file}</code>: <code>{c.key}</code> must be <code>{c.required}</code>, yours is{" "}
                  {c.found === null ? "not set" : <code>{c.found}</code>}
                </li>
              ))}
            </ul>
          </li>
        )}
        {backupOnly > 0 && (
          <li>
            <b>Only in the backup:</b> {backupOnly} other {backupOnly === 1 ? "file stays" : "files stay"} only in the
            backup.
          </li>
        )}
        <li>
          <b>Not touched:</b> your saves, Diablo II: Resurrected, D2RLoader and other products.
        </li>
      </ul>
    </Dialog>
  );
}
