// @vitest-environment jsdom
// #79: startup, state re-reads, tray requests and the clean-install report, against fixtures.
import { act, cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { PRODUCTS } from "../products";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { ApiContext } from "../api/context";
import { createFixtureApi, type FixtureApi } from "../api/fixtures";
import type { LauncherError } from "../api/types";
import { ToastProvider } from "../ui/Toast";
import { Shell } from "./Shell";

let api: FixtureApi | null = null;

/** Mounts the shell on a scene's state, without the scene's own dialog. */
function mount(key: string, tick = 60_000) {
  api = createFixtureApi(key, { tick });
  const user = userEvent.setup();
  render(
    <ApiContext.Provider value={api}>
      <ToastProvider>
        <Shell />
      </ToastProvider>
    </ApiContext.Provider>,
  );
  return { api, user };
}

const names = (a: FixtureApi) => a.calls.map((c) => c.name);
const count = (a: FixtureApi, name: string) => names(a).filter((n) => n === name).length;
const loaded = () => screen.findByRole("tablist");

beforeEach(() => localStorage.clear());
afterEach(() => {
  cleanup();
  api?.dispose();
  api = null;
});

describe("startup", () => {
  it("recovers the product before reading its state, then refreshes the catalog", async () => {
    const { api } = mount("ready");
    await loaded();
    const calls = names(api);
    expect(calls.indexOf("recoverProduct")).toBeGreaterThanOrEqual(0);
    expect(calls.indexOf("recoverProduct")).toBeLessThan(calls.indexOf("getProductState"));
    expect(calls).toContain("refreshCatalog");
    expect(api.calls.find((c) => c.name === "recoverProduct")!.args).toEqual(["pd2rx"]);
  });

  it("Play stays unavailable until recovery answers", async () => {
    let finish!: () => void;
    api = createFixtureApi("ready");
    const recover = api.recoverProduct;
    api.recoverProduct = (id) => (id === "pd2rx" ? new Promise((ok) => (finish = () => ok(recover(id)))) : recover(id));
    render(
      <ApiContext.Provider value={api}>
        <ToastProvider>
          <Shell />
        </ToastProvider>
      </ApiContext.Provider>,
    );
    await waitFor(() => expect(finish).toBeDefined());
    expect(screen.queryByRole("button", { name: "Play" })).toBeNull();
    expect(names(api)).not.toContain("getProductState");
    await act(async () => finish());
    expect(await screen.findByRole("button", { name: "Play" })).toBeTruthy();
  });

  it("a tray request during recovery reads no state until recovery answers", async () => {
    let finish!: () => void;
    api = createFixtureApi("blocked");
    const recover = api.recoverProduct;
    api.recoverProduct = (id) => (id === "pd2rx" ? new Promise((ok) => (finish = () => ok(recover(id)))) : recover(id));
    render(
      <ApiContext.Provider value={api}>
        <ToastProvider>
          <Shell />
        </ToastProvider>
      </ApiContext.Provider>,
    );
    await waitFor(() => expect(finish).toBeDefined());
    const a = api;
    await act(async () => a.emitTrayRequest({ action: "show_what_happened", product_id: "pd2rx", error: null }));
    await act(async () =>
      a.emitProgress({
        product_id: "pd2rx",
        kind: "install",
        phase: "downloading",
        boundary: null,
        bytes_done: null,
        bytes_total: null,
        files_done: null,
        files_total: null,
      }),
    );
    expect(names(a)).not.toContain("getProductState");
    await act(async () => finish());
    await loaded();
    expect(names(a).indexOf("recoverProduct")).toBeLessThan(names(a).indexOf("getProductState"));
  });

  it("a failed recovery still shows state", async () => {
    api = createFixtureApi("ready");
    api.recoverProduct = () => Promise.reject({ code: "internal", message: "x" } satisfies LauncherError);
    render(
      <ApiContext.Provider value={api}>
        <ToastProvider>
          <Shell />
        </ToastProvider>
      </ApiContext.Provider>,
    );
    expect(await screen.findByRole("button", { name: "Play" })).toBeTruthy();
  });
});

describe("state re-reads", () => {
  it("re-reads state on operation-progress and operation-outcome", async () => {
    const { api } = mount("downloading");
    await loaded();
    await waitFor(() => expect(count(api, "getProductState")).toBeGreaterThan(0));
    const before = count(api, "getProductState");
    await act(async () => api.emitProgress(api.scene.progress![0]));
    await waitFor(() => expect(count(api, "getProductState")).toBeGreaterThan(before));
    const mid = count(api, "getProductState");
    await act(async () => api.emitOutcome({ status: "cancelled", product_id: "pd2rx", kind: "install" }));
    await waitFor(() => expect(count(api, "getProductState")).toBeGreaterThan(mid));
  });

  it("coalesces a burst of events into at most two reads", async () => {
    const reads = (a: FixtureApi) => a.calls.filter((c) => c.name === "getProductState" && c.args[0] === "pd2rx").length;
    const { api } = mount("downloading");
    await loaded();
    await waitFor(() => expect(reads(api)).toBeGreaterThan(0));
    const before = reads(api);
    await act(async () => {
      for (let i = 0; i < 20; i++) api.emitProgress(api.scene.progress![0]);
    });
    await waitFor(() => expect(reads(api)).toBeGreaterThan(before));
    expect(reads(api) - before).toBeLessThanOrEqual(2);
  });

  it("re-reads at once for a new step, and shares one later read between its counts", async () => {
    const reads = (a: FixtureApi) => a.calls.filter((c) => c.name === "getProductState" && c.args[0] === "pd2rx").length;
    const { api } = mount("downloading");
    await loaded();
    const step = { ...api.scene.progress![0], phase: "verifying", boundary: "staged" } as const;
    const before = reads(api);
    await act(async () => api.emitProgress(step));
    expect(reads(api)).toBe(before + 1);
    // Each count settles before the next, so coalescing alone would read for every one.
    for (let i = 0; i < 20; i++) await act(async () => api.emitProgress(step));
    expect(reads(api) - before).toBeLessThanOrEqual(5);
    const counted = reads(api);
    await waitFor(() => expect(reads(api)).toBeGreaterThan(counted));
  });
});

describe("a game the launcher didn't start", () => {
  it.skipIf(PRODUCTS.length < 2)("is not the badge or the Play of a product that isn't installed", async () => {
    api = createFixtureApi("09-install");
    const read = api.getProductState;
    api.getProductState = async (id) => ({ ...(await read(id)), readiness: { status: "running", since: 1_700_000_000 }, running_product: null });
    render(
      <ApiContext.Provider value={api}>
        <ToastProvider>
          <Shell product="project-09" />
        </ToastProvider>
      </ApiContext.Provider>,
    );
    expect(await screen.findByText(/^Diablo II: Resurrected is running from the same D2R folder · Quit it to install EOD$/)).toBeTruthy();
    expect(screen.queryByText("Playing")).toBeNull();
    expect(screen.getByRole("button", { name: "Era of Destruction" })).toBeTruthy();
  });
});

describe("tray requests", () => {
  it("show_what_happened opens the product's Overview with its notice and the refusal", async () => {
    const { api, user } = mount("blocked");
    await loaded();
    await user.click(screen.getByRole("tab", { name: "Patch Notes" }));
    await user.click(await screen.findByRole("button", { name: "Account" }));
    await user.click(screen.getByRole("menuitem", { name: "Settings" }));
    const error: LauncherError = { code: "game_build_unsupported", message: "D2R build 3.3.1 isn't supported." };
    await act(async () => api.emitTrayRequest({ action: "show_what_happened", product_id: "pd2rx", error }));
    expect((await screen.findByRole("tab", { name: "Overview" })).getAttribute("aria-selected")).toBe("true");
    expect(screen.getByText(/isn't supported by/)).toBeTruthy();
    expect(screen.getByText("pd2rX can't be played yet. Its page says what to do.")).toBeTruthy();
  });

  it("quit_while_busy opens the Quit dialog; Cancel download and quit cancels, waits, then quits", async () => {
    const { api, user } = mount("downloading", 50);
    await loaded();
    await act(async () => api.emitTrayRequest({ action: "quit_while_busy", product_id: "pd2rx", error: null }));
    const dialog = await screen.findByRole("dialog", { name: "Quit while pd2rX is downloading?" });
    await user.click(within(dialog).getByRole("button", { name: "Cancel download and quit" }));
    await waitFor(() => expect(names(api)).toContain("quitLauncher"));
    expect(names(api).indexOf("cancelOperation")).toBeLessThan(names(api).indexOf("quitLauncher"));
  });

  it("quit_while_busy: Keep downloading closes the dialog", async () => {
    const { api, user } = mount("downloading");
    await loaded();
    await act(async () => api.emitTrayRequest({ action: "quit_while_busy", product_id: "pd2rx", error: null }));
    await user.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Keep downloading" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(names(api)).not.toContain("cancelOperation");
  });
});

describe("quit while busy", () => {
  it("re-renders during a slow stop cancel once, then quit after the cancelled outcome", async () => {
    const { api, user } = mount("downloading");
    await loaded();
    let cancels = 0;
    let quits = 0;
    api.cancelOperation = () => {
      cancels += 1;
      return Promise.resolve();
    };
    api.quitLauncher = () => {
      quits += 1;
      return Promise.resolve();
    };
    await act(async () => api.emitTrayRequest({ action: "quit_while_busy", product_id: "pd2rx", error: null }));
    const dialog = await screen.findByRole("dialog", { name: "Quit while pd2rX is downloading?" });
    await user.click(within(dialog).getByRole("button", { name: "Cancel download and quit" }));
    await waitFor(() => expect(cancels).toBe(1));
    // Live progress keeps re-rendering the shell while the stop waits.
    for (let i = 0; i < 10; i++) {
      await act(async () => api.emitProgress(api.scene.progress![0]));
    }
    await waitFor(() => expect(count(api, "getProductState")).toBeGreaterThan(2));
    expect(cancels).toBe(1);
    expect(quits).toBe(0);
    expect(within(dialog).getByRole("button", { name: "Stopping safely…" })).toBeTruthy();
    await act(async () => api.emitOutcome({ status: "cancelled", product_id: "pd2rx", kind: "install" }));
    await waitFor(() => expect(quits).toBe(1));
    expect(cancels).toBe(1);
  });
});

describe.skipIf(PRODUCTS.length < 2)("quit while two products are busy", () => {
  async function twoBusy() {
    const { api, user } = mount("downloading");
    const read = api.getProductState;
    const busy = new Set(["pd2rx", "project-09"]);
    api.getProductState = async (id) => ({ ...(await read("pd2rx")), product_id: id, running: busy.has(id) ? "install" : null });
    api.cancelOperation = () => Promise.resolve();
    api.quitLauncher = () =>
      busy.size ? Promise.reject({ code: "operation_in_progress", message: "busy" } satisfies LauncherError) : Promise.resolve();
    await loaded();
    await act(async () => api.emitTrayRequest({ action: "quit_while_busy", product_id: "pd2rx", error: null }));
    await screen.findByRole("dialog", { name: "Quit while pd2rX is downloading?" });
    return { api, user, busy };
  }

  it("asks about the second once the first has stopped, without an error", async () => {
    const { api, user, busy } = await twoBusy();
    await user.click(screen.getByRole("button", { name: "Cancel download and quit" }));
    await act(async () => {
      busy.delete("pd2rx");
      api.emitOutcome({ status: "cancelled", product_id: "pd2rx", kind: "install" });
    });
    await screen.findByRole("dialog", { name: "Quit while EOD is downloading?" });
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("leaves one page when a tray item switches product behind the dialog", async () => {
    const { api } = await twoBusy();
    await act(async () => api.emitTrayRequest({ action: "show_what_happened", product_id: "project-09", error: null }));
    await waitFor(() => expect(screen.getByRole("main", { name: "Era of Destruction" })).toBeTruthy());
    expect(document.querySelectorAll(".main > .view")).toHaveLength(1);
  });
});

describe("quit when the operation already ended", () => {
  const refused = () => Promise.reject({ code: "invalid_request", message: "pd2r has no operation running" } satisfies LauncherError);

  it("a cancel refused because nothing is running goes on to quit", async () => {
    const { api, user } = mount("downloading");
    await loaded();
    await act(async () => api.emitTrayRequest({ action: "quit_while_busy", product_id: "pd2rx", error: null }));
    const dialog = await screen.findByRole("dialog", { name: "Quit while pd2rX is downloading?" });
    const read = api.getProductState;
    api.getProductState = async (id) => ({ ...(await read(id)), running: null });
    api.cancelOperation = refused;
    let quits = 0;
    api.quitLauncher = () => {
      quits += 1;
      return Promise.resolve();
    };
    await user.click(within(dialog).getByRole("button", { name: "Cancel download and quit" }));
    await waitFor(() => expect(quits).toBe(1));
    expect(screen.queryByText(/no operation running/)).toBeNull();
  });

  it("a cancel refused while still running shows the error and lets the player try again", async () => {
    const { api, user } = mount("downloading");
    await loaded();
    await act(async () => api.emitTrayRequest({ action: "quit_while_busy", product_id: "pd2rx", error: null }));
    const dialog = await screen.findByRole("dialog", { name: "Quit while pd2rX is downloading?" });
    api.cancelOperation = refused;
    await user.click(within(dialog).getByRole("button", { name: "Cancel download and quit" }));
    expect(await screen.findByText(/^Something went wrong/)).toBeTruthy();
    expect(within(dialog).getByRole("button", { name: "Cancel download and quit" })).toBeTruthy();
    expect(names(api)).not.toContain("quitLauncher");
  });
});

describe("quit refused", () => {
  it("a refused quit shows why and re-enables both buttons", async () => {
    const { api, user } = mount("downloading");
    await loaded();
    await act(async () => api.emitTrayRequest({ action: "quit_while_busy", product_id: "pd2rx", error: null }));
    const dialog = await screen.findByRole("dialog", { name: "Quit while pd2rX is downloading?" });
    api.cancelOperation = () => Promise.resolve();
    api.quitLauncher = () =>
      Promise.reject({ code: "recovery_required", message: "Recovery is still running." } satisfies LauncherError);
    await user.click(within(dialog).getByRole("button", { name: "Cancel download and quit" }));
    await act(async () => api.emitOutcome({ status: "cancelled", product_id: "pd2rx", kind: "install" }));
    expect(await screen.findByText("An earlier change to pd2rX didn't finish. Choose Check again to restore it.")).toBeTruthy();
    const again = within(dialog).getByRole("button", { name: "Cancel download and quit" });
    expect(again.hasAttribute("disabled")).toBe(false);
    expect(within(dialog).getByRole("button", { name: "Keep downloading" }).hasAttribute("disabled")).toBe(false);
  });
});

describe("outcome report", () => {
  it("keeps clean-install backup locations that arrive while the product page isn't shown", async () => {
    const { api, user } = mount("ready");
    await loaded();
    await user.click(await screen.findByRole("button", { name: "Account" }));
    await user.click(screen.getByRole("menuitem", { name: "Settings" }));
    const backup = String.raw`C:\Games\D2R\mods\pd2r.backup-2`;
    await act(async () =>
      api.emitOutcome({
        status: "succeeded",
        product_id: "pd2rx",
        kind: "clean_install",
        report: { preserved: [], remaining: [], clean_install_backups: [backup] },
      }),
    );
    await user.click(screen.getByRole("button", { name: "pd2rX" }));
    expect(await screen.findByText(/Your previous files were backed up/)).toBeTruthy();
  });

  it("says the previous files were backed up, with Open backup and no paths", async () => {
    const { api, user } = mount("ready");
    await loaded();
    const backup = String.raw`C:\Games\D2R\mods\pd2r.backup-1`;
    await act(async () =>
      api.emitOutcome({
        status: "succeeded",
        product_id: "pd2rx",
        kind: "clean_install",
        report: { preserved: [], remaining: [], clean_install_backups: [backup] },
      }),
    );
    expect(await screen.findByText(/Clean install finished/)).toBeTruthy();
    expect(screen.getByText(/Your previous files were backed up\./)).toBeTruthy();
    expect(document.body.textContent).not.toContain("backup-1");
    await user.click(screen.getByRole("button", { name: "Open backup" }));
    expect(api.calls.at(-1)).toEqual({ name: "openFolder", args: ["pd2rx", "clean_install_backup"] });
    await user.click(screen.getByRole("button", { name: "Dismiss" }));
    expect(screen.queryByText(/Clean install finished/)).toBeNull();
  });

  it("a newer operation clears the last one's notice and failure toasts", async () => {
    const { api, user } = mount("ready");
    await loaded();
    await act(async () =>
      api.emitOutcome({
        status: "succeeded",
        product_id: "pd2rx",
        kind: "clean_install",
        report: { preserved: [], remaining: [], clean_install_backups: ["pd2r.backup-3"] },
      }),
    );
    await act(async () =>
      api.emitOutcome({
        status: "failed",
        product_id: "pd2rx",
        kind: "repair",
        error: { code: "internal", message: "Repair broke." },
      }),
    );
    expect(await screen.findByText(/Clean install finished/)).toBeTruthy();
    expect(screen.getByText(/^Something went wrong/)).toBeTruthy();
    await user.click(screen.getByRole("button", { name: "Manage pd2rX" }));
    await user.click(screen.getByRole("menuitem", { name: "Repair" }));
    await waitFor(() => expect(names(api)).toContain("startOperation"));
    await waitFor(() => expect(screen.queryByText(/Clean install finished/)).toBeNull());
    expect(screen.queryByText("Repair broke.")).toBeNull();
  });
});
