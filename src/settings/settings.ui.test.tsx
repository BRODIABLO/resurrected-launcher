// @vitest-environment jsdom
import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { readFileSync } from "node:fs";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { ApiContext } from "../api/context";
import { createFixtureApi, sceneByKey, type FixtureApi } from "../api/fixtures";
import type { GameLocation, LauncherError } from "../api/types";
import { PRODUCTS } from "../products";
import { Shell } from "../shell/Shell";
import { ToastProvider } from "../ui/Toast";

let api: FixtureApi | null = null;

async function openSettings(key: string, prepare?: (api: FixtureApi) => void, ready: RegExp = /build 3\.3\.0|wasn't found on this PC/) {
  api = createFixtureApi(key, { tick: 60_000 });
  prepare?.(api);
  const scene = sceneByKey(key)!;
  const user = userEvent.setup();
  render(
    <ApiContext.Provider value={api}>
      <ToastProvider>
        <Shell product={scene.product} />
      </ToastProvider>
    </ApiContext.Provider>,
  );
  await user.click(await screen.findByRole("button", { name: "Account" }));
  await user.click(screen.getByRole("menuitem", { name: /^Settings/ }));
  // Product state has loaded once the location row shows a store or the "not found" hint.
  await within(settings()).findByText(ready);
  return { api, user };
}

const tab = (name: string) => screen.getByRole("tab", { name });
const settings = () => screen.getByRole("dialog", { name: "Settings" });
const panel = () => within(settings()).getByRole("tabpanel");
/** A dialog Settings opened: never Settings itself. */
const NESTED = { name: /^(?!Settings$)/ };
const names = (a: FixtureApi) => a.calls.map((c) => c.name);
const reject = (code: LauncherError["code"]) => () => Promise.reject({ code, message: code } satisfies LauncherError);

beforeEach(() => localStorage.clear());
afterEach(() => {
  cleanup();
  api?.dispose();
  api = null;
});

describe("settings sub-nav", () => {
  it("lists a section per product and the shared ones, and shows one panel at a time", async () => {
    const { user } = await openSettings("ready");
    expect(within(settings()).getByRole("heading", { name: "Settings", level: 2 })).toBeTruthy();
    const tabs = within(screen.getByRole("tablist", { name: "Settings sections" })).getAllByRole("tab");
    expect(tabs.map((t) => t.textContent)).toEqual(["pd2rX", "Launcher", "Troubleshooting"]);
    expect(tab("pd2rX").getAttribute("aria-selected")).toBe("true");
    expect(within(settings()).getAllByRole("tabpanel")).toHaveLength(1);
    expect(panel().getAttribute("aria-labelledby")).toBe(tab("pd2rX").id);
    // Every aria-controls points at a rendered panel.
    for (const t of tabs) {
      const controls = t.getAttribute("aria-controls");
      if (controls) expect(document.getElementById(controls)).toBe(panel());
    }
    expect(tab("pd2rX").getAttribute("aria-controls")).toBe(panel().id);
    expect(tab("Launcher").hasAttribute("aria-controls")).toBe(false);

    await user.click(tab("Troubleshooting"));
    expect(within(settings()).getAllByRole("tabpanel")).toHaveLength(1);
    expect(within(panel()).getByRole("button", { name: "Export diagnostics…" })).toBeTruthy();
    expect(within(panel()).queryByText("Diablo II: Resurrected location")).toBeNull();
  });

  it("moves between sections with the arrow keys, Home and End, with one tab stop", async () => {
    const { user } = await openSettings("ready");
    expect(tab("pd2rX").tabIndex).toBe(0);
    expect(tab("Launcher").tabIndex).toBe(-1);
    tab("pd2rX").focus();
    await user.keyboard("{ArrowDown}");
    expect(document.activeElement).toBe(tab("Launcher"));
    expect(tab("Launcher").getAttribute("aria-selected")).toBe("true");
    expect(within(panel()).getByRole("switch", { name: "Start with Windows" })).toBeTruthy();
    await user.keyboard("{End}");
    expect(tab("Troubleshooting").getAttribute("aria-selected")).toBe("true");
    await user.keyboard("{ArrowDown}");
    expect(document.activeElement).toBe(tab("pd2rX"));
    await user.keyboard("{ArrowUp}");
    expect(document.activeElement).toBe(tab("Troubleshooting"));
    await user.keyboard("{Home}");
    expect(tab("pd2rX").getAttribute("aria-selected")).toBe("true");
    // Tab leaves the tab list for the panel's control.
    await user.tab();
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Change…" }));
  });

  // #127: the owner pressed ← → on the vertical section list and nothing happened.
  it("moves between sections with the left and right arrow keys too, wrapping at the ends", async () => {
    const { user } = await openSettings("ready");
    tab("pd2rX").focus();
    await user.keyboard("{ArrowRight}");
    expect(document.activeElement).toBe(tab("Launcher"));
    expect(tab("Launcher").getAttribute("aria-selected")).toBe("true");
    expect(within(panel()).getByRole("switch", { name: "Start with Windows" })).toBeTruthy();
    await user.keyboard("{ArrowRight}");
    expect(document.activeElement).toBe(tab("Troubleshooting"));
    expect(within(panel()).getByRole("button", { name: "Export diagnostics…" })).toBeTruthy();
    await user.keyboard("{ArrowRight}");
    expect(document.activeElement).toBe(tab("pd2rX"));
    await user.keyboard("{ArrowLeft}");
    expect(document.activeElement).toBe(tab("Troubleshooting"));
    await user.keyboard("{ArrowLeft}");
    expect(tab("Launcher").getAttribute("aria-selected")).toBe("true");
    expect(tab("Launcher").tabIndex).toBe(0);
    expect(tab("Troubleshooting").tabIndex).toBe(-1);
  });
});

