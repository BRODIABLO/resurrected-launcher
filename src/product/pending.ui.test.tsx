// @vitest-environment jsdom
// Issue 138: action buttons are busy from the click until the result or dialog arrives, never
// submit twice, and consent dialogs open at once with a loading state while inspection runs.
import { act, cleanup, render, renderHook, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { readFileSync } from "node:fs";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ApiContext } from "../api/context";
import { createFixtureApi, sceneByKey, type FixtureApi } from "../api/fixtures";
import type { Inspection } from "../api/types";
import { Shell } from "../shell/Shell";
import { BUSY_SAFETY_MS, usePending } from "../ui/pending";
import { ToastProvider } from "../ui/Toast";
import { SelfUpdateProvider } from "../selfupdate/SelfUpdate";
import { createSelfUpdateFixture } from "../selfupdate/api";

let api: FixtureApi | null = null;

function mount(key: string) {
  api = createFixtureApi(key, { tick: 60_000 });
  const scene = sceneByKey(key)!;
  const user = userEvent.setup();
  render(
    <ApiContext.Provider value={api}>
      <ToastProvider>
        <Shell product={scene.product} open={scene.open} />
      </ToastProvider>
    </ApiContext.Provider>,
  );
  return { api, user };
}

function deferred<T>() {
  let resolve!: (v: T) => void;
  const promise = new Promise<T>((r) => (resolve = r));
  return { promise, resolve };
}

/** Replaces one API method with a held answer, counting calls; `release` lets the real one answer. */
type Held = "inspectOperation" | "startOperation" | "playProduct" | "cancelOperation" | "openFolder" | "selectGameLocation" | "chooseGameLocation";
function hold<K extends Held>(a: FixtureApi, name: K) {
  const real = a[name].bind(a) as (...args: unknown[]) => Promise<unknown>;
  const gate = deferred<void>();
  const calls: unknown[][] = [];
  (a as unknown as Record<string, unknown>)[name] = (...args: unknown[]) => {
    calls.push(args);
    return gate.promise.then(() => real(...args));
  };
  return { calls, release: () => gate.resolve() };
}

const busy = (b: HTMLElement) => b.getAttribute("aria-busy") === "true";
const blocked = (b: HTMLElement) => b.getAttribute("aria-disabled") === "true";
const loaded = () => screen.findByRole("tablist");

beforeEach(() => localStorage.clear());
afterEach(() => {
  cleanup();
  api?.dispose();
  api = null;
});

function renderShell(a: FixtureApi, key: string) {
  const scene = sceneByKey(key)!;
  return render(
    <ApiContext.Provider value={a}>
      <ToastProvider>
        <Shell product={scene.product} open={scene.open} />
      </ToastProvider>
    </ApiContext.Provider>,
  );
}

// Issues 298 and 300: the update's size comes from an inspection of the installed-file record.
describe("update download size", () => {
  it("is read from the record only, and with no record shows no figure and Update still works", async () => {
    api = createFixtureApi("update", { tick: 60_000 });
    const real = api.inspectOperation.bind(api);
    let recordOnly = 0;
    api.inspectOperation = (request) => {
      if (!request.record_only) return real(request);
      recordOnly++;
      return Promise.reject({ code: "invalid_request", message: "no record" });
    };
    const user = userEvent.setup();
    renderShell(api, "update");
    await waitFor(() => expect(recordOnly).toBe(1));
    expect(await screen.findByText(/^alpha [\d.]+ available$/)).toBeTruthy();
    // No full inspection (a whole-install hash) stands in for the missing record.
    expect(api.calls.filter((c) => c.name === "inspectOperation")).toEqual([]);
    await user.click(await screen.findByRole("button", { name: "Update" }));
    await screen.findByRole("progressbar");
    expect(api.calls.some((c) => c.name === "startOperation")).toBe(true);
  });

  it("asks for a record-only inspection", async () => {
    api = createFixtureApi("update", { tick: 60_000 });
    renderShell(api, "update");
    await screen.findByText(/to download/);
    const asked = api.calls.find((c) => c.name === "inspectOperation");
    expect(asked?.args[0]).toMatchObject({ kind: "update", record_only: true });
  });

  it("is read once per release pair, not again when the page opens again", async () => {
    api = createFixtureApi("update", { tick: 60_000 });
    const inspections = () => api!.calls.filter((c) => c.name === "inspectOperation").length;
    renderShell(api, "update");
    await screen.findByText(/to download/);
    expect(inspections()).toBe(1);
    cleanup();
    renderShell(api, "update");
    await screen.findByText(/to download/);
    expect(inspections()).toBe(1);
  });

  it("never delays the Update click: a click while it is read starts the update", async () => {
    api = createFixtureApi("update", { tick: 60_000 });
    const real = api.inspectOperation.bind(api);
    const gate = deferred<void>();
    let first = true;
    api.inspectOperation = (...args) => {
      if (!first) return real(...args);
      first = false;
      return gate.promise.then(() => real(...args));
    };
    const user = userEvent.setup();
    renderShell(api, "update");
    await user.click(await screen.findByRole("button", { name: "Update" }));
    await screen.findByRole("progressbar");
    expect(api.calls.some((c) => c.name === "startOperation")).toBe(true);
    gate.resolve();
  });
});

