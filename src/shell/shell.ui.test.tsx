// @vitest-environment jsdom
import { readFileSync } from "node:fs";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { App } from "../App";
import { ApiContext } from "../api/context";
import { createFixtureApi, sceneByKey, type AccountFixture, type FixtureApi } from "../api/fixtures";
import { seenKey } from "../product/ProductPage";
import type { NewsState, ProgressEvent } from "../api/types";
import { PRODUCTS } from "../products";
import { createSelfUpdateFixture } from "../selfupdate/api";
import { SelfUpdateProvider } from "../selfupdate/SelfUpdate";
import { SETTINGS_TABS } from "../settings";
import { ToastProvider } from "../ui/Toast";
import { BRANDING } from "./branding";
import { LAST_PRODUCT_KEY, Shell } from "./Shell";

let api: FixtureApi | null = null;

function mount(key: string, prepare?: (api: FixtureApi) => void, tick = 60_000, account?: AccountFixture) {
  api = createFixtureApi(key, { tick, account });
  prepare?.(api);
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

const names = (a: FixtureApi) => a.calls.map((c) => c.name);
const focused = () => document.activeElement as HTMLElement;
const loaded = () => screen.findByRole("tablist");

beforeEach(() => {
  localStorage.clear();
});
afterEach(() => {
  cleanup();
  api?.dispose();
  api = null;
});

describe("shell", () => {
  it("shows the branding, products in spec order and the top-right account menu", async () => {
    mount("ready");
    await loaded();
    expect(screen.getByRole("img", { name: BRANDING.name })).toBeTruthy();
    const sidebar = screen.getByRole("navigation", { name: "Launcher" });
    const products = within(screen.getByRole("list", { name: "Products" })).getAllByRole("button");
    expect(products.map((b) => b.textContent)).toEqual([
      "pd2rX",
    ]);
    expect(products[0].getAttribute("aria-current")).toBe("page");
    // No redundant Settings or account buttons remain in the sidebar or title bar (#363).
    const titlebar = document.querySelector(".titlebar")!;
    expect(within(sidebar).queryByRole("button", { name: /^Settings/ })).toBeNull();
    expect(within(sidebar).queryByRole("button", { name: /^Sign (in|out)/ })).toBeNull();
    expect(within(titlebar as HTMLElement).queryByRole("button", { name: /^Account/ })).toBeNull();
    const header = document.querySelector(".launcher-header")!;
    expect(await within(header as HTMLElement).findByRole("button", { name: "Account" })).toBeTruthy();
  });

  it("marks the current product in the sidebar, behind Settings too", async () => {
    const { user } = mount("ready");
    await loaded();
    const at = () => screen.getByRole("list", { name: "Products" }).dataset.at;
    expect(at()).toBe("pd2r");
    await user.click(screen.getByRole("button", { name: "Account" }));
    await user.click(screen.getByRole("menuitem", { name: "Settings" }));
    expect(at()).toBe("pd2r");
  });

  it("the sidebar styles cover every product: colour, light and the edge bar's place", () => {
    const css = readFileSync("src/shell/shell.css", "utf8");
    PRODUCTS.forEach(({ hero }, i) => {
      expect(css).toContain(`.products[data-at="${hero}"]`);
      expect(css).toContain(`[data-mark="${hero}"] .sheen`);
      if (i > 0) expect(css).toMatch(new RegExp(`li:nth-child\\(${i + 1}\\) \\[aria-current\\]\\) \\{\\s+--at: ${i};`));
    });
  });

  it("a selected product or Settings tab has no outline of its own: only keyboard focus does", () => {
    const shell = readFileSync("src/shell/shell.css", "utf8");
    const settings = readFileSync("src/settings/settings.css", "utf8");
    for (const [css, selected] of [
      [shell, /\.item\[aria-current\]::before \{([^}]*)\}/g],
      [settings, /\[aria-selected="true"\] \{([^}]*)\}/g],
    ] as const) {
      const rules = [...css.matchAll(selected)];
      expect(rules).not.toHaveLength(0);
      for (const [, body] of rules) expect(body).not.toMatch(/border|outline|box-shadow/);
    }
    // The Settings thumb finds the selected tab by its place, so there is a rule for each tab after the first.
    SETTINGS_TABS.forEach((_, i) => {
      if (i > 0) expect(settings).toMatch(new RegExp(`:nth-child\\(${i + 1}\\)\\[aria-selected="true"\\]\\) \\{\\s+--at: ${i};`));
    });
  });

  it.skipIf(PRODUCTS.length < 2)("opens on the last product, or pd2rX", async () => {
    localStorage.setItem(LAST_PRODUCT_KEY, "project-09");
    const { user } = mount("ready");
    expect(screen.getByRole("button", { name: "Era of Destruction" }).getAttribute("aria-current")).toBe("page");
    await user.click(screen.getByRole("button", { name: "pd2rX" }));
    expect(localStorage.getItem(LAST_PRODUCT_KEY)).toBe("pd2rx");
  });

  it.each(["project-forever", "project-09", "project-classic", "pd2r"])("a saved %s selection falls back to pd2rX", (saved) => {
    localStorage.setItem(LAST_PRODUCT_KEY, saved);
    mount("ready");
    expect(screen.getByRole("button", { name: "pd2rX" }).getAttribute("aria-current")).toBe("page");
  });

  it("window controls and the drag region call the window commands", async () => {
    const { api, user } = mount("ready");
    await loaded();
    await user.click(screen.getByRole("button", { name: "Minimise" }));
    await user.click(screen.getByRole("button", { name: "Close" }));
    await user.pointer({ keys: "[MouseLeft]", target: screen.getByTestId("drag-region") });
    expect(names(api)).toEqual(expect.arrayContaining(["minimizeWindow", "closeWindow", "startWindowDrag"]));
    // No maximise (issue 135): no button, and double-clicking the drag region does nothing more.
    expect(screen.queryByRole("button", { name: "Maximise" })).toBeNull();
    const before = api.calls.length;
    await user.dblClick(screen.getByTestId("drag-region"));
    expect(names(api).slice(before).filter((n) => n !== "startWindowDrag")).toEqual([]);
  });

  it("tab order: window controls → account menu → sidebar → tabs → action row → news → pd2rX pages", async () => {
    const { user } = mount("ready");
    await loaded();
    await screen.findByText(/TCP\/IP co-op testing weekend/);
    await screen.findByRole("button", { name: "Account" });
    const order: string[] = [];
    for (let i = 0; i < 13; i++) {
      await user.tab();
      order.push(focused().getAttribute("aria-label") ?? focused().textContent!.replace(/\s+/g, " ").trim());
    }
    expect(order.slice(0, 8)).toEqual([
      "Minimise",
      "Close",
      "Account",
      "pd2rX",
      "GitHub",
      "Overview",
      "Play",
      "Manage pd2rX",
    ]);
    expect(order.slice(8, 11).every((t) => /ago/.test(t))).toBe(true);
    expect(order[11]).toMatch(/Wheel of Fate/);
    expect(order[12]).toMatch(/pd2rX wiki/);
  });

  it.skipIf(PRODUCTS.length < 2)("arrow keys move within the sidebar list; Enter activates", async () => {
    const { user } = mount("ready");
    await loaded();
    screen.getByRole("button", { name: "pd2rX" }).focus();
    await user.keyboard("{ArrowDown}");
    expect(focused().textContent).toBe("Era of Destruction");
    await user.keyboard("{Enter}");
    expect(focused().getAttribute("aria-current")).toBe("page");
  });

  it("the wheel and wiki cards sit under the news and open by id", async () => {
    const { api, user } = mount("ready");
    await loaded();
    const news = await screen.findByRole("region", { name: "News" });
    for (const [name, id] of [[/Wheel of Fate/, "wheel"], [/pd2rX wiki/, "wiki"]] as const) {
      const card = screen.getByRole("button", { name });
      expect(card.compareDocumentPosition(news) & Node.DOCUMENT_POSITION_PRECEDING).toBeTruthy();
      await user.click(card);
      expect(api.calls.at(-1)).toEqual({ name: "openSocialLink", args: [id] });
    }
  });

  it("sidebar social links sit below the products list and open by id", async () => {
    const { api, user } = mount("ready");
    await loaded();
    const list = screen.getByRole("list", { name: "Products" });
    for (const [label, id] of [["GitHub", "github"]]) {
      const link = screen.getByRole("button", { name: label });
      expect(link.getAttribute("title")).toBe(label);
      expect(link.compareDocumentPosition(list) & Node.DOCUMENT_POSITION_PRECEDING).toBeTruthy();
      await user.click(link);
      expect(api.calls.at(-1)).toEqual({ name: "openSocialLink", args: [id] });
    }
    // Upstream's Discord and Ko-fi are not this fork's.
    for (const label of ["Discord", "Ko-fi"]) expect(screen.queryByRole("button", { name: label })).toBeNull();
  });

  it("shows sidebar badges with accessible names", async () => {
    mount("blocked");
    expect(await screen.findByRole("img", { name: "error" })).toBeTruthy();
    cleanup();
    mount("update");
    expect(await screen.findByRole("img", { name: "update available" })).toBeTruthy();
    cleanup();
    mount("downloading");
    expect(await screen.findByRole("img", { name: /^\d+% done$/ })).toBeTruthy();
  });

  it("Settings renders src/settings from the top-right account menu", async () => {
    const { user } = mount("ready");
    await user.click(await screen.findByRole("button", { name: "Account" }));
    await user.click(screen.getByRole("menuitem", { name: "Settings" }));
    expect(screen.getByRole("heading", { name: "Settings" })).toBeTruthy();
  });
});