describe("the Settings dialog", () => {
  it("opens on its selected tab over the page, and Esc, the close button and the backdrop each close it", async () => {
    const { user } = await openSettings("ready");
    const page = screen.getByRole("main", { name: "pd2rX" });
    expect(document.activeElement).toBe(tab("pd2rX"));
    const close = [
      () => user.keyboard("{Escape}"),
      () => user.click(screen.getByRole("button", { name: "Close Settings" })),
      () => user.click(document.querySelector(".settings-layer")!),
    ];
    for (const [i, act] of close.entries()) {
      await act();
      expect(screen.queryByRole("dialog"), `way ${i}`).toBeNull();
      // The page underneath was never replaced, and focus is back on what opened Settings.
      expect(screen.getByRole("main")).toBe(page);
      expect(document.activeElement).toBe(screen.getByRole("button", { name: "Account" }));
      await user.click(screen.getByRole("button", { name: "Account" }));
      await user.click(screen.getByRole("menuitem", { name: /^Settings/ }));
    }
  });

  it("a click inside doesn't close it", async () => {
    const { user } = await openSettings("ready");
    await user.click(within(panel()).getByRole("heading", { name: "pd2rX" }));
    expect(settings()).toBeTruthy();
  });

  it("keeps Tab inside, and Esc in a dialog it opened closes only that one", async () => {
    const { user } = await openSettings("ready");
    for (let i = 0; i < 10; i++) {
      await user.tab();
      expect(settings().contains(document.activeElement)).toBe(true);
    }
    await user.click(within(panel()).getByRole("button", { name: "Change…" }));
    await screen.findByRole("dialog", NESTED);
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog", NESTED)).toBeNull();
    expect(settings()).toBeTruthy();
  });

  // A dismissed notification or a button that turns disabled drops focus on the body.
  it("Tab and Esc still work once focus has left the dialog", async () => {
    const { user } = await openSettings("ready");
    (document.activeElement as HTMLElement).blur();
    await user.tab();
    expect(settings().contains(document.activeElement)).toBe(true);

    await user.click(within(panel()).getByRole("button", { name: "Change…" }));
    await screen.findByRole("dialog", NESTED);
    (document.activeElement as HTMLElement).blur();
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog", NESTED)).toBeNull();
    expect(settings()).toBeTruthy();
    (document.activeElement as HTMLElement).blur();
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("a dialog opened from it isn't inside it, so its entrance can't clip or shift that dialog", async () => {
    const { user } = await openSettings("ready");
    await user.click(within(panel()).getByRole("button", { name: "Change…" }));
    expect(settings().contains(await screen.findByRole("dialog", NESTED))).toBe(false);
  });

  it("opening it again reads the state again, as a section that couldn't read it says", async () => {
    let fail = true;
    const { user } = await openSettings(
      "ready",
      (a) => {
        const read = a.getProductState.bind(a);
        a.getProductState = (id) => (fail && id === "pd2rx" ? reject("internal")() : read(id));
      },
      /couldn't be read/,
    );
    expect(within(panel()).getByText(/Reopen Settings to try again/)).toBeTruthy();
    fail = false;
    await user.keyboard("{Escape}");
    await user.click(screen.getByRole("button", { name: "Account" }));
    await user.click(screen.getByRole("menuitem", { name: /^Settings/ }));
    expect(await within(panel()).findByText(/build 3\.3\.0/)).toBeTruthy();
  });

  it("a new section arrives from the side its tab is on", async () => {
    const { user } = await openSettings("ready");
    expect(panel().dataset.from).toBeUndefined();
    await user.click(tab("Launcher"));
    expect(panel().dataset.from).toBe("below");
    await user.click(tab("pd2rX"));
    expect(panel().dataset.from).toBe("above");
  });

  // The owner's rule: no view is ever see-through in motion.
  it("the dialog and its sections move without fading", () => {
    const css = readFileSync("src/settings/settings.css", "utf8").replaceAll("\r\n", "\n");
    const rule = (selector: string) => css.split(`\n${selector} {`)[1].split("\n}")[0];
    // A fade on the layer would fade the dialog in it, so the veil is a pseudo-element.
    expect(rule(".settings-layer")).not.toMatch(/animation|opacity/);
    expect(rule(".ghost-out.settings-layer")).toContain("animation: none !important");
    expect(rule(".settings")).toContain("animation: settings-in ");
    expect(rule(".ghost-out .settings")).toContain("animation: settings-out ");
    for (const name of ["settings-in", "settings-out", "nav-in", "arrive", "mark-in"]) {
      const body = new RegExp(`@keyframes ${name} \\{([\\s\\S]*?)\\n\\}`).exec(css)?.[1];
      expect(body, name).toContain("transform");
      expect(body, name).not.toContain("opacity");
    }
    // The edge fades are clear at rest, and scrolling is what shows them.
    expect(rule(".spanel::before,\n.spanel::after")).toMatch(/opacity: 0;[\s\S]*animation: edge linear both;/);
    expect(css).toMatch(/@keyframes edge \{\s*to \{\s*opacity: 1;/);
  });
});

describe("Product game section", () => {
  it("shows the D2R location with its store and build", async () => {
    await openSettings("ready");
    expect(within(panel()).getByText("C:\\Program Files (x86)\\Diablo II Resurrected")).toBeTruthy();
    expect(within(panel()).getByText(/Battle\.net · build 3\.3\.0/)).toBeTruthy();
  });

  it("Change… opens the location dialog; choosing moves nothing and a notice reports the recheck", async () => {
    const { api, user } = await openSettings("ready");
    const change = screen.getByRole("button", { name: "Change…" });
    await user.click(change);
    const dialog = await screen.findByRole("dialog", { name: "Choose pd2rX's D2R installation" });
    await user.click(await within(dialog).findByRole("radio", { name: /D:\\Games/ }));
    await user.click(within(dialog).getByRole("button", { name: "Use this installation" }));
    await waitFor(() => expect(screen.queryByRole("dialog", NESTED)).toBeNull());
    expect(api.calls.find((c) => c.name === "selectGameLocation")?.args).toEqual(["pd2rx", 1]);
    const notice = await screen.findByText(/Nothing was moved, copied or deleted/);
    expect(notice.textContent).toContain("D:\\Games\\Diablo II Resurrected");
    expect(notice.textContent).toContain("pd2rX 0.4.2 was found there and is ready to play.");
    expect(names(api)).not.toContain("startOperation");
    expect(document.activeElement).toBe(change);
  });

  // Issue 123: the owner's d2r-game folder, chosen with Browse when nothing was detected.
  const BROWSED: GameLocation = { path: "C:\\Users\\micah\\source\\repos\\d2r-game", build: "3.3.93847", store: "unknown", installed_products: [] };

  async function browse(user: ReturnType<typeof userEvent.setup>) {
    await user.click(screen.getByRole("button", { name: "Choose…" }));
    const dialog = await screen.findByRole("dialog", { name: "Choose pd2rX's D2R installation" });
    await user.click(within(dialog).getByRole("button", { name: "Browse for another folder…" }));
    await waitFor(() => expect(screen.queryByRole("dialog", NESTED)).toBeNull());
  }

  it("Browse… for D2R shows the chosen folder in the location row, not only in the notice (issue 123)", async () => {
    const { user } = await openSettings("d2r-missing", (a) => {
      a.picked = structuredClone(BROWSED);
      // The panel must reread state itself, not rely on another view's event.
      a.onStateChanged = () => Promise.resolve(() => {});
    });
    await browse(user);
    await screen.findByText(/Nothing was moved, copied or deleted/);
    await waitFor(() => expect(within(panel()).queryByText(/wasn't found on this PC/)).toBeNull());
    expect(within(panel()).getAllByText(BROWSED.path).length).toBeGreaterThan(0);
    expect(within(panel()).getByText(/Store not recognised · build 3\.3\.93847/)).toBeTruthy();
    expect(within(panel()).getByRole("button", { name: "Change…" })).toBeTruthy();
  });

  it("after a choice in Settings, the product page shows the new location too (issue 123)", async () => {
    const { user } = await openSettings("d2r-missing", (a) => {
      a.picked = structuredClone(BROWSED);
    });
    await browse(user);
    await waitFor(() => expect(within(panel()).queryByText(/wasn't found on this PC/)).toBeNull());
    await user.keyboard("{Escape}");
    expect(screen.getByRole("main", { name: "pd2rX" })).toBeTruthy();
    await waitFor(() => expect(screen.queryByText(/wasn't found on this PC/)).toBeNull());
  });

  it("browsing to a folder without D2R.exe shows an inline error", async () => {
    const { user } = await openSettings("ready", (a) => {
      a.chooseGameLocation = reject("d2r_not_found");
    });
    await user.click(screen.getByRole("button", { name: "Change…" }));
    const dialog = await screen.findByRole("dialog", NESTED);
    await user.click(within(dialog).getByRole("button", { name: "Browse for another folder…" }));
    expect((await within(dialog).findByRole("alert")).textContent).toMatch(/doesn't contain D2R\.exe/);
    expect(screen.getByRole("dialog", NESTED)).toBeTruthy();
  });

  it("is disabled while the game runs, with the reason next to it", async () => {
    await openSettings("running");
    const change = screen.getByRole("button", { name: "Change…" }) as HTMLButtonElement;
    expect(change.disabled).toBe(true);
    const why = screen.getByText("Quit the game to change this");
    expect(change.getAttribute("aria-describedby")).toBe(why.id);
  });

  it("explains why Change… is disabled when product state couldn't be read", async () => {
    await openSettings("ready", (a) => {
      a.getProductState = reject("internal");
    }, /couldn't be read/);
    const change = within(panel()).getByRole("button", { name: /Change…|Choose…/ }) as HTMLButtonElement;
    expect(change.disabled).toBe(true);
    const why = within(panel()).getByText(/Couldn't read the launcher's state/);
    expect(change.getAttribute("aria-describedby")).toBe(why.id);
  });

  it("offers Choose… when D2R wasn't found", async () => {
    await openSettings("d2r-missing");
    expect(screen.getByRole("button", { name: "Choose…" })).toBeTruthy();
  });
});

describe("Launcher", () => {
  it("Start with Windows is off by default and toggles with click and keyboard", async () => {
    const { api, user } = await openSettings("ready");
    await user.click(tab("Launcher"));
    const sw = within(panel()).getByRole("switch", { name: "Start with Windows" });
    await waitFor(() => expect(names(api)).toContain("getStartWithWindows"));
    expect(sw.getAttribute("aria-checked")).toBe("false");
    expect(within(panel()).getByText(/Opens in the tray/)).toBeTruthy();
    await user.click(sw);
    expect(sw.getAttribute("aria-checked")).toBe("true");
    await user.keyboard(" ");
    expect(sw.getAttribute("aria-checked")).toBe("false");
    await user.keyboard("{Enter}");
    expect(sw.getAttribute("aria-checked")).toBe("true");
    expect(api.calls.filter((c) => c.name === "setStartWithWindows").map((c) => c.args)).toEqual([[true], [false], [true]]);
  });

  it("reverts the switch and shows an error toast when it can't be changed", async () => {
    const { user } = await openSettings("ready", (a) => {
      a.setStartWithWindows = reject("access_denied");
    });
    await user.click(tab("Launcher"));
    const sw = within(panel()).getByRole("switch", { name: "Start with Windows" });
    await user.click(sw);
    expect((await screen.findByRole("alert")).textContent).toMatch(/Couldn't change Start with Windows/);
    expect(sw.getAttribute("aria-checked")).toBe("false");
  });
});

describe("Product folders section", () => {
  it("opens each pd2rX folder and its D2R folder's global plugins through openFolder", async () => {
    const { api, user } = await openSettings("ready");
    const folders = within(panel()).getByRole("region", { name: "pd2rX folders" });
    expect(within(folders).getByText("Loads only with pd2rX.", { exact: false })).toBeTruthy();
    expect(within(folders).getByText("Loads for every product in this D2R folder.")).toBeTruthy();
    for (const b of within(folders).getAllByRole("button")) await user.click(b);
    expect(api.calls.filter((c) => c.name === "openFolder").map((c) => c.args)).toEqual([
      ["pd2rx", "saves"],
      ["pd2rx", "settings"],
      ["pd2rx", "product_plugins"],
      ["pd2rx", "global_plugins"],
    ]);
    expect(within(panel()).getByText(/Plugins are allowed offline and in direct TCP\/IP co-op only/)).toBeTruthy();
  });

  it("says a plugins folder was created on its first open only", async () => {
    const { user } = await openSettings("ready");
    const open = () => within(within(panel()).getByRole("region", { name: "pd2rX folders" })).getAllByRole("button").at(-1)!;
    await user.click(open());
    expect(await screen.findByText(/It didn't exist yet, so the launcher created it empty/)).toBeTruthy();
    await user.click(screen.getByRole("button", { name: "Dismiss" }));
    await user.click(open());
    expect(screen.getByText("Opened the global plugins folder in File Explorer.")).toBeTruthy();
    expect(screen.queryByText(/created it/)).toBeNull();
  });

  it("takes the created message from openFolder's result, not a guess", async () => {
    const { user } = await openSettings("ready", (a) => {
      a.openFolder = () => Promise.resolve(false);
    });
    const pd2r = within(panel()).getByRole("region", { name: "pd2rX folders" });
    await user.click(within(pd2r).getByRole("button", { name: "Open plugins folder" }));
    expect(await screen.findByText("Opened the pd2rX plugins folder in File Explorer.")).toBeTruthy();
    expect(screen.queryByText(/created it/)).toBeNull();
  });

  it("a failure shows a red toast that never mentions administrator rights", async () => {
    const { user } = await openSettings("ready", (a) => {
      a.openFolder = reject("access_denied");
    });
    const pd2r = within(panel()).getByRole("region", { name: "pd2rX folders" });
    await user.click(within(pd2r).getByRole("button", { name: "Open plugins folder" }));
    const alert = await screen.findByRole("alert");
    expect(alert.closest(".toast")?.classList.contains("error")).toBe(true);
    expect(alert.textContent).toMatch(/Couldn't open the pd2rX plugins folder: access was denied/);
    expect(alert.textContent).not.toMatch(/admin/i);
  });

  it("offers only the global plugins folder until the product is installed", async () => {
    await openSettings("install");
    const folders = within(panel()).getByRole("region", { name: "pd2rX folders" });
    expect(within(folders).getAllByRole("button").map((b) => b.textContent)).toEqual(["Open global plugins"]);
    expect(within(panel()).getByText(/pd2rX isn't installed/)).toBeTruthy();
  });
});

describe("product isolation", () => {
  it.skipIf(PRODUCTS.length < 2)("changes and opens only the product whose section is shown", async () => {
    const { api, user } = await openSettings("09-ready", undefined, /· build 3\.4/);
    expect(tab("EOD").getAttribute("aria-selected")).toBe("true");
    await user.click(screen.getByRole("button", { name: "Change…" }));
    const dialog = await screen.findByRole("dialog", { name: "Choose EOD's D2R installation" });
    const radios = await within(dialog).findAllByRole("radio");
    await user.click(radios.find((r) => r.getAttribute("aria-checked") !== "true" && !(r as HTMLInputElement).checked)!);
    await user.click(within(dialog).getByRole("button", { name: "Use this installation" }));
    await waitFor(() => expect(screen.queryByRole("dialog", NESTED)).toBeNull());
    await user.click(within(within(panel()).getByRole("region", { name: "EOD folders" })).getAllByRole("button")[0]);
    for (const name of ["detectGameLocations", "selectGameLocation", "openFolder"]) {
      const calls = api.calls.filter((c) => c.name === name);
      expect(calls.length, name).toBeGreaterThan(0);
      expect(calls.every((c) => c.args[0] === "project-09"), name).toBe(true);
    }
  });

  it("says why a folder can't be chosen while another product is busy", async () => {
    const { user } = await openSettings("ready", (a) => (a.chooseGameLocation = reject("operation_in_progress")));
    await user.click(screen.getByRole("button", { name: "Change…" }));
    await user.click(await screen.findByRole("button", { name: "Browse for another folder…" }));
    expect((await screen.findByRole("alert")).textContent).toBe("Wait for the running operation to finish, then try again.");
  });

  it("keeps the shared preferences out of every product section", async () => {
    const { user } = await openSettings("ready");
    for (const name of ["pd2rX"]) {
      await user.click(tab(name));
      expect(within(panel()).queryByRole("switch")).toBeNull();
      expect(within(panel()).getByRole("region", { name: "Game installation" })).toBeTruthy();
    }
  });
});

describe("Troubleshooting", () => {
  it("copies the redacted launcher log and opens the logs folder (#186)", async () => {
    const { api, user } = await openSettings("ready");
    await user.click(tab("Troubleshooting"));
    await user.click(within(panel()).getByRole("button", { name: "Copy log" }));
    await screen.findByText(/Copied the end of the launcher log/);
    expect(await navigator.clipboard.readText()).toContain("started by <you>");
    await user.click(within(panel()).getByRole("button", { name: "Open logs folder" }));
    await waitFor(() => expect(names(api)).toContain("openLogsFolder"));
  });

  it("reviews the full report, re-previews with the log, and saves with Show in folder", async () => {
    const { api, user } = await openSettings("ready");
    await user.click(tab("Troubleshooting"));
    expect(within(panel()).getByText(/Repair is in the product's ⋯ Manage menu/)).toBeTruthy();
    const exportButton = within(panel()).getByRole("button", { name: "Export diagnostics…" });
    await user.click(exportButton);
    const dialog = await screen.findByRole("dialog", { name: "Review diagnostics before saving" });
    const report = within(dialog).getByLabelText("Report text");
    await waitFor(() => expect(report.textContent).toContain("Log included: no"));
    expect(report.textContent).toContain("User: <you>");
    expect(within(dialog).getAllByRole("listitem").map((li) => li.textContent)).toEqual(["Saves", "Account details"]);
    expect(within(dialog).getByText("<you>")).toBeTruthy();

    await user.click(within(dialog).getByRole("checkbox", { name: "Include the launcher log" }));
    await waitFor(() => expect(report.textContent).toContain("Log included: yes"));
    expect(api.calls.filter((c) => c.name === "previewDiagnostics").map((c) => c.args)).toEqual([[false], [true]]);

    await user.click(within(dialog).getByRole("button", { name: "Save as file…" }));
    await waitFor(() => expect(screen.queryByRole("dialog", NESTED)).toBeNull());
    expect(api.calls.find((c) => c.name === "saveDiagnostics")?.args).toEqual([true]);
    expect(screen.getByText(/Diagnostics saved\. Nothing was sent/)).toBeTruthy();
    // Settings stays open, and Tab goes on from its last control to the notification, then round again.
    const show = screen.getByRole("button", { name: "Show in folder" });
    screen.getByRole("button", { name: "Close Settings" }).focus();
    await user.tab();
    expect(document.activeElement).toBe(show);
    for (let i = 0; i < 12 && document.activeElement !== tab("Troubleshooting"); i++) await user.tab();
    expect(document.activeElement).toBe(tab("Troubleshooting"));
    await user.click(show);
    expect(names(api)).toContain("showDiagnosticsInFolder");
  });

  it("the review dialog traps focus, closes on Esc and returns focus to Export diagnostics…", async () => {
    const { user } = await openSettings("ready");
    await user.click(tab("Troubleshooting"));
    const exportButton = within(panel()).getByRole("button", { name: "Export diagnostics…" });
    await user.click(exportButton);
    const dialog = await screen.findByRole("dialog", NESTED);
    await waitFor(() => expect((within(dialog).getByRole("button", { name: "Save as file…" }) as HTMLButtonElement).disabled).toBe(false));
    for (let i = 0; i < 8; i++) {
      await user.tab();
      expect(dialog.contains(document.activeElement)).toBe(true);
    }
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog", NESTED)).toBeNull();
    expect(document.activeElement).toBe(exportButton);
  });

  it("locks the log checkbox while saving, so the file matches the previewed text", async () => {
    let finish: (saved: boolean) => void = () => {};
    const { api, user } = await openSettings("ready", (a) => {
      a.saveDiagnostics = (includeLog) => {
        a.calls.push({ name: "saveDiagnostics", args: [includeLog] });
        return new Promise<boolean>((resolve) => (finish = resolve));
      };
    });
    await user.click(tab("Troubleshooting"));
    await user.click(within(panel()).getByRole("button", { name: "Export diagnostics…" }));
    const dialog = await screen.findByRole("dialog", NESTED);
    const save = within(dialog).getByRole("button", { name: "Save as file…" }) as HTMLButtonElement;
    const log = within(dialog).getByRole("checkbox", { name: "Include the launcher log" }) as HTMLInputElement;
    await waitFor(() => expect(save.disabled).toBe(false));
    await user.click(save);
    expect(log.disabled).toBe(true);
    await user.click(log);
    expect(log.checked).toBe(false);
    expect(api.calls.filter((c) => c.name === "previewDiagnostics").map((c) => c.args)).toEqual([[false]]);
    finish(false);
    await waitFor(() => expect(log.disabled).toBe(false));
    expect(api.calls.find((c) => c.name === "saveDiagnostics")?.args).toEqual([false]);
  });

  it("stays open when the save dialog is cancelled", async () => {
    const { api, user } = await openSettings("ready", (a) => {
      a.saveDiagnostics = () => Promise.resolve(false);
    });
    await user.click(tab("Troubleshooting"));
    await user.click(within(panel()).getByRole("button", { name: "Export diagnostics…" }));
    const dialog = await screen.findByRole("dialog", NESTED);
    const save = within(dialog).getByRole("button", { name: "Save as file…" }) as HTMLButtonElement;
    await waitFor(() => expect(save.disabled).toBe(false));
    await user.click(save);
    await waitFor(() => expect(save.disabled).toBe(false));
    expect(screen.getByRole("dialog", NESTED)).toBeTruthy();
    expect(names(api)).not.toContain("showDiagnosticsInFolder");
  });
});