describe("pending action buttons (issue 138)", () => {
  it("Install is busy until the start answers, and a second click doesn't start twice", async () => {
    const { api, user } = mount("install");
    await screen.findByText(/free space needed/);
    const start = hold(api, "startOperation");
    const install = screen.getByRole("button", { name: "Install" });
    await user.click(install);
    await waitFor(() => expect(start.calls).toHaveLength(1));
    expect(busy(install)).toBe(true);
    expect(blocked(install)).toBe(true);
    expect(install.querySelector(".spinner")).not.toBeNull();
    // Focus stays on the button: it is aria-disabled, not disabled.
    expect(document.activeElement).toBe(install);
    await user.click(install);
    expect(start.calls).toHaveLength(1);
    start.release();
    await screen.findByRole("progressbar");
  });

  it("Play is busy until the game starts, and the other buttons in the row wait too", async () => {
    const { api, user } = mount("update");
    await screen.findByText(/to download/);
    const inspected = api.calls.filter((c) => c.name === "inspectOperation").length;
    const play = hold(api, "playProduct");
    const update = screen.getByRole("button", { name: "Update" });
    const playOld = screen.getByRole("button", { name: /^Play / });
    await user.click(playOld);
    expect(busy(playOld)).toBe(true);
    expect(blocked(update)).toBe(true);
    expect(busy(update)).toBe(false);
    await user.click(update);
    await user.click(playOld);
    expect(play.calls).toHaveLength(1);
    expect(api.calls.filter((c) => c.name === "inspectOperation")).toHaveLength(inspected);
    play.release();
    expect(await screen.findByRole("button", { name: "Playing" })).toBeTruthy();
  });

  it("Cancel is busy until the cancel request answers, and sends one request", async () => {
    const { api, user } = mount("downloading");
    const cancel = await screen.findByRole("button", { name: "Cancel" });
    const held = hold(api, "cancelOperation");
    await user.click(cancel);
    await user.click(cancel);
    expect(held.calls).toHaveLength(1);
    expect(busy(cancel)).toBe(true);
    held.release();
    await waitFor(() => expect(busy(screen.getByRole("button", { name: "Cancel" }))).toBe(false));
  });

  it("Update waits busy for its inspection before a save-breaking dialog can open", async () => {
    const { api, user } = mount("update");
    await screen.findByText(/to download/);
    const inspect = hold(api, "inspectOperation");
    const update = screen.getByRole("button", { name: "Update" });
    await user.click(update);
    await user.click(update);
    expect(inspect.calls).toHaveLength(1);
    expect(busy(update)).toBe(true);
    inspect.release();
    await screen.findByRole("progressbar");
  });
});