describe("top-right account menu (#363)", () => {
  it("when signed in: shows a neutral Signed in label (never account_id); menu exposes Settings and Sign out", async () => {
    const { api, user } = mount("ready", undefined, 60_000, { account: "signed_in" });
    await loaded();
    const trigger = await screen.findByRole("button", { name: "Signed in" });
    expect(trigger.closest(".titlebar")).toBeNull();
    expect(trigger.closest(".launcher-header")).not.toBeNull();
    expect(screen.queryByText(/fixture-account/)).toBeNull();
    expect(screen.queryByRole("button", { name: /^Settings/ })).toBeNull();
    expect(screen.queryByRole("button", { name: /^Sign out/ })).toBeNull();
    await user.click(trigger);
    const menu = screen.getByRole("menu");
    expect(within(menu).getAllByRole("menuitem").map((m) => m.textContent?.trim())).toEqual(["Account details↗", "Settings", "Sign out"]);
    // The card above the menu names it: no presence, no account id.
    expect(document.getElementById(menu.getAttribute("aria-labelledby")!)!.textContent).toBe("Project accountSigned in");
    expect(document.querySelectorAll(".signed-in-dot")).toHaveLength(2);
    await user.click(within(menu).getByRole("menuitem", { name: "Account details" }));
    expect(api.calls.at(-1)).toEqual({ name: "openSocialLink", args: ["account"] });
    await user.click(trigger);
    await user.click(screen.getByRole("menuitem", { name: "Sign out" }));
    await waitFor(() => expect(names(api)).toContain("signOut"));
    expect(await screen.findByRole("button", { name: "Account" })).toBeTruthy();
  });

  it("when signed out: Settings stays reachable and Standard stays playable", async () => {
    const { api, user } = mount("ready", undefined, 60_000, { account: "signed_out" });
    await loaded();
    const trigger = await screen.findByRole("button", { name: "Account" });
    await user.click(trigger);
    const menu = screen.getByRole("menu");
    expect(within(menu).getAllByRole("menuitem").map((m) => m.textContent?.trim())).toEqual(["Sign in", "Settings"]);
    expect(document.querySelector(".signed-in-dot")).toBeNull();
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("menu")).toBeNull();
    await user.click(screen.getByRole("button", { name: "Play" }));
    await waitFor(() => expect(names(api)).toContain("playProduct"));
  });

  it("when account is unavailable: a gear opens Settings, with no account label", async () => {
    const { api, user } = mount("ready", undefined, 60_000, { account: "unavailable" });
    await loaded();
    const settings = await screen.findByRole("button", { name: "Settings" });
    expect(settings.getAttribute("aria-haspopup")).toBe("dialog");
    // The gear is all it shows; its name is a label beside it on hover and focus.
    expect(settings.querySelector(".trigger-name")!.textContent).toBe("Settings");
    expect(screen.queryByRole("button", { name: "Account" })).toBeNull();
    await user.click(screen.getByRole("button", { name: "Play" }));
    await waitFor(() => expect(names(api)).toContain("playProduct"));
    await user.click(settings);
    expect(screen.getByRole("heading", { name: "Settings" })).toBeTruthy();
  });

  it("supports keyboard open (Enter/Space/ArrowDown/ArrowUp), arrow navigation, Escape and focus return", async () => {
    const { user } = mount("ready", undefined, 60_000, { account: "signed_in" });
    await loaded();
    const trigger = await screen.findByRole("button", { name: "Signed in" });

    trigger.focus();
    await user.keyboard("{Enter}");
    expect(screen.getByRole("menu")).toBeTruthy();
    expect(focused().textContent?.trim()).toBe("Account details↗");
    await user.keyboard("{ArrowDown}{ArrowDown}");
    expect(focused().textContent?.trim()).toBe("Sign out");
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("menu")).toBeNull();
    expect(focused()).toBe(trigger);

    await user.keyboard(" ");
    expect(screen.getByRole("menu")).toBeTruthy();
    await user.keyboard("{Escape}");
    expect(focused()).toBe(trigger);

    await user.keyboard("{ArrowUp}");
    expect(focused().textContent?.trim()).toBe("Sign out");
    await user.keyboard("{ArrowUp}");
    expect(focused().textContent?.trim()).toBe("Settings");
    await user.keyboard("{Enter}");
    expect(screen.queryByRole("menu")).toBeNull();
    expect(screen.getByRole("heading", { name: "Settings" })).toBeTruthy();
  });

  it("closes on Tab and on outside click", async () => {
    const { user } = mount("ready", undefined, 60_000, { account: "signed_out" });
    await loaded();
    const trigger = await screen.findByRole("button", { name: "Account" });

    await user.click(trigger);
    expect(screen.getByRole("menu")).toBeTruthy();
    await user.tab();
    await waitFor(() => expect(screen.queryByRole("menu")).toBeNull());

    await user.click(trigger);
    expect(screen.getByRole("menu")).toBeTruthy();
    await user.click(screen.getByRole("main"));
    await waitFor(() => expect(screen.queryByRole("menu")).toBeNull());
  });

  it("shows the self-update indicator dot on the closed trigger and Settings menu item", async () => {
    api = createFixtureApi("ready", { tick: 60_000, account: { account: "signed_in" } });
    const su = createSelfUpdateFixture("ready", { tick: 20 });
    const user = userEvent.setup();
    render(
      <ApiContext.Provider value={api}>
        <ToastProvider>
          <SelfUpdateProvider api={su}>
            <Shell product="pd2rx" />
          </SelfUpdateProvider>
        </ToastProvider>
      </ApiContext.Provider>,
    );
    try {
      await loaded();
      const later = await screen.findByRole("button", { name: "Later" });
      await user.click(later);
      const trigger = await screen.findByRole("button", { name: /^Signed in/ });
      expect(within(trigger).getByRole("img", { name: "launcher update" })).toBeTruthy();
      await user.click(trigger);
      const settingsItem = screen.getByRole("menuitem", { name: /^Settings/ });
      expect(within(settingsItem).getByRole("img", { name: "launcher update" })).toBeTruthy();
      await user.click(settingsItem);
      expect(screen.getByRole("heading", { name: "Settings" })).toBeTruthy();
      await waitFor(() => expect(screen.queryByRole("img", { name: "launcher update" })).toBeNull());
    } finally {
      su.dispose();
    }
  });

  it("shows the Discord display name as plain text, one line with an ellipsis, never account_id (#375)", async () => {
    const { user } = mount("ready", undefined, 60_000, { account: "signed_in", displayName: "<script>alert(1)</script>" });
    await loaded();
    const trigger = await screen.findByRole("button", { name: "<script>alert(1)</script>" });
    const label = trigger.querySelector(".account-name")!;
    expect(label.textContent).toBe("<script>alert(1)</script>");
    expect(label.children).toHaveLength(0);
    expect(document.querySelector("script")).toBeNull();
    expect(screen.queryByText(/fixture-account/)).toBeNull();
    trigger.focus();
    await user.keyboard("{ArrowDown}");
    expect(document.querySelector(".account-title")!.textContent).toBe("<script>alert(1)</script>");
    expect(document.querySelector("script")).toBeNull();
    await user.keyboard("{Escape}");
    expect(focused()).toBe(trigger);
  });

  it("a long display name stays on one truncated line on hover and wraps inside the card (#375, #437)", async () => {
    const { user } = mount("ready", undefined, 60_000, { account: "signed_in_long" });
    await loaded();
    const trigger = await screen.findByRole("button", { name: "Abcdefghijklmnopqrstuvwxyz ABCDE" });
    expect(trigger.querySelector(".trigger-name")!.classList.contains("account-name")).toBe(true);
    await user.click(trigger);
    expect(document.querySelector(".account-title")!.textContent).toBe("Abcdefghijklmnopqrstuvwxyz ABCDE");
    const css = readFileSync("src/shell/shell.css", "utf8");
    const rule = css.match(/\.account-name \{([^}]*)\}/)![1];
    for (const decl of ["max-width: 180px", "white-space: nowrap", "overflow: hidden", "text-overflow: ellipsis"]) {
      expect(rule).toContain(decl);
    }
    expect(css).toMatch(/\.account-title \{[^}]*overflow-wrap: anywhere;/);
  });

  it.each([["   "], ["\u200d\u3164\u2800"], ["a\u2028b"], ["evil\u202etxt"], ["fixture-account"], ["x".repeat(33)]])(
    "falls back to Signed in for an unusable display name %j (#375)",
    async (displayName) => {
      mount("ready", undefined, 60_000, { account: "signed_in", displayName });
      await loaded();
      expect(await screen.findByRole("button", { name: "Signed in" })).toBeTruthy();
    },
  );

  it("sign-out and a new account without a name never keep the old name (#375)", async () => {
    const account: AccountFixture = { account: "signed_in_named" };
    const { api, user } = mount("ready", undefined, 60_000, account);
    await loaded();
    await user.click(await screen.findByRole("button", { name: "Ember Wanderer" }));
    await user.click(screen.getByRole("menuitem", { name: "Sign out" }));
    await user.click(await screen.findByRole("button", { name: "Account" }));
    expect(screen.queryByText("Ember Wanderer")).toBeNull();
    account.displayName = undefined;
    await user.click(screen.getByRole("menuitem", { name: "Sign in" }));
    await waitFor(() => expect(names(api)).toContain("signIn"));
    act(() => api.finishSignIn(true));
    expect(await screen.findByRole("button", { name: "Signed in" })).toBeTruthy();
    expect(screen.queryByText("Ember Wanderer")).toBeNull();
  });
});

describe("product page", () => {
  it("tabs use tab roles; arrow keys switch them", async () => {
    const { user } = mount("ready");
    const overview = within(await loaded()).getByRole("tab", { name: "Overview" });
    expect(overview.getAttribute("aria-selected")).toBe("true");
    expect(screen.getByRole("tabpanel").getAttribute("aria-labelledby")).toBe(overview.id);
    overview.focus();
    await user.keyboard("{ArrowRight}");
    const notes = screen.getByRole("tab", { name: "Patch Notes" });
    expect(focused()).toBe(notes);
    expect(notes.getAttribute("aria-selected")).toBe("true");
    expect(await screen.findByRole("heading", { name: "pd2rX Patch 0.4.2 notes" })).toBeTruthy();
  });

  it("the hero title is always exactly two lines and the art has an accessible name", async () => {
    mount("ready");
    await loaded();
    const title = screen.getByRole("heading", { level: 1 });
    expect(title.children).toHaveLength(2);
    expect(screen.getByRole("img", { name: /A ruined cathedral under a full moon/ })).toBeTruthy();
  });

  it.skipIf(PRODUCTS.length < 2)("a product without a release: no tabs, ribbon and description; Follow opens the Discord", async () => {
    const { api, user } = mount("coming-soon");
    expect(await screen.findByText("Coming soon")).toBeTruthy();
    expect(screen.queryByRole("tablist")).toBeNull();
    await user.click(screen.getByRole("button", { name: "Follow for updates on Discord" }));
    expect(api.calls.at(-1)).toEqual({ name: "openCommunityPage", args: [] });
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it.skipIf(PRODUCTS.length < 2)("Follow shows why when opening the Discord is refused", async () => {
    const { user } = mount("coming-soon", (a) => {
      a.openCommunityPage = () => Promise.reject({ code: "internal", message: "opening the Discord failed" });
    });
    await user.click(await screen.findByRole("button", { name: "Follow for updates on Discord" }));
    expect(await screen.findByText(/^Something went wrong/)).toBeTruthy();
  });

  it("news: up to three items, opened by index", async () => {
    const { api, user } = mount("ready", (a) => {
      a.scene.news.pd2rx = {
        status: "ok",
        items: ["2026-11-01", "2026-11-05", "2026-10-01", "2026-11-03"].map((d, i) => ({ tag: "Guide", title: `N${i}`, published: d })),
      };
    });
    await screen.findByText("N1");
    const feed = screen.getByRole("region", { name: "News" });
    const items = within(feed).getAllByRole("button", { name: /N\d/ });
    expect(items.map((b) => b.textContent!.match(/N\d/)![0])).toEqual(["N1", "N3", "N0"]);
    await user.click(items[0]);
    expect(api.calls.at(-1)).toEqual({ name: "openNewsLink", args: ["pd2rx", 1] });
  });

  it("news: See all lists every item newest first, in-app (issue 192)", async () => {
    const { api, user } = mount("ready", (a) => {
      a.scene.news.pd2rx = {
        status: "ok",
        items: ["2026-11-01", "2026-11-05", "2026-10-01", "2026-11-03"].map((d, i) => ({ tag: "Guide", title: `N${i}`, published: d })),
      };
    });
    await screen.findByText("N1");
    const seeAll = within(screen.getByRole("region", { name: "News" })).getByRole("button", { name: "See all (4)" });
    await user.click(seeAll);
    const dialog = screen.getByRole("dialog", { name: "All news" });
    // Outside .feed/.bottom, so its backdrop is not trapped under their stacking context.
    expect(dialog.closest(".feed")).toBeNull();
    const items = within(dialog).getAllByRole("button", { name: /N\d/ });
    expect(items.map((b) => b.textContent!.match(/N\d/)![0])).toEqual(["N1", "N3", "N0", "N2"]);
    await user.click(items[3]);
    expect(api.calls.at(-1)).toEqual({ name: "openNewsLink", args: ["pd2rx", 2] });
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(document.activeElement).toBe(seeAll);
  });

  it("news: three items or fewer have no See all", async () => {
    mount("ready", (a) => {
      a.scene.news.pd2rx = {
        status: "ok",
        items: ["2026-11-01", "2026-11-05", "2026-10-01"].map((d, i) => ({ tag: "Guide", title: `N${i}`, published: d })),
      };
    });
    await screen.findByText("N1");
    expect(screen.queryByRole("button", { name: /See all/ })).toBeNull();
  });

  it("news cards show tag, date, title and an optional summary, inside the link (issue 139)", async () => {
    const { api, user } = mount("ready", (a) => {
      a.scene.news.pd2rx = {
        status: "ok",
        items: [
          { tag: "Announcement", title: "With summary", summary: "A short description.", published: "2026-11-05" },
          { tag: "Guide", title: "No summary", published: "2026-11-01" },
        ],
      };
    });
    const feed = await screen.findByRole("region", { name: "News" });
    const [first, second] = await within(feed).findAllByRole("button");
    expect(within(first).getByText("Announcement").className).toBe("feed-tag");
    expect(within(first).getByText("A short description.").className).toBe("feed-summary");
    expect(first.textContent).toMatch(/With summary.*A short description\./);
    expect(second.querySelector(".feed-summary")).toBeNull();
    expect(within(second).getByText("Guide").className).toBe("feed-tag");
    await user.click(within(first).getByText("A short description."));
    expect(api.calls.at(-1)).toEqual({ name: "openNewsLink", args: ["pd2rx", 0] });
  });

  it("news: a refused link shows why and reloads the feed", async () => {
    const { api, user } = mount("ready", (a) => {
      a.openNewsLink = () => Promise.reject({ code: "invalid_request", message: "no news item 0 for pd2r; load news again" });
    });
    const feed = await screen.findByRole("region", { name: "News" });
    await user.click((await within(feed).findAllByRole("button"))[0]);
    expect(await screen.findByText(/^Something went wrong/)).toBeTruthy();
    await waitFor(() => expect(names(api).filter((n) => n === "getNews")).toHaveLength(2));
  });

  it("news: Retry shows Retrying, disables the button, then Still offline on another failure", async () => {
    const replies: ((s: NewsState) => void)[] = [];
    mount("offline", (a) => {
      a.getNews = () => new Promise<NewsState>((resolve) => replies.push(resolve));
    });
    await waitFor(() => expect(replies).toHaveLength(1));
    replies[0]({ status: "offline" });
    const retry = await screen.findByRole("button", { name: "Retry" });
    expect(screen.getByText(/News needs a connection/)).toBeTruthy();
    await userEvent.click(retry);
    await waitFor(() => expect(replies).toHaveLength(2));
    expect(screen.getByText(/Retrying/)).toBeTruthy();
    // aria-disabled, never disabled: the focused button keeps focus (#209).
    expect(retry.getAttribute("aria-disabled")).toBe("true");
    expect((retry as HTMLButtonElement).disabled).toBe(false);
    await userEvent.click(retry);
    expect(replies).toHaveLength(2);
    await act(async () => replies[1]({ status: "offline" }));
    expect(screen.getByText(/Still offline \(tried at \d\d:\d\d\)\./)).toBeTruthy();
    expect(screen.getByRole("button", { name: "Retry" }).getAttribute("aria-disabled")).toBeNull();
    await userEvent.click(screen.getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(replies).toHaveLength(3));
    await act(async () => replies[2]({ status: "ok", items: [{ tag: "Guide", title: "Latest", published: "2026-11-01" }] }));
    expect(screen.getByText(/Latest/)).toBeTruthy();
    expect(screen.queryByText(/Still offline/)).toBeNull();
  });

  it("news: Retry keeps focus, aria-busy is on the updated region and the live region excludes the button", async () => {
    const replies: ((s: NewsState) => void)[] = [];
    mount("offline", (a) => {
      a.getNews = () => new Promise<NewsState>((resolve) => replies.push(resolve));
    });
    await waitFor(() => expect(replies).toHaveLength(1));
    replies[0]({ status: "offline" });
    const retry = await screen.findByRole("button", { name: "Retry" });
    const status = screen.getByRole("status");
    expect(status.contains(retry)).toBe(false);
    retry.focus();
    await userEvent.keyboard("{Enter}");
    await waitFor(() => expect(replies).toHaveLength(2));
    expect(document.activeElement).toBe(retry);
    expect(retry.getAttribute("aria-busy")).toBeNull();
    expect(retry.closest(".feed-empty")!.getAttribute("aria-busy")).toBe("true");
    expect(status.textContent).toBe("Retrying…");
    await act(async () => replies[1]({ status: "offline" }));
    expect(document.activeElement).toBe(retry);
    expect(retry.closest(".feed-empty")!.getAttribute("aria-busy")).toBeNull();
  });

  it("news: the section has no NEWS label heading (issue 216)", async () => {
    mount("ready");
    const feed = await screen.findByRole("region", { name: "News" });
    expect(within(feed).queryByRole("heading")).toBeNull();
  });

  it("news: two refused-link reloads resolving out of order show only the latest", async () => {
    const replies: ((s: NewsState) => void)[] = [];
    const item = (title: string) => ({ tag: "Guide", title, published: "2026-11-01" });
    const { user } = mount("ready", (a) => {
      a.getNews = () => new Promise<NewsState>((resolve) => replies.push(resolve));
      a.openNewsLink = () => Promise.reject({ code: "invalid_request", message: "load news again" });
    });
    await waitFor(() => expect(replies).toHaveLength(1));
    replies[0]({ status: "ok", items: [item("First")] });
    await user.click(await screen.findByRole("button", { name: /First/ }));
    await waitFor(() => expect(replies).toHaveLength(2));
    await user.click(screen.getByRole("button", { name: /First/ }));
    await waitFor(() => expect(replies).toHaveLength(3));
    await act(async () => replies[2]({ status: "ok", items: [item("Latest")] }));
    await act(async () => replies[1]({ status: "ok", items: [item("Stale")] }));
    const feed = screen.getByRole("region", { name: "News" });
    expect(within(feed).getByText(/Latest/)).toBeTruthy();
    expect(within(feed).queryByText(/Stale/)).toBeNull();
  });

  it("news: empty renders nothing; offline offers Retry", async () => {
    mount("ready", (a) => (a.scene.news.pd2rx = { status: "ok", items: [] }));
    await screen.findByRole("button", { name: "Play" });
    // While news is still loading the section shows its heading; it must vanish once the empty list lands.
    await waitFor(() => expect(screen.queryByRole("region", { name: "News" })).toBeNull());
    expect(screen.queryByText("Nothing yet.")).toBeNull();
    cleanup();
    localStorage.clear();
    const { api, user } = mount("offline");
    expect(await screen.findByText(/News needs a connection/)).toBeTruthy();
    await user.click(within(screen.getByRole("region", { name: "News" })).getByRole("button", { name: "Retry" }));
    expect(names(api).filter((n) => n === "getNews")).toHaveLength(2);
  });

  it("Patch Notes put each Markdown section in its own titled box; HTML and images stay text", async () => {
    // The published pd2r 0.2.0-alpha notes open on `#### Items` with no summary (#128).
    const notes = [
      "#### Items",
      "",
      "- Crushing blow rolls on **normal** hits.",
      "- <b>raw</b> ![art](https://example.com/a.png)",
      "",
      "#### Uber bosses",
      "",
      "- Uber areas have no waypoint.",
    ].join("\n");
    const { user } = mount("ready", (a) => {
      a.scene.notes = [{ ...a.scene.notes[0], notes }];
    });
    await user.click(within(await loaded()).getByRole("tab", { name: "Patch Notes" }));
    const items = await screen.findByRole("region", { name: "Items" });
    expect(screen.getByRole("region", { name: "Uber bosses" })).toBeTruthy();
    expect(within(items).getByRole("heading", { level: 3, name: "Items" })).toBeTruthy();
    expect(within(items).getAllByRole("listitem").map((li) => li.textContent)).toEqual([
      "Crushing blow rolls on normal hits.",
      "<b>raw</b> art",
    ]);
    expect(within(items).getByText("normal").tagName).toBe("STRONG");
    expect(document.querySelector(".notes-body img, .notes b, .notes a")).toBeNull();
    expect(screen.queryByText(/####/)).toBeNull();
    expect(document.querySelector(".notes-summary")).toBeNull();
  });

  it("Patch Notes open on the product's bundled art as a banner, never a remote image", async () => {
    const { user } = mount("ready");
    await user.click(within(await loaded()).getByRole("tab", { name: "Patch Notes" }));
    const banner = (await screen.findAllByRole("img")).find((i) => i.classList.contains("notes-banner"));
    expect(banner?.getAttribute("alt")).toMatch(/A ruined cathedral under a full moon/);
    expect(banner?.getAttribute("src")).not.toMatch(/^(https?:)?\/\//);
  });

  it("Patch Notes show the newest release's header image, and the hero art when it fails to load (#179)", async () => {
    const url = "https://github.com/synpoox/pd2r/releases/download/v0.2.0/header.png";
    const { user } = mount("ready", (a) => {
      a.scene.notes = [
        { ...a.scene.notes[0], release_id: "old", release_date: "2026-10-01", header_image: "https://github.com/old.png" },
        { ...a.scene.notes[0], release_id: "new", release_date: "2026-11-04", header_image: url },
      ];
    });
    await user.click(within(await loaded()).getByRole("tab", { name: "Patch Notes" }));
    const banner = () => (screen.getAllByRole("img") as HTMLImageElement[]).find((i) => i.classList.contains("notes-banner"));
    await waitFor(() => expect(banner()?.getAttribute("src")).toBe(url));
    fireEvent.error(banner()!);
    await waitFor(() => expect(banner()?.getAttribute("src")).not.toMatch(/^(https?:)?\/\//));
    expect(banner()?.getAttribute("alt")).toMatch(/A ruined cathedral under a full moon/);
  });

  it("each release: two-line title, summary, divider and tag · date", async () => {
    const { user } = mount("ready", (a) => {
      a.scene.notes = [
        { ...a.scene.notes[0], display_version: "0.2.0-alpha", status: "alpha", release_date: "2026-11-04", notes: "Big patch.\n\n## Items\n- a" },
      ];
    });
    await user.click(within(await loaded()).getByRole("tab", { name: "Patch Notes" }));
    const title = await screen.findByRole("heading", { level: 2 });
    // The status is not repeated (#128): it is the tag, and the title says "Patch 0.2.0 notes".
    expect([...title.children].map((s) => s.textContent)).toEqual(["pd2rX", "Patch 0.2.0 notes"]);
    expect(screen.getByText("Big patch.").className).toBe("notes-summary");
    const meta = document.querySelector(".notes-meta")!;
    expect(meta.querySelector(".k")?.textContent).toBe("Alpha");
    expect(meta.querySelector("time")?.textContent).toBe("4 November 2026");
  });

  it("the table of contents opens with +/−, lists every section and moves to one", async () => {
    const notes = ["## Items", "- a", "## Skills", "- b", "## Uber bosses", "- c"].join("\n");
    const { user } = mount("ready", (a) => {
      a.scene.notes = [{ ...a.scene.notes[0], notes }];
    });
    await user.click(within(await loaded()).getByRole("tab", { name: "Patch Notes" }));
    const toc = await screen.findByRole("navigation", { name: "Table of contents" });
    const toggle = within(toc).getByRole("button", { name: /Table of contents/ });
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(toggle.textContent).toContain("+");
    expect(within(toc).queryByRole("button", { name: "Skills" })).toBeNull();
    // Keyboard only: focus the toggle, Enter opens it, Tab reaches an entry, Enter moves there.
    toggle.focus();
    await user.keyboard("{Enter}");
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(toggle.textContent).toContain("−");
    expect(within(toc).getAllByRole("listitem").map((li) => li.textContent)).toEqual(["Items", "Skills", "Uber bosses"]);
    await user.tab();
    await user.tab();
    expect(focused()?.textContent).toBe("Skills");
    await user.keyboard("{Enter}");
    expect(focused()).toBe(screen.getByRole("heading", { level: 3, name: "Skills" }));
    await user.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
  });

  it("a table-of-contents jump eases the scroll when motion is allowed, and jumps under reduced motion (#231)", async () => {
    const notes = ["## Items", "- a", "## Skills", "- b"].join("\n");
    const { user } = mount("ready", (a) => {
      a.scene.notes = [{ ...a.scene.notes[0], notes }];
    });
    await user.click(within(await loaded()).getByRole("tab", { name: "Patch Notes" }));
    const toc = await screen.findByRole("navigation", { name: "Table of contents" });
    await user.click(within(toc).getByRole("button", { name: /Table of contents/ }));
    const heading = screen.getByRole("heading", { level: 3, name: "Skills" });
    const jump = vi.fn();
    heading.scrollIntoView = jump;
    const entry = within(toc).getByRole("button", { name: "Skills" });
    vi.stubGlobal("matchMedia", (q: string) => ({ matches: q.includes("reduce"), media: q }));
    try {
      await user.click(entry);
      expect(jump).toHaveBeenCalledWith({ block: "start" });
      expect(focused()).toBe(heading);
    } finally {
      vi.unstubAllGlobals();
    }
    // Motion allowed: no instant jump; frames driven by hand move the scroller.
    jump.mockClear();
    vi.stubGlobal("matchMedia", (q: string) => ({ matches: false, media: q }));
    const frames = new Map<number, FrameRequestCallback>();
    let nextId = 1;
    const raf = vi.spyOn(window, "requestAnimationFrame").mockImplementation((cb) => {
      frames.set(nextId, cb);
      return nextId++;
    });
    const caf = vi.spyOn(window, "cancelAnimationFrame").mockImplementation((id) => void frames.delete(id));
    let clock = 1000;
    const nowSpy = vi.spyOn(performance, "now").mockImplementation(() => clock);
    const run = (at: number) => {
      clock = at;
      const pending = [...frames.values()];
      frames.clear();
      for (const cb of pending) cb(at);
    };
    const box = document.documentElement;
    const dims = vi.spyOn(box, "scrollHeight", "get").mockReturnValue(5000);
    const dims2 = vi.spyOn(box, "clientHeight", "get").mockReturnValue(600);
    // scroll-margin-top is CSS, not loaded in jsdom; the end position is top minus whatever it computes to.
    const margin = parseFloat(getComputedStyle(heading).scrollMarginTop) || 0;
    try {
      box.scrollTop = 0;
      let top = 400;
      heading.getBoundingClientRect = () => ({ top }) as DOMRect;
      await user.click(entry);
      expect(jump).not.toHaveBeenCalled();
      expect(frames.size).toBe(1);
      expect(focused()).toBe(heading);
      run(1000);
      expect(box.scrollTop).toBeCloseTo(0, 6);
      run(1150);
      const mid = box.scrollTop;
      expect(mid).toBeGreaterThan(0);
      expect(mid).toBeGreaterThan((400 - margin) * 0.5); // decelerating curve is past linear at the midpoint
      run(1300);
      const end = box.scrollTop;
      expect(end).toBeGreaterThan(mid);
      expect(end).toBeCloseTo(400 - margin, 6);
      expect(frames.size).toBe(0);

      // Wheel mid-ease stops it: no later frame writes scrollTop.
      box.scrollTop = 0;
      clock = 2000;
      await user.click(entry);
      run(2100);
      const before = box.scrollTop;
      fireEvent.wheel(window);
      expect(frames.size).toBe(0);
      box.scrollTop = before + 7;
      run(2200);
      expect(box.scrollTop).toBe(before + 7);

      // A second click mid-ease restarts from the current position with a single loop.
      box.scrollTop = 0;
      clock = 3000;
      await user.click(entry);
      run(3100);
      const at = box.scrollTop;
      top = 400 - at;
      await user.click(entry);
      expect(frames.size).toBe(1);
      run(3100);
      expect(box.scrollTop).toBeCloseTo(at, 6);
      run(3400);
      expect(box.scrollTop).toBeCloseTo(end, 6);
      expect(frames.size).toBe(0);
      expect(caf).toHaveBeenCalled();
    } finally {
      nowSpy.mockRestore();
      dims.mockRestore();
      dims2.mockRestore();
      caf.mockRestore();
      raf.mockRestore();
      vi.unstubAllGlobals();
      box.scrollTop = 0;
    }
  });

  it("the table of contents drops back up before it hides, out of reach meanwhile; reduced motion hides it at once", async () => {
    const notes = ["## Items", "- a", "## Skills", "- b"].join("\n");
    const { user } = mount("ready", (a) => {
      a.scene.notes = [{ ...a.scene.notes[0], notes }];
    });
    await user.click(within(await loaded()).getByRole("tab", { name: "Patch Notes" }));
    const toc = await screen.findByRole("navigation", { name: "Table of contents" });
    const toggle = within(toc).getByRole("button", { name: /Table of contents/ });
    const panel = toc.querySelector<HTMLElement>(".notes-toc-panel")!;
    vi.stubGlobal("matchMedia", (q: string) => ({ matches: false, media: q }));
    try {
      // Closed: not rendered, so nothing to clip.
      expect(panel.hidden).toBe(true);
      await user.click(toggle);
      expect(panel.hidden).toBe(false);
      // Clipped only while it opens; steady open shows the entries' focus rings whole.
      expect(panel.classList.contains("animating")).toBe(true);
      await waitFor(() => expect(panel.classList.contains("animating")).toBe(false));
      expect(panel.hidden).toBe(false);
      await user.click(toggle);
      expect(toggle.getAttribute("aria-expanded")).toBe("false");
      expect(panel.hidden).toBe(false);
      expect(panel.classList.contains("closing")).toBe(true);
      expect(panel.classList.contains("animating")).toBe(true);
      expect(panel.hasAttribute("inert")).toBe(true);
      await waitFor(() => expect(panel.hidden).toBe(true));
      vi.stubGlobal("matchMedia", (q: string) => ({ matches: q.includes("reduce"), media: q }));
      await user.click(toggle);
      await user.click(toggle);
      expect(panel.hidden).toBe(true);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("a section box: its description or quote, a divider, then sub-headings and nested bullets", async () => {
    const notes = [
      "## Large changes",
      "> Large, like this patch's download size.",
      "",
      "### Traits",
      "- Blossom",
      "  - AD/AP: 12/30/50/55% to 12/30/55/65%",
      "- Elderwood",
    ].join("\n");
    const { user } = mount("ready", (a) => {
      a.scene.notes = [{ ...a.scene.notes[0], notes }];
    });
    await user.click(within(await loaded()).getByRole("tab", { name: "Patch Notes" }));
    const section = await screen.findByRole("region", { name: "Large changes" });
    const box = section.querySelector(".notes-box")!;
    expect([...box.children].map((c) => c.tagName)).toEqual(["BLOCKQUOTE", "HR", "H4", "UL"]);
    expect(within(section).getByRole("heading", { level: 4, name: "Traits" })).toBeTruthy();
    const blossom = within(section).getAllByRole("listitem")[0];
    expect(within(blossom).getByRole("list")).toBeTruthy();
    expect(within(blossom).getAllByRole("listitem").map((li) => li.textContent)).toEqual(["AD/AP: 12/30/50/55% to 12/30/55/65%"]);
  });

  it("Patch Notes too long to parse show their start and say they were cut", async () => {
    const { user } = mount("ready", (a) => {
      a.scene.notes = [{ ...a.scene.notes[0], notes: "#### Items\n" + "- line\n".repeat(20_000) }];
    });
    await user.click(within(await loaded()).getByRole("tab", { name: "Patch Notes" }));
    expect(await screen.findByText("These notes are too long to show in full.")).toBeTruthy();
    expect(screen.getByRole("region", { name: "Items" })).toBeTruthy();
  });

  it("the cut notice shows even when the cut notes are one summary paragraph with no sections", async () => {
    const { user } = mount("ready", (a) => {
      a.scene.notes = [{ ...a.scene.notes[0], notes: "word ".repeat(30_000) }];
    });
    await user.click(within(await loaded()).getByRole("tab", { name: "Patch Notes" }));
    expect(await screen.findByText("These notes are too long to show in full.")).toBeTruthy();
    expect(document.querySelector(".notes-summary")).not.toBeNull();
    expect(document.querySelector(".notes-section")).toBeNull();
  });

  it("a null note shows the offline line with Retry", async () => {
    const { api, user } = mount("offline");
    await user.click(within(await loaded()).getByRole("tab", { name: "Patch Notes" }));
    await screen.findByText(/Patch notes for newer releases need a connection/);
    await user.click(screen.getByRole("button", { name: "Retry" }));
    expect(names(api).filter((n) => n === "getReleaseNotes")).toHaveLength(2);
  });

  it("Patch Notes keeps the main action top-left and puts a labelled dot on Overview", async () => {
    const { user } = mount("blocked");
    await user.click(within(await loaded()).getByRole("tab", { name: "Patch Notes" }));
    expect(screen.getByRole("img", { name: "needs attention" }).closest("[role=tab]")!.textContent).toMatch(/Overview/);
    expect(screen.queryByRole("button", { name: "Manage pd2rX" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Check again" })).toBeNull();
    const play = screen.getByRole("button", { name: "Play" });
    expect((play as HTMLButtonElement).disabled).toBe(true);
    expect(document.getElementById(play.getAttribute("aria-describedby")!)!.textContent).toMatch(/Can't play/);
  });

  it("Check again refreshes the catalog, then re-reads state", async () => {
    const { api, user } = mount("blocked");
    await loaded();
    const before = api.calls.length;
    await user.click(screen.getByRole("button", { name: "Check again" }));
    await waitFor(() => expect(names(api).slice(before)).toContain("getProductState"));
    const after = names(api).slice(before);
    expect(after.indexOf("refreshCatalog")).toBeGreaterThanOrEqual(0);
    expect(after.indexOf("refreshCatalog")).toBeLessThan(after.indexOf("getProductState"));
  });

  it("Check again still re-reads state when the catalog refresh fails", async () => {
    const { api, user } = mount("blocked", (a) => {
      a.refreshCatalog = () => Promise.reject(new Error("offline"));
    });
    await loaded();
    const before = api.calls.length;
    await user.click(screen.getByRole("button", { name: "Check again" }));
    await waitFor(() => expect(names(api).slice(before)).toContain("getProductState"));
  });

  it("offers Update, not just a block, when the recommended release supports the D2R build (#249)", async () => {
    const { user } = mount("build-unsupported-update");
    await loaded();
    expect(screen.queryByText(/Can't play/)).toBeNull();
    expect(screen.queryByRole("button", { name: /^Play(?! mode)/ })).toBeNull();
    await user.click(screen.getByRole("button", { name: "Update" }));
    await screen.findByRole("progressbar");
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("the first launch after an update opens Patch Notes once", async () => {
    localStorage.setItem(seenKey("pd2rx"), "pd2r-0.4.1-alpha");
    mount("ready");
    const tabs = await loaded();
    expect(within(tabs).getByRole("tab", { name: "Patch Notes" }).getAttribute("aria-selected")).toBe("true");
    expect(localStorage.getItem(seenKey("pd2rx"))).toBe("pd2r-0.4.2-alpha");
    cleanup();
    mount("ready");
    expect(within(await loaded()).getByRole("tab", { name: /Overview/ }).getAttribute("aria-selected")).toBe("true");
  });

  it("disabled controls explain why next to them", async () => {
    mount("running");
    const playing = await screen.findByRole("button", { name: /Playing/ });
    expect((playing as HTMLButtonElement).disabled).toBe(true);
    expect(document.getElementById(playing.getAttribute("aria-describedby")!)!.textContent).toMatch(/wait until you quit/);
    cleanup();
    mount("blocked");
    const play = await screen.findByRole("button", { name: "Play" });
    expect(document.getElementById(play.getAttribute("aria-describedby")!)!.textContent).toMatch(/isn't supported/);
  });
});

describe("menus and dialogs", () => {
  it("⋯ menu: arrow keys, Esc closes and returns focus to ⋯", async () => {
    const { api, user } = mount("ready");
    await loaded();
    const trigger = screen.getByRole("button", { name: "Manage pd2rX" });
    await user.click(trigger);
    const menu = screen.getByRole("menu");
    expect(within(menu).getAllByRole("menuitem").map((m) => m.textContent)).toEqual([
      "Repair",
      "Clean install…",
      "Open saves folder",
      "Open settings folder",
      "Uninstall…",
    ]);
    expect(focused().textContent).toBe("Repair");
    await user.keyboard("{ArrowDown}{ArrowDown}");
    expect(focused().textContent).toBe("Open saves folder");
    await user.keyboard("{ArrowUp}{ArrowUp}{ArrowUp}");
    expect(focused().textContent).toBe("Uninstall…");
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("menu")).toBeNull();
    expect(focused()).toBe(trigger);
    await user.click(trigger);
    await user.keyboard("{ArrowDown}{ArrowDown}{Enter}");
    expect(api.calls.at(-1)).toEqual({ name: "openFolder", args: ["pd2rx", "saves"] });
    expect(focused()).toBe(trigger);
  });

  it("⋯ menu stays while the game runs: Repair, Clean install… and Uninstall say why they're unavailable", async () => {
    const { api, user } = mount("running");
    await loaded();
    await user.click(screen.getByRole("button", { name: "Manage pd2rX" }));
    const menu = screen.getByRole("menu");
    for (const name of [/^Repair/, /^Clean install…/, /^Uninstall…/]) {
      const item = within(menu).getByRole("menuitem", { name });
      expect(item.getAttribute("aria-disabled")).toBe("true");
      expect(document.getElementById(item.getAttribute("aria-describedby")!)!.textContent).toBe("Quit pd2rX first");
    }
    const before = api.calls.length;
    await user.click(within(menu).getByRole("menuitem", { name: /^Repair/ }));
    expect(api.calls.slice(before).map((c) => c.name)).not.toContain("inspectOperation");
    expect(screen.getByRole("menu")).toBeTruthy();
    await user.click(within(menu).getByRole("menuitem", { name: "Open saves folder" }));
    expect(api.calls.at(-1)).toEqual({ name: "openFolder", args: ["pd2rx", "saves"] });
  });

  it("d2r-choose: radio list from detectGameLocations, chosen by index", async () => {
    const { api, user } = mount("d2r-missing");
    const locate = await screen.findByRole("button", { name: "Locate D2R" });
    await user.click(locate);
    const dialog = await screen.findByRole("dialog", { name: "Choose pd2rX's D2R installation" });
    const radios = await within(dialog).findAllByRole("radio");
    expect(radios).toHaveLength(2);
    expect(within(dialog).getByText(/Battle\.net · build 3\.3\.0 · pd2rX is installed here/)).toBeTruthy();
    await user.click(radios[1]);
    await user.click(within(dialog).getByRole("button", { name: "Use this installation" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(api.calls.find((c) => c.name === "selectGameLocation")!.args).toEqual(["pd2rx", 1]);
    expect(names(api).indexOf("detectGameLocations")).toBeLessThan(names(api).indexOf("selectGameLocation"));
  });

  it("d2r-choose: Browse calls chooseGameLocation and explains a folder without D2R.exe", async () => {
    const { api, user } = mount("d2r-choose", (a) => {
      a.chooseGameLocation = () => Promise.reject({ code: "d2r_not_found", message: "no" });
    });
    const dialog = await screen.findByRole("dialog");
    await user.click(within(dialog).getByRole("button", { name: "Browse for another folder…" }));
    expect((await within(dialog).findByRole("alert")).textContent).toMatch(/doesn't contain D2R\.exe/);
    expect(api.calls.every((c) => c.name !== "selectGameLocation")).toBe(true);
  });

  it("dialogs trap focus, close on Esc and return focus to the opener", async () => {
    const { user } = mount("d2r-missing");
    const locate = await screen.findByRole("button", { name: "Locate D2R" });
    await user.click(locate);
    const dialog = await screen.findByRole("dialog");
    await within(dialog).findAllByRole("radio");
    for (let i = 0; i < 8; i++) {
      await user.tab();
      expect(dialog.contains(focused())).toBe(true);
    }
    await user.tab({ shift: true });
    expect(dialog.contains(focused())).toBe(true);
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(focused()).toBe(locate);
  });

  it("uninstall: Kept and Not touched, then a short result with Open folder actions and no file lists", async () => {
    const { api, user } = mount("uninstall");
    const dialog = await screen.findByRole("dialog", { name: "Uninstall pd2rX?" });
    expect(within(dialog).getByText(/Kept:/)).toBeTruthy();
    expect(within(dialog).getByText(/Diablo II: Resurrected, D2RLoader and other products/)).toBeTruthy();
    expect(within(dialog).getByText("lootfilter/default.filter")).toBeTruthy();
    expect(within(dialog).getByText(/2 changed files move to a\s+backup folder next to the pd2rX folder\./)).toBeTruthy();
    await user.click(within(dialog).getByRole("button", { name: "Uninstall" }));
    const done = await screen.findByRole("dialog", { name: "pd2rX was uninstalled" });
    expect(within(done).getByText("Your saves and settings were kept.")).toBeTruthy();
    expect(within(done).getByText(/1 file stayed in the pd2rX folder: your edited settings and files the launcher didn't install\./)).toBeTruthy();
    expect(within(done).queryByText("lootfilter/my-filter.filter")).toBeNull();
    expect(within(done).queryByRole("list")).toBeNull();
    await user.click(within(done).getByRole("button", { name: "Open saves folder" }));
    expect(api.calls.at(-1)).toEqual({ name: "openFolder", args: ["pd2rx", "saves"] });
    // A file the launcher didn't install is still there, so its folder can be opened.
    await user.click(within(done).getByRole("button", { name: "Open pd2rX folder" }));
    expect(api.calls.at(-1)).toEqual({ name: "openFolder", args: ["pd2rx", "settings"] });
  });

  it("quit while busy: Cancel download and quit waits for the cancel, then quits", async () => {
    const { api, user } = mount("quit-busy", undefined, 50);
    const dialog = await screen.findByRole("dialog", { name: "Quit while pd2rX is downloading?" });
    expect(within(dialog).getByText(/Nothing is installed until a download finishes/)).toBeTruthy();
    await user.click(within(dialog).getByRole("button", { name: "Cancel download and quit" }));
    expect(within(dialog).getByRole("button", { name: "Stopping safely…" })).toBeTruthy();
    await waitFor(() => expect(names(api)).toContain("quitLauncher"));
    expect(names(api).indexOf("cancelOperation")).toBeLessThan(names(api).indexOf("quitLauncher"));
  });

  it("quit while busy: Keep downloading closes the dialog", async () => {
    const { api, user } = mount("quit-busy");
    const dialog = await screen.findByRole("dialog");
    await user.click(within(dialog).getByRole("button", { name: "Keep downloading" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(names(api)).not.toContain("cancelOperation");
  });
});

describe("journey states", () => {
  it("download progress shows %, size, speed and time left from successive events", async () => {
    // Pin the clock so both samples are exactly a second apart, however slow the runner.
    let clock = Date.now();
    const now = vi.spyOn(Date, "now").mockImplementation(() => clock);
    try {
      const { api } = mount("downloading");
      await screen.findByText(/Downloading alpha 0\.4\.2/);
      expect(screen.getByText(/540 MB of 1\.2 GB/)).toBeTruthy();
      expect(screen.getByRole("progressbar").getAttribute("aria-valuenow")).toBe("43");
      clock += 1000;
      await act(async () => {
        api.emitProgress((api.scene.progress ?? [])[1]);
      });
    } finally {
      now.mockRestore();
    }
    expect(screen.getByText(/552 MB of 1\.2 GB · 12 MB\/s · about \d+ s left/)).toBeTruthy();
    await userEvent.setup().click(screen.getByRole("button", { name: "Cancel" }));
    expect(names(api!)).toContain("cancelOperation");
  });

  // issue 307: a finished download's 100% and byte count never stand in for the step after it.
  it("each step after the download shows its own measure, or an indeterminate bar", async () => {
    const { api } = mount("downloading");
    await screen.findByText(/Downloading alpha 0\.4\.2/);
    const at = (phase: ProgressEvent["phase"], over: Partial<ProgressEvent> = {}): ProgressEvent => ({
      product_id: "pd2rx",
      kind: "install",
      phase,
      boundary: null,
      bytes_done: null,
      bytes_total: null,
      files_done: null,
      files_total: null,
      ...over,
    });
    const emit = (e: ProgressEvent) => act(async () => api.emitProgress(e));
    const bar = () => screen.getByRole("progressbar");
    await emit(at("downloading", { bytes_done: 1000, bytes_total: 1000 }));
    expect(bar().getAttribute("aria-valuenow")).toBe("100");

    await emit(at("extracting", { boundary: "download_complete" }));
    expect(screen.getByText("Unpacking alpha 0.4.2")).toBeTruthy();
    expect(screen.queryByText(/100%|of 1000 B/)).toBeNull();
    expect(bar().getAttribute("aria-valuenow")).toBeNull();
    expect(document.querySelector(".fill.indeterminate")).not.toBeNull();
    expect(screen.getByRole("button", { name: "Cancel" })).toBeTruthy();

    await emit(at("extracting", { boundary: "download_complete", bytes_done: 250, bytes_total: 1000 }));
    expect(bar().getAttribute("aria-valuenow")).toBe("25");
    expect(document.querySelector(".fill.indeterminate")).toBeNull();

    await emit(at("verifying", { boundary: "staged", files_done: 3, files_total: 4 }));
    expect(screen.getByText("Checking alpha 0.4.2")).toBeTruthy();
    expect(screen.getByText("Checked 3 of 4 files")).toBeTruthy();

    await emit(at("activating", { boundary: "staged_inventory_verified" }));
    expect(screen.getByText("Backing up current files")).toBeTruthy();
    expect(bar().getAttribute("aria-valuenow")).toBeNull();
    await emit(at("activating", { boundary: "live_moved_to_backup", files_done: 1, files_total: 4 }));
    expect(screen.getByText("Installing files")).toBeTruthy();
    expect(bar().getAttribute("aria-valuenow")).toBe("25");

    await emit(at("verifying", { boundary: "staged_moved_to_live", files_done: 2, files_total: 4 }));
    expect(screen.getByText("Checking installed files")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Cancel safely" })).toBeTruthy();

    await emit(at("cleaning_up", { boundary: "installed_record_committed" }));
    expect(screen.getByText("Finishing up")).toBeTruthy();
    expect((screen.getByRole("button", { name: "Cancel" }) as HTMLButtonElement).disabled).toBe(true);
  });

  // issue 307: a failed step rolling back never reads as installing.
  it("a rollback after a failure says it is restoring the previous files", async () => {
    const { api } = mount("downloading");
    await screen.findByText(/Downloading alpha 0\.4\.2/);
    const at = (phase: ProgressEvent["phase"], boundary: string, files: [number, number] | null): ProgressEvent => ({
      product_id: "pd2rx",
      kind: "install",
      phase,
      boundary,
      bytes_done: null,
      bytes_total: null,
      files_done: files?.[0] ?? null,
      files_total: files?.[1] ?? null,
    });
    await act(async () => api.emitProgress(at("recovering", "rollback_started", [1, 4])));
    expect(screen.getByText("Restoring the previous files")).toBeTruthy();
    expect(screen.queryByText("Installing files")).toBeNull();
    expect((screen.getByRole("button", { name: "Cancel" }) as HTMLButtonElement).disabled).toBe(true);
    await act(async () => api.emitProgress(at("cleaning_up", "rollback_verified", null)));
    expect(screen.getByText("Restoring the previous files")).toBeTruthy();
    expect(screen.queryByText("Finishing up")).toBeNull();
  });

  it("repair shows files checked and to restore", async () => {
    mount("repair");
    expect(await screen.findByText(/Checked 1,478 of 2,341 files · 3 to restore · 1.2 GB to download · saves and edited filters are kept/)).toBeTruthy();
  });

  it("each state shows its main action", async () => {
    const expectations: [string, RegExp][] = [
      ["d2r-missing", /^Locate D2R$/],
      ["loader-missing", /^Get D2RLoader$/],
      ["install", /^Install$/],
      ["ready", /^Play$/],
      ["update", /^Update$/],
      ["startup-failed", /^Try again$/],
      ["offline", /^Play$/],
      ["offline-empty", /^Try again$/],
      ["applying", /^Cancel safely$/],
    ];
    for (const [key, name] of expectations) {
      mount(key);
      expect(await screen.findByRole("button", { name }), key).toBeTruthy();
      cleanup();
      api!.dispose();
    }
  });

  it("cancelling shows the striped bar and a disabled Cancel that says why", async () => {
    mount("cancelling");
    await screen.findByText("Stopping safely…");
    const cancel = screen.getByRole("button", { name: "Cancel" }) as HTMLButtonElement;
    expect(cancel.disabled).toBe(true);
    expect(document.getElementById(cancel.getAttribute("aria-describedby")!)!.textContent).toMatch(/Don't close the launcher/);
    expect(document.querySelector(".fill.striped")).not.toBeNull();
  });

  it("loader-missing names the allowed versions and opens the official page natively", async () => {
    const { api, user } = mount("loader-missing");
    expect(await screen.findByText(/This release allows 1\.3\.1-beta\. Get that version from Nexus Mods \(listed under Old files/)).toBeTruthy();
    await user.click(screen.getByRole("button", { name: "Get D2RLoader" }));
    expect(api!.calls).toContainEqual({ name: "openLoaderDownloadPage", args: ["pd2rx"] });
  });

  it.skipIf(PRODUCTS.length < 2).each([
    ["09-shared-loader", "project-09", "EOD"],
    ["classic-shared-loader", "project-classic", "Classic"],
  ])("%s offers 1.3.1-beta, says where it is, and opens its own product's page", async (key, id, short) => {
    const { api, user } = mount(key);
    expect(await screen.findByText(`${short} needs D2RLoader 1.3.1-beta, but pd2rX needs the 1.4.0-beta in this D2R folder`)).toBeTruthy();
    expect(screen.getByText(/on Nexus Mods it's under Old files/)).toBeTruthy();
    await user.click(screen.getByRole("button", { name: "Get D2RLoader 1.3.1-beta" }));
    expect(api!.calls).toContainEqual({ name: "openLoaderDownloadPage", args: [id] });
  });

  // issue 148: an allowed version whose bytes differ from the pinned official file.
  it("loader-modified names the file and version and offers the official page", async () => {
    const { api, user } = mount("loader-modified");
    expect(await screen.findByText(/D2RLoader\.exe doesn't match the official D2RLoader 1\.3\.1-beta download/)).toBeTruthy();
    expect(screen.queryByText(/doesn't allow it/)).toBeNull();
    await user.click(screen.getByRole("button", { name: "Get D2RLoader" }));
    expect(names(api)).toContain("openLoaderDownloadPage");
  });

  // issue 298: the update's download size shows before Update is clicked.
  it("update shows the download size before it starts", async () => {
    const { api } = mount("update");
    expect(await screen.findByText(/^alpha [\d.]+ available · 1\.2 GB to download$/)).toBeTruthy();
    expect(names(api)).not.toContain("startOperation");
  });

  it("install shows the release and free space needed", async () => {
    mount("install");
    expect(await screen.findByText("alpha 0.4.2 · 1.2 GB to download · 3.6 GB free space needed")).toBeTruthy();
  });

  // issue 126: a product folder the launcher has no record of.
  it("an existing install of the offered release is adopted, not downloaded", async () => {
    const { api, user } = mount("adopt");
    expect(await screen.findByText("alpha 0.4.2 is already in your game folder · Adopt uses it without downloading")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /^Install$/ })).toBeNull();
    await user.click(screen.getByRole("button", { name: "Adopt" }));
    await waitFor(() => expect(names(api)).toContain("startOperation"));
    const start = api.calls.find((c) => c.name === "startOperation")!;
    expect(start.args[0]).toMatchObject({ kind: "adopt" });
  });

  it("an existing install that differs offers Clean install with consent, never a failing Install", async () => {
    const { api, user } = mount("clean-install");
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByText(/doesn't match alpha 0\.4\.2/)).toBeTruthy();
    expect(within(dialog).getByText("lootfilter/default.filter")).toBeTruthy();
    // issue 134: a mandatory-setting conflict is named, not just counted.
    expect(within(dialog).getByText(/Reset to alpha 0\.4\.2's default/)).toBeTruthy();
    expect(within(dialog).getByText("d2rloader/config/d2rloader.toml")).toBeTruthy();
    expect(within(dialog).getByText("d2rcore.save_format.mode")).toBeTruthy();
    expect(within(dialog).getByText("vanilla")).toBeTruthy();
    expect(within(dialog).getByText(/100 other files stay only in the backup/)).toBeTruthy();
    expect(names(api)).not.toContain("startOperation");
    await user.click(within(dialog).getByRole("button", { name: "Not now" }));
    expect(screen.queryByRole("button", { name: /^Install$/ })).toBeNull();
    expect(screen.getByText(/isn't alpha 0\.4\.2/)).toBeTruthy();
    await user.click(screen.getByRole("button", { name: "Clean install…" }));
    await user.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Clean install" }));
    await waitFor(() => expect(names(api)).toContain("startOperation"));
    const start = api.calls.find((c) => c.name === "startOperation")!;
    expect(start.args[0]).toMatchObject({ kind: "clean_install", consent_clean_install: true });
  });

  it("an existing install missing files says Install adds them", async () => {
    mount("install", (a) => {
      a.scene.inspections = { install: { files_added: 1, files_kept: 2340 } };
    });
    expect(await screen.findByText("alpha 0.4.2 · 1 file missing from the pd2rX in your game folder · 1.2 GB to download · 3.6 GB free space needed")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Install" })).toBeTruthy();
  });

  it("offline keeps Play and names the verified release", async () => {
    mount("offline");
    expect(await screen.findByText("Offline · alpha 0.4.1 verified · can't check for updates")).toBeTruthy();
  });
});

describe("dev fixture selection", () => {
  it("an unknown ?fixture= shows an error", () => {
    render(<App search="?fixture=nope" dev />);
    expect(screen.getByRole("alert").textContent).toMatch(/Unknown fixture "nope"/);
  });

  it("← → cycle through the fixtures", async () => {
    const user = userEvent.setup();
    render(<App search="?fixture=ready" dev />);
    expect(screen.getByText(/Fixture: ready/)).toBeTruthy();
    await user.keyboard("{ArrowRight}");
    expect(screen.getByText(/Fixture: update/)).toBeTruthy();
    await user.keyboard("{ArrowLeft}{ArrowLeft}");
    expect(screen.getByText(/Fixture: cancelling/)).toBeTruthy();
  });
});