describe("journey dead ends (#267)", () => {
  it("a loader the update allows offers Update and the Manage menu, not Get D2RLoader", async () => {
    mount("loader-update");
    await loaded();
    expect(screen.getByRole("button", { name: "Update" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Manage PD2R" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Get D2RLoader" })).toBeNull();
  });

  it("a startup failure with an update available offers Update, the notice and Manage", async () => {
    mount("startup-failed-update");
    await loaded();
    expect(screen.getByRole("button", { name: "Update" })).toBeTruthy();
    expect(screen.getByText(/The game closed while starting/)).toBeTruthy();
    expect(screen.getByRole("button", { name: "Manage PD2R" })).toBeTruthy();
  });

  it("a loader that no release fixes still has the Manage menu", async () => {
    mount("loader-modified");
    await loaded();
    expect(screen.getByRole("button", { name: "Manage PD2R" })).toBeTruthy();
  });

  it("a deleted mod folder offers Repair but no Play", async () => {
    mount("mod-missing");
    await loaded();
    expect(screen.getByRole("button", { name: "Repair" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: /^Play/ })).toBeNull();
  });

  it("a startup failure keeps Manage", async () => {
    mount("startup-failed");
    await loaded();
    expect(screen.getByRole("button", { name: "Manage PD2R" })).toBeTruthy();
  });

  it("recovery required: no Repair advice, Repair and Uninstall are disabled, and Check again says why it failed", async () => {
    const { api, user } = mount("recovery-required");
    await loaded();
    await user.click(screen.getByRole("button", { name: "How to fix" }));
    expect(screen.queryByText(/use Repair/)).toBeNull();
    expect(screen.getByRole("button", { name: "Export diagnostics" })).toBeTruthy();
    await user.click(screen.getByRole("button", { name: "Manage PD2R" }));
    expect(blocked(screen.getByRole("menuitem", { name: /^Repair/ }))).toBe(true);
    expect(blocked(screen.getByRole("menuitem", { name: /^Uninstall/ }))).toBe(true);
    await user.keyboard("{Escape}");
    api.recoverProduct = () => Promise.reject({ code: "access_denied", message: "denied" });
    await user.click(screen.getByRole("button", { name: "Check again" }));
    expect(await screen.findByText(/Close any File Explorer windows/)).toBeTruthy();
  });
});

describe("consent dialogs open on the click (issue 138)", () => {
  it("Clean install… opens its dialog at once, loading until the inspection answers", async () => {
    const { api, user } = mount("clean-install");
    // The scene opens the dialog itself; close it to take the button's path.
    await user.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Not now" }));
    const inspect = hold(api, "inspectOperation");
    await user.click(screen.getByRole("button", { name: "Clean install…" }));
    const dialog = screen.getByRole("dialog", { name: /Replace the PD2R files/ });
    expect(within(dialog).getByRole("status").textContent).toMatch(/Checking the PD2R files/);
    const confirm = within(dialog).getByRole("button", { name: "Clean install" });
    expect(blocked(confirm)).toBe(true);
    await user.click(confirm);
    expect(api.calls.filter((c) => c.name === "startOperation")).toHaveLength(0);
    inspect.release();
    expect(await within(dialog).findByText(/doesn't match alpha 0\.4\.2/)).toBeTruthy();
    expect(blocked(confirm)).toBe(false);
    await user.click(confirm);
    await waitFor(() => expect(api.calls.some((c) => c.name === "startOperation")).toBe(true));
    const start = api.calls.find((c) => c.name === "startOperation")!;
    expect(start.args[0]).toMatchObject({ kind: "clean_install", consent_clean_install: true });
    expect((start.args[1] as Inspection).token).toBe("clean_install-token");
  });

  it("an installed product's Manage menu offers Clean install…, which starts a consented clean install", async () => {
    const { api, user } = mount("ready");
    await loaded();
    await user.click(screen.getByRole("button", { name: "Manage PD2R" }));
    await user.click(screen.getByRole("menuitem", { name: "Clean install…" }));
    const dialog = await screen.findByRole("dialog", { name: /Replace the PD2R files/ });
    const confirm = within(dialog).getByRole("button", { name: "Clean install" });
    await waitFor(() => expect(blocked(confirm)).toBe(false));
    expect(within(dialog).getByText(/moves your PD2R folder aside and installs/)).toBeTruthy();
    expect(within(dialog).queryByText(/doesn't match/)).toBeNull();
    await user.click(confirm);
    await waitFor(() => expect(api.calls.some((c) => c.name === "startOperation")).toBe(true));
    const start = api.calls.find((c) => c.name === "startOperation")!;
    expect(start.args[0]).toMatchObject({ kind: "clean_install", consent_clean_install: true });
  });

  it("Not now while the inspection runs keeps the dialog closed when it answers", async () => {
    const { api, user } = mount("clean-install");
    await user.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Not now" }));
    const inspect = hold(api, "inspectOperation");
    await user.click(screen.getByRole("button", { name: "Clean install…" }));
    await user.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Not now" }));
    // The page's actions are free at once, before the inspection answers.
    const again = screen.getByRole("button", { name: "Clean install…" });
    expect(busy(again)).toBe(false);
    expect(blocked(again)).toBe(false);
    inspect.release();
    await waitFor(() => expect(inspect.calls).toHaveLength(1));
    await new Promise((r) => setTimeout(r, 0));
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("Uninstall… opens its dialog at once, and Uninstall is busy until it answers", async () => {
    const { api, user } = mount("ready");
    await loaded();
    const inspect = hold(api, "inspectOperation");
    await user.click(screen.getByRole("button", { name: "Manage PD2R" }));
    await user.click(screen.getByRole("menuitem", { name: "Uninstall…" }));
    const dialog = screen.getByRole("dialog", { name: /Uninstall Project Diablo 2/ });
    expect(within(dialog).getByRole("status").textContent).toMatch(/Checking PD2R's files/);
    const confirm = within(dialog).getByRole("button", { name: "Uninstall" });
    expect(blocked(confirm)).toBe(true);
    // Waiting for the inspection isn't the confirm's own action: no spinner before it is chosen.
    expect(busy(confirm)).toBe(false);
    expect(confirm.querySelector(".spinner")).toBeNull();
    inspect.release();
    await within(dialog).findByText("lootfilter/default.filter");
    const start = hold(api, "startOperation");
    await user.click(confirm);
    await user.click(confirm);
    expect(start.calls).toHaveLength(1);
    expect(busy(confirm)).toBe(true);
    start.release();
    expect(await screen.findByRole("dialog", { name: "PD2R was uninstalled" })).toBeTruthy();
  });
});

describe("Settings folder buttons (issue 138)", () => {
  it("an open-folder button is busy until File Explorer answers, and opens once", async () => {
    const { api, user } = mount("ready");
    await loaded();
    await user.click(screen.getByRole("button", { name: "Settings" }));
    await user.click(screen.getByRole("tab", { name: "Folders and plugins" }));
    const open = hold(api, "openFolder");
    const region = within(screen.getByRole("tabpanel")).getByRole("region", { name: "PD2R" });
    const [saves, other] = within(region).getAllByRole("button");
    await user.click(saves);
    await user.click(saves);
    await user.click(other);
    expect(open.calls).toEqual([["pd2r", "saves"]]);
    expect(busy(saves)).toBe(true);
    expect(blocked(other)).toBe(true);
    open.release();
    expect(await screen.findByText(/Opened the .* in File Explorer/)).toBeTruthy();
    expect(busy(saves)).toBe(false);
  });
});

describe("Uninstall confirm (issue 138)", () => {
  /** Starts like the native side: answers at once, and the outcome arrives later. */
  function deferOutcome(a: FixtureApi) {
    const starts: unknown[] = [];
    a.startOperation = (request) => {
      starts.push(request);
      return Promise.resolve();
    };
    return starts;
  }

  async function openUninstall(user: ReturnType<typeof userEvent.setup>) {
    await loaded();
    await user.click(screen.getByRole("button", { name: "Manage PD2R" }));
    await user.click(screen.getByRole("menuitem", { name: "Uninstall…" }));
    const dialog = screen.getByRole("dialog", { name: /Uninstall Project Diablo 2/ });
    await within(dialog).findByText("lootfilter/default.filter");
    return dialog;
  }

  it("stays busy after the start answers, until the outcome report arrives", async () => {
    const { api, user } = mount("ready");
    const starts = deferOutcome(api);
    const dialog = await openUninstall(user);
    const confirm = within(dialog).getByRole("button", { name: "Uninstall" });
    await user.click(confirm);
    await waitFor(() => expect(starts).toHaveLength(1));
    await new Promise((r) => setTimeout(r, 0));
    expect(busy(confirm)).toBe(true);
    await user.click(confirm);
    expect(starts).toHaveLength(1);
    act(() =>
      api.emitOutcome({
        status: "succeeded",
        product_id: "pd2r",
        kind: "uninstall",
        report: { preserved: [], remaining: [], clean_install_backups: [] },
      }),
    );
    expect(await screen.findByRole("dialog", { name: "PD2R was uninstalled" })).toBeTruthy();
  });

  it("an outcome that arrives before the start answers isn't overwritten by it", async () => {
    const { api, user } = mount("ready");
    const dialog = await openUninstall(user);
    // The native side spawns the worker before it replies, so a fast failure can arrive first.
    const reply = deferred<void>();
    let starts = 0;
    api.startOperation = () => {
      starts++;
      return reply.promise;
    };
    const confirm = within(dialog).getByRole("button", { name: "Uninstall" });
    await user.click(confirm);
    expect(busy(confirm)).toBe(true);
    act(() =>
      api.emitOutcome({ status: "failed", product_id: "pd2r", kind: "uninstall", error: { code: "internal", message: "File locked" } }),
    );
    await act(async () => reply.resolve());
    await waitFor(() => expect(busy(confirm)).toBe(false));
    expect(blocked(confirm)).toBe(false);
    expect(screen.getByText(/^Something went wrong/)).toBeTruthy();
    await new Promise((r) => setTimeout(r, 0));
    expect(busy(confirm)).toBe(false);
    expect(starts).toBe(1);
  });

  it("a failed uninstall frees the confirm again", async () => {
    const { api, user } = mount("ready");
    const starts = deferOutcome(api);
    const dialog = await openUninstall(user);
    const confirm = within(dialog).getByRole("button", { name: "Uninstall" });
    await user.click(confirm);
    await waitFor(() => expect(starts).toHaveLength(1));
    act(() =>
      api.emitOutcome({ status: "failed", product_id: "pd2r", kind: "uninstall", error: { code: "internal", message: "Disk full" } }),
    );
    await waitFor(() => expect(busy(confirm)).toBe(false));
    expect(blocked(confirm)).toBe(false);
    expect(await screen.findByText(/^Something went wrong/)).toBeTruthy();
  });
});

describe("location dialog (issue 138)", () => {
  it("Use this installation is busy, with a spinner, until the choice answers", async () => {
    const { api, user } = mount("d2r-choose");
    const dialog = await screen.findByRole("dialog");
    // Detection has answered once the installations are listed.
    await within(dialog).findAllByRole("radio");
    const use = within(dialog).getByRole("button", { name: "Use this installation" });
    const select = hold(api, "selectGameLocation");
    await user.click(use);
    await user.click(use);
    expect(select.calls).toHaveLength(1);
    expect(busy(use)).toBe(true);
    expect(blocked(use)).toBe(true);
    expect(use.querySelector(".spinner")).not.toBeNull();
    expect(blocked(within(dialog).getByRole("button", { name: /Browse for another folder/ }))).toBe(true);
    select.release();
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("Browse is busy on its own: Use waits, but doesn't spin", async () => {
    const { api, user } = mount("d2r-choose");
    const dialog = await screen.findByRole("dialog");
    // Detection has answered once the installations are listed.
    await within(dialog).findAllByRole("radio");
    const use = within(dialog).getByRole("button", { name: "Use this installation" });
    const choose = hold(api, "chooseGameLocation");
    const browse = within(dialog).getByRole("button", { name: /Browse for another folder/ });
    await user.click(browse);
    await user.click(browse);
    expect(choose.calls).toHaveLength(1);
    expect(busy(browse)).toBe(true);
    expect(busy(use)).toBe(false);
    expect(blocked(use)).toBe(true);
    await user.click(use);
    expect(api.calls.some((c) => c.name === "selectGameLocation")).toBe(false);
    choose.release();
    await waitFor(() => expect(busy(browse)).toBe(false));
    expect(blocked(use)).toBe(false);
  });
});

function mountSelfUpdate(phase: string) {
  api = createFixtureApi("ready", { tick: 60_000 });
  const su = createSelfUpdateFixture(phase, { tick: 60_000 });
  const user = userEvent.setup();
  render(
    <ApiContext.Provider value={api}>
      <ToastProvider>
        <SelfUpdateProvider api={su}>
          <Shell product={sceneByKey("ready")!.product} />
        </SelfUpdateProvider>
      </ToastProvider>
    </ApiContext.Provider>,
  );
  return { su, user };
}

describe("self-update requests (issue 138)", () => {
  it("Download stays busy after the request answers, until the launcher's next phase arrives", async () => {
    const { su, user } = mountSelfUpdate("available");
    // Answers without a phase event, like the native updater before its first progress.
    let sent = 0;
    su.download = () => {
      sent++;
      return Promise.resolve();
    };
    await user.click(screen.getByRole("button", { name: /^Settings/ }));
    await user.click(screen.getByRole("tab", { name: "Launcher" }));
    const download = await within(screen.getByRole("tabpanel")).findByRole("button", { name: "Download" });
    await user.click(download);
    await new Promise((r) => setTimeout(r, 0));
    await user.click(download);
    expect(sent).toBe(1);
    expect(busy(download)).toBe(true);
    expect(download.querySelector(".spinner")).not.toBeNull();
    act(() => su.emit({ phase: "downloading", current: "1.2.0", next: "1.3.0", percent: 1 }));
    await waitFor(() => expect(screen.queryByRole("button", { name: "Download" })).toBeNull());
    su.dispose();
  });

  it("a failed Download frees the button and says why", async () => {
    const { su, user } = mountSelfUpdate("available");
    su.download = () => Promise.reject(new Error("offline"));
    await user.click(screen.getByRole("button", { name: /^Settings/ }));
    await user.click(screen.getByRole("tab", { name: "Launcher" }));
    const download = await within(screen.getByRole("tabpanel")).findByRole("button", { name: "Download" });
    await user.click(download);
    expect(await screen.findByText(/Couldn't start the launcher update/)).toBeTruthy();
    expect(busy(download)).toBe(false);
    su.dispose();
  });

  it("Restart to update sends one request and stays busy until the restart begins", async () => {
    const { su, user } = mountSelfUpdate("ready");
    let sent = 0;
    su.restartToUpdate = () => {
      sent++;
      return Promise.resolve();
    };
    await user.click(screen.getByRole("button", { name: /^Settings/ }));
    await user.click(screen.getByRole("tab", { name: "Launcher" }));
    const restart = await within(screen.getByRole("tabpanel")).findByRole("button", { name: "Restart to update" });
    await user.click(restart);
    await new Promise((r) => setTimeout(r, 0));
    await user.click(restart);
    expect(sent).toBe(1);
    expect(busy(restart)).toBe(true);
    su.dispose();
  });
});

describe("pending across pages and the Manage menu (issue 138)", () => {
  it("leaving the page mid-request and coming back keeps the action busy", async () => {
    const { api, user } = mount("install");
    await screen.findByText(/free space needed/);
    const start = hold(api, "startOperation");
    await user.click(screen.getByRole("button", { name: "Install" }));
    await user.click(screen.getByRole("button", { name: /^Settings/ }));
    await user.click(screen.getByRole("button", { name: "Project Diablo 2: Resurrected" }));
    const install = await screen.findByRole("button", { name: "Install" });
    expect(busy(install)).toBe(true);
    await user.click(install);
    expect(start.calls).toHaveLength(1);
    start.release();
    await screen.findByRole("progressbar");
  });

  it("the Manage menu waits while an action runs, and closes if one starts", async () => {
    const { api, user } = mount("ready");
    await loaded();
    const manage = screen.getByRole("button", { name: "Manage PD2R" });
    const play = hold(api, "playProduct");
    await user.click(screen.getByRole("button", { name: "Play" }));
    expect(blocked(manage)).toBe(true);
    await user.click(manage);
    expect(screen.queryByRole("menu")).toBeNull();
    play.release();
    await screen.findByRole("button", { name: "Playing" });
  });
});

describe("busy safety timeout (issue 138)", () => {
  it("a request that never answers frees its slot after BUSY_SAFETY_MS", async () => {
    vi.useFakeTimers();
    try {
      const { result } = renderHook(() => usePending());
      act(() => void result.current.run("stuck", () => new Promise(() => {})));
      expect(result.current.key).toBe("stuck");
      await act(() => vi.advanceTimersByTimeAsync(BUSY_SAFETY_MS - 1));
      expect(result.current.key).toBe("stuck");
      await act(() => vi.advanceTimersByTimeAsync(1));
      expect(result.current.key).toBeNull();
      // A later run isn't freed by the stuck one's timer.
      act(() => void result.current.run("next", () => new Promise(() => {})));
      expect(result.current.key).toBe("next");
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("toast text (issue 138)", () => {
  it("toast text is large: 17px body, 15px actions", () => {
    const css = readFileSync("src/ui/ui.css", "utf8");
    const rule = (sel: string) => css.match(new RegExp(`\\n${sel.replace(/[.]/g, "\\.")} \\{([^}]*)\\}`))![1];
    expect(rule(".toast")).toMatch(/font-size: 17px;/);
    expect(rule(".toast-actions")).toMatch(/font-size: 15px;/);
  });

  it("a busy button keeps the disabled look: the aria-busy rule sets no opacity", () => {
    const css = readFileSync("src/ui/ui.css", "utf8");
    for (const [, sel, body] of css.matchAll(/([^{}]*)\{([^}]*)\}/g)) {
      if (sel.includes("aria-busy")) expect(body, sel).not.toMatch(/opacity/);
    }
    expect(css).toMatch(/\.btn\[aria-disabled="true"\][^{]*\{[^}]*opacity: 0\.45/);
  });
});
