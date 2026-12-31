// @vitest-environment jsdom
// #328: Standard / Alpha League from PD2R's one Play button, and the optional global Sign in.
import { act, cleanup, render, renderHook, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { readFileSync } from "node:fs";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ApiContext } from "../api/context";
import { createFixtureApi, FIXTURE_LONG_SEASON, FIXTURE_SEASON, type AccountFixture, type FixtureApi } from "../api/fixtures";
import { Shell } from "../shell/Shell";
import { violations } from "../gate/gate";
import { ToastProvider } from "../ui/Toast";
import type { AlphaLeagueStatus } from "../api/types";
import { useAlphaLeague } from "./AlphaPlay";

let api: FixtureApi | null = null;

function mount(account: AccountFixture, key = "ready", change: (api: FixtureApi) => void = () => {}) {
  api = createFixtureApi(key, { tick: 60_000, account, signInMs: null });
  change(api);
  const user = userEvent.setup();
  render(
    <ApiContext.Provider value={api}>
      <ToastProvider>
        <Shell product="pd2r" />
      </ToastProvider>
    </ApiContext.Provider>,
  );
  return { api, user };
}

const ACCOUNT_CALLS = ["signIn", "cancelSignIn", "signOut", "getAlphaAccess", "playAlpha", "playProduct"];
const accountCalls = (a: FixtureApi) => a.calls.map((c) => c.name).filter((n) => ACCOUNT_CALLS.includes(n));
const play = () => screen.findByRole("button", { name: "Play" });
const toggle = () => screen.findByRole("button", { name: /^Play mode/ });
const blocked = (b: HTMLElement) => b.getAttribute("aria-disabled") === "true";
const sidebar = () => screen.getByRole("navigation", { name: "Launcher" });
/** The active league panel: always there on PD2R with the account service. */
const panel = () => screen.getByRole("region", { name: /^Alpha League/ });
/** Its rows: the public board, the same for everyone. */
const standings = () => within(panel()).queryByRole("list", { name: "Standings" });
/** The public board with both tabs and nothing personal on it. */
function sameBoard() {
  const list = standings();
  expect(list?.textContent).toMatch(/Ashwalker.*Quietbolt.*Moorlight/);
  expect(within(panel()).getAllByRole("tab").map((t) => t.textContent)).toEqual(["Softcore", "Hardcore"]);
  expect(panel().textContent).not.toMatch(/yours|fixture-account|sign in/i);
  expect(panel().querySelector(".mine")).toBeNull();
}

async function choose(user: ReturnType<typeof userEvent.setup>, mode: "Standard" | "Alpha League") {
  await user.click(await toggle());
  await user.click(screen.getByRole("menuitemradio", { name: mode }));
}

beforeEach(() => localStorage.clear());
afterEach(() => {
  cleanup();
  api?.dispose();
  api = null;
  vi.useRealTimers();
});

describe("a build without the account service", () => {
  it("shows the single Play and no Sign in, as before", async () => {
    const { api, user } = mount({ account: "unavailable" });
    await user.click(await play());
    expect(screen.queryByRole("button", { name: /^Play mode/ })).toBeNull();
    expect(within(sidebar()).queryByRole("button", { name: "Sign in" })).toBeNull();
    expect(screen.queryByRole("region", { name: /^Alpha League/ })).toBeNull();
    await waitFor(() => expect(accountCalls(api)).toEqual(["playProduct"]));
  });
});

describe("a build with account sign-in and no League season (#437)", () => {
  it.each(["ready", "offline", "update", "install", "running"])("%s: sign-in, but no League control, wording or request, signed in or out", async (scene) => {
    for (const state of ["signed_out", "signed_in_named"] as const) {
      const { api, user } = mount({ account: state }, scene);
      await user.click(await screen.findByRole("button", { name: state === "signed_out" ? "Account" : "Ember Wanderer" }));
      expect(screen.getByRole("menuitem", { name: state === "signed_out" ? "Sign in" : "Sign out" })).toBeTruthy();
      await screen.findByRole("heading", { level: 1 });
      await waitFor(() => expect(api.calls.map((c) => c.name)).toContain("getAlphaLeagueStatus"));
      expect(screen.queryByRole("button", { name: /^Play mode/ })).toBeNull();
      expect(document.querySelector(".play-stack, .bottom.alpha")).toBeNull();
      expect(document.body.textContent).not.toMatch(/league|season|invite/i);
      expect(accountCalls(api)).toEqual([]);
      cleanup();
      api.dispose();
    }
  });

  it("Play starts Standard and never asks for League access", async () => {
    const { api, user } = mount({ account: "signed_in" });
    await user.click(await play());
    await waitFor(() => expect(accountCalls(api)).toEqual(["playProduct"]));
  });

  it("says what signing in is for on every product, naming PD2R only", async () => {
    const { user } = mount({ account: "signed_out" });
    for (const product of [null, "Era of Destruction", "Resurrected Classic"]) {
      if (product) await user.click(within(sidebar()).getByRole("button", { name: product }));
      await user.click(await screen.findByRole("button", { name: "Account" }));
      const card = document.getElementById(screen.getByRole("menu").getAttribute("aria-labelledby")!)!;
      expect(card.textContent).toBe("Not signed inOptional. Sign in to show your account's looks in PD2R Standard.");
      await user.keyboard("{Escape}");
    }
  });
});

describe("the Play mode", () => {
  it("defaults to Standard, and choosing a mode by keyboard never launches, checks access or prompts", async () => {
    const { api, user } = mount({ account: "signed_out", league: "none" });
    const t = await toggle();
    expect(t.getAttribute("aria-label")).toBe("Play mode: Standard");
    t.focus();
    await user.keyboard("{ArrowDown}");
    const items = screen.getAllByRole("menuitemradio");
    expect(items.map((i) => [i.textContent, i.getAttribute("aria-checked")])).toEqual([
      ["Standard", "true"],
      ["Alpha League", "false"],
    ]);
    expect(document.activeElement).toBe(items[0]);
    await user.keyboard("{ArrowDown}{Enter}");
    expect((await toggle()).getAttribute("aria-label")).toBe("Play mode: Alpha League");
    expect(document.activeElement).toBe(await toggle());
    // Escape closes without choosing.
    await user.keyboard("{ArrowDown}{Escape}");
    expect(screen.queryByRole("menu")).toBeNull();
    expect(accountCalls(api)).toEqual([]);
    expect(screen.getByText(/Alpha League · sign in to play/)).toBeTruthy();
  });

  it("shows the current mode in full above Play, with a chevron, open or closed, as wide as Play", async () => {
    const { api, user } = mount({ account: "signed_out", league: "none" });
    const t = await toggle();
    const stack = t.closest(".play-stack")!;
    // The selector comes first (above), then the one red Play; ⋯ stays beside Play.
    expect([...stack.querySelectorAll("button")].map((b) => b.getAttribute("aria-label") ?? b.textContent)).toEqual(["Play mode: Standard", "Play"]);
    expect(t.className).toMatch(/\bghost\b/);
    expect(t.className).not.toMatch(/\bprimary\b/);
    expect(stack.nextElementSibling?.querySelector("button")?.getAttribute("aria-label")).toBe("Manage PD2R");
    expect(t.textContent).toBe("Standard▾");
    await user.click(t);
    expect((await toggle()).textContent).toBe("Standard▾");
    await user.click(screen.getByRole("menuitemradio", { name: "Alpha League" }));
    expect((await toggle()).textContent).toBe("Alpha League▾");
    // By keyboard: Enter opens, arrows move, Enter chooses; the visible text follows.
    (await toggle()).focus();
    await user.keyboard("{Enter}");
    expect(document.activeElement?.textContent).toBe("Alpha League");
    await user.keyboard("{ArrowUp}{Enter}");
    expect((await toggle()).textContent).toBe("Standard▾");
    expect(document.activeElement).toBe(await toggle());
    expect(accountCalls(api)).toEqual([]);
    // Same width in both modes: it stretches to Play, never truncates, and only Play is red.
    const css = readFileSync("src/product/product.css", "utf8");
    expect(css).toMatch(/\.play-stack > \.menu-wrap \{\s*position: absolute;\s*left: 0;\s*right: 0;\s*bottom: calc\(100% \+ 6px\);/);
    expect(css).toMatch(/\.btn\.wide\.mode-select \{\s*width: 100%;\s*min-height: 34px;/);
    expect(css).toMatch(/\.mode-select > span \{[^}]*white-space: nowrap;/);
  });

  it("a pointer choice refocuses the selector without a ring; the keyboard keeps a subdued one", async () => {
    const { user } = mount({ account: "signed_out", league: "none" });
    const focus = vi.spyOn(HTMLElement.prototype, "focus");
    const ringFor = () => focus.mock.calls.at(-1)?.[0];
    await choose(user, "Alpha League");
    expect(document.activeElement).toBe(await toggle());
    expect(ringFor()).toEqual({ focusVisible: false });
    await user.keyboard("{Enter}{ArrowUp}{Enter}");
    expect(document.activeElement).toBe(await toggle());
    expect(ringFor()).toEqual({ focusVisible: true });
    await user.keyboard("{Enter}{Escape}");
    expect(ringFor()).toEqual({ focusVisible: true });
    focus.mockRestore();
    // 2px and muted, not the 3px white ring, and only on :focus-visible.
    const css = readFileSync("src/product/product.css", "utf8");
    expect(css).toMatch(/\.btn\.mode-select:focus-visible,\s*\.mode-menu \[role="menuitemradio"\]:focus-visible \{\s*outline: 2px solid var\(--muted\);/);
    expect(css).not.toMatch(/\.mode-select:focus[^-]/);
  });

  it("the news column scrolls instead of growing under the tabs at 1024x640", () => {
    const css = readFileSync("src/product/product.css", "utf8");
    expect(css).toMatch(/\.side \{[^}]*max-height: calc\(100vh - 130px\);\s*overflow-y: auto;/);
    expect(css).toMatch(/@media \(max-height: 760px\) \{[^@]*\.side \.feed-summary \{\s*display: none;/);
  });

  it("keeps the compact mode selector above Play on Patch Notes", async () => {
    const { api, user } = mount({ account: "signed_out", league: "none" });
    await user.click(await screen.findByRole("tab", { name: "Patch Notes" }));
    const stack = (await toggle()).closest(".topact .play-stack")!;
    expect(stack.querySelector(".mode-select")?.textContent).toContain("Standard");
    expect(stack.querySelector(".primary")).toBe(await play());
    await choose(user, "Alpha League");
    expect((await toggle()).textContent).toContain("Alpha League");
    expect(accountCalls(api)).toEqual([]);
  });

  it("#347, #384: Alpha League alone shows the shortened plugin approval hint under Play and Update, inline, with D2RLoader's button names", async () => {
    const { api, user } = mount({ account: "signed_in", league: "committed" });
    const hint = () => document.querySelector(".alpha-hint");
    await toggle();
    expect(hint()).toBeNull();
    await choose(user, "Alpha League");
    const h = hint()!;
    expect(h.textContent).toBe("If prompted, choose Allow, not Always allow this mod.");
    expect([...h.querySelectorAll("b")].map((b) => b.textContent)).toEqual(["Allow", "Always allow this mod"]);
    // Inline in the action row after Play and its status line: no dialog, no notice, nothing launched.
    const act = h.parentElement!;
    expect(act.classList.contains("act")).toBe(true);
    expect(act.firstElementChild?.contains(await play())).toBe(true);
    expect(act.lastElementChild).toBe(h);
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(h.closest(".notice")).toBeNull();
    expect(accountCalls(api)).toEqual([]);
    // Its own full-width row under Play, quiet; not repeated in the compact Patch Notes row.
    const css = readFileSync("src/product/product.css", "utf8");
    expect(css).toMatch(/\.act > \.alpha-hint \{\s*flex: 1 0 100%;\s*margin: -6px 0 0;\s*font-size: 12px;[^}]*color: var\(--muted\);/);
    await user.click(await screen.findByRole("tab", { name: "Patch Notes" }));
    await toggle();
    expect(hint()).toBeNull();
    await user.click(await screen.findByRole("tab", { name: "Overview" }));
    await choose(user, "Standard");
    expect(hint()).toBeNull();
  });

  it("#384: Alpha League update state shows the same shortened plugin approval hint", async () => {
    const { user } = mount({ account: "signed_in", league: "committed" }, "update");
    await toggle();
    expect(document.querySelector(".alpha-hint")).toBeNull();
    await choose(user, "Alpha League");
    const h = document.querySelector(".alpha-hint")!;
    expect(h.textContent).toBe("If prompted, choose Allow, not Always allow this mod.");
    expect([...h.querySelectorAll("b")].map((b) => b.textContent)).toEqual(["Allow", "Always allow this mod"]);
  });

  it("#384: Alpha League uses the installed/active release version dynamically (matching Standard) and keeps offline wording", async () => {
    const { user } = mount({ account: "signed_in", league: "committed" }, "offline");
    const standardLine = await screen.findByText(/^Offline · alpha 0\.4\.1/);
    const standardText = standardLine.textContent;
    const standardDot = standardLine.querySelector(".dot")?.className;
    expect(standardText).toBe("Offline · alpha 0.4.1 verified · can't check for updates");
    expect(standardText).not.toContain("pd2r-0.4.1-alpha");

    await choose(user, "Alpha League");
    expect(screen.queryByText(/progress uploaded/)).toBeNull();
    const alphaOffline = screen.getByText(/^Offline · /);
    expect(alphaOffline.textContent).toBe(standardText);
    expect(alphaOffline.querySelector(".dot")?.className).toBe(standardDot);
  });

  it("#364: Standard and Alpha League, hint or notice, Ready or Update, share one fixed Play row", async () => {
    const { user } = mount({ account: "signed_out", league: "committed" });
    // The row's size and the bottom margin never depend on the mode or the hint (jsdom has no layout: check the hooks).
    const shape = () => {
      const stack = document.querySelector(".action-col .act > .play-stack")!;
      const act = stack.parentElement!;
      return {
        bottom: act.closest(".bottom")!.className,
        stack: stack.firstElementChild!.className.includes("menu-wrap"),
        primary: stack.querySelector(":scope > .btn.primary")!.textContent,
        hint: !!act.querySelector(":scope > .alpha-hint"),
      };
    };
    await toggle();
    expect(shape()).toEqual({ bottom: "bottom alpha", stack: true, primary: "Play", hint: false });
    await choose(user, "Alpha League");
    expect(shape()).toEqual({ bottom: "bottom alpha", stack: true, primary: "Play", hint: true });
    await user.click(await play());
    await screen.findByText(/Alpha League needs a Project account/);
    expect(shape()).toEqual({ bottom: "bottom alpha", stack: true, primary: "Play", hint: false });
    const css = readFileSync("src/product/product.css", "utf8");
    expect(css).toMatch(/\.bottom\.alpha \{\s*bottom: 16px;\s*\}/);
    expect(css).not.toMatch(/\.bottom:has\(\.alpha-hint\)/);
    // Room for Play plus two hint lines, whatever is shown; 12px between the selector and Play.
    expect(css).toMatch(/\.action-col \.act:has\(> \.play-stack\) \{\s*padding-top: 46px;\s*min-height: 144px;\s*align-content: flex-start;/);
    expect(css).toMatch(/\.action-col \.play-stack > \.menu-wrap \{\s*bottom: calc\(100% \+ 12px\);/);
    // Narrower windows reserve the wrapped status line, hint or ⋯ row; short ones keep the hero copy clear of notices.
    expect(css).toMatch(/@media \(max-width: 1279px\) \{\s*\.action-col \.act:has\(> \.play-stack\) \{\s*min-height: 178px;/);
    expect(css).toMatch(/@media \(max-width: 1279px\) and \(max-height: 760px\) \{\s*\.tabpanel:has\(\.bottom\.alpha\) \.copy \{\s*top: 170px;\s*translate: none;\s*\}\s*\.tabpanel:has\(\.bottom\.alpha\) \.copy \.description \{\s*display: none;/);
    // Standard's ghost Play x.y no longer narrows Update under the selector.
    expect(css).toMatch(/\.act:has\(> \.btn\.ghost\) > \.btn\.primary \{\s*min-width: 200px;/);
    expect(css).not.toMatch(/\.act:has\(> \.btn\.ghost\) \.play-stack > \.btn\.primary/);
  });

  it("#364: Update keeps the same row in Standard and Alpha League", async () => {
    mount({ account: "signed_in", league: "committed" }, "update");
    await toggle();
    const update = async () => (await screen.findAllByRole("button", { name: "Update" })).find((b) => b.closest(".action-col"))!;
    expect((await update()).parentElement!.classList.contains("play-stack")).toBe(true);
    expect(document.querySelector(".bottom")!.className).toBe("bottom alpha");
    expect(document.querySelector(".action-col .act > .btn.ghost")?.textContent).toMatch(/^Play /);
  });

  it("#364: without the account service the page keeps its old bottom margin and no Play row", async () => {
    mount({ account: "unavailable" });
    await play();
    expect(document.querySelector(".bottom")!.className).toBe("bottom");
    expect(document.querySelector(".play-stack")).toBeNull();
  });

  it("Standard plays account-free, whatever the account says", async () => {
    const { api, user } = mount({ account: "signed_out", access: "unavailable", league: "pending" });
    await choose(user, "Alpha League");
    await choose(user, "Standard");
    await user.click(await play());
    await waitFor(() => expect(accountCalls(api)).toEqual(["playProduct"]));
  });

  it("#437: a failed status read never drops Alpha League to Standard, and a page opened again has it at once", async () => {
    const changed = new Set<() => void>();
    const { api, user } = mount({ account: "signed_in", league: "committed" }, "ready", (a) => {
      a.onStateChanged = (h) => (changed.add(h), Promise.resolve(() => void changed.delete(h)));
    });
    await choose(user, "Alpha League");
    api.getAlphaLeagueStatus = vi.fn(() => Promise.reject({ code: "internal", message: "no answer" }));
    await act(async () => changed.forEach((h) => h()));
    expect(api.getAlphaLeagueStatus).toHaveBeenCalled();
    expect((await toggle()).textContent).toContain("Alpha League");
    await user.click(within(sidebar()).getByRole("button", { name: "Era of Destruction" }));
    await user.click(within(sidebar()).getByRole("button", { name: "Project Diablo 2: Resurrected" }));
    expect(screen.getByRole("button", { name: /^Play mode/ })).toBeTruthy();
  });
});

describe("Alpha League Play", () => {
  it("signed out: asks for a sign-in, never the role, and never falls back to Standard", async () => {
    const { api, user } = mount({ account: "signed_out", league: "none" });
    await choose(user, "Alpha League");
    await user.click(await play());
    const notice = await screen.findByText(/Alpha League needs a Project account/);
    expect(accountCalls(api)).toEqual([]);
    sameBoard();
    await user.click(within(notice.closest(".notice") as HTMLElement).getByRole("button", { name: "Sign in" }));
    await user.click(await screen.findByRole("button", { name: /^Signing in…/ }));
    expect(await screen.findByText("Finish in browser")).toBeTruthy();
    api.finishSignIn(true);
    expect(await screen.findByRole("button", { name: "Signed in" })).toBeTruthy();
    await waitFor(() => expect(screen.queryByText(/Alpha League needs a Project account/)).toBeNull());
    expect(accountCalls(api)).toEqual(["signIn"]);
  });

  it("eligible: hides committed upload status, reuses Standard's ready/patch line, and launches Alpha with standings", async () => {
    const { api, user } = mount({ account: "signed_in", league: "committed" });
    const standardLine = await screen.findByText("Ready · alpha 0.4.2 (latest)");
    const standardText = standardLine.textContent;
    const standardDot = standardLine.querySelector(".dot")?.className;
    expect(standardText).not.toContain("pd2r-0.4.2-alpha");

    await choose(user, "Alpha League");
    expect(screen.queryByText(/progress uploaded/)).toBeNull();
    const alphaReady = screen.getByText(/^Ready · /);
    expect(alphaReady.textContent).toBe(standardText);
    expect(alphaReady.className).toBe("ready-line");
    expect(alphaReady.querySelector(".dot")?.className).toBe(standardDot);
    const standings = panel();
    expect(within(standings).getByText(/Provisional · not official/)).toBeTruthy();
    expect(within(standings).queryByText("Fallen")).toBeNull();
    within(standings).getByRole("tab", { name: "Softcore" }).focus();
    await user.keyboard("{ArrowRight}");
    expect(within(standings).getByRole("tab", { name: "Hardcore" }).getAttribute("aria-selected")).toBe("true");
    expect(within(standings).getByText("Fallen").closest("li")!.textContent).toMatch(/Thornreach/);
    await user.click(await play());
    await waitFor(() => expect(accountCalls(api)).toEqual(["getAlphaAccess", "playAlpha"]));
  });

  it("role removed: refuses Alpha and says pending progress is kept", async () => {
    const { api, user } = mount({ account: "signed_in", access: "not_eligible", league: "pending" });
    await choose(user, "Alpha League");
    expect(screen.getByText(/progress saved on this PC · uploads automatically/)).toBeTruthy();
    sameBoard();
    await user.click(await play());
    expect(await screen.findByText(/doesn't have Alpha League access/)).toBeTruthy();
    expect(screen.getByText(/progress on this PC is kept/)).toBeTruthy();
    expect(accountCalls(api)).toEqual(["getAlphaAccess"]);
  });

  it("outage: waits the default delay with no retry hint, then Play retries", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const { api } = mount({ account: "signed_in", access: "unavailable", league: "none" });
    const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
    await choose(user, "Alpha League");
    await user.click(await play());
    expect(await screen.findByText(/can't be reached/)).toBeTruthy();
    expect(screen.getByText(/Try again in 30 s/)).toBeTruthy();
    expect(document.querySelector(".alpha-hint")).toBeNull();
    // A role-service outage leaves the public board alone.
    sameBoard();
    expect(blocked(await play())).toBe(true);
    await user.click(await play());
    expect(accountCalls(api)).toEqual(["getAlphaAccess"]);
    for (let i = 0; i < 30; i++) await act(() => vi.advanceTimersByTime(1000));
    expect(blocked(await play())).toBe(false);
    expect(screen.getByText(/Choose Play to try again/)).toBeTruthy();
    api.setAccess("eligible");
    await user.click(await play());
    await waitFor(() => expect(accountCalls(api)).toEqual(["getAlphaAccess", "getAlphaAccess", "playAlpha"]));
  });

  it("a conflict keeps both copies and says so", async () => {
    mount({ account: "signed_in", league: "kept_local" });
    const user = userEvent.setup();
    await choose(user, "Alpha League");
    expect(screen.getByText(/Both are kept/)).toBeTruthy();
    expect(screen.getByText(/your progress is kept on this PC/)).toBeTruthy();
  });

  it("#425: a refused upload says what happened, and blames a difference only for a conflict", async () => {
    for (const [reason, text] of [
      ["access_lost", /didn't have Alpha League access\. It's kept on this PC/],
      ["rejected", /didn't accept an Alpha save from this PC\. It's kept on this PC/],
      ["season_closed", /season had ended or was frozen\. It's kept on this PC/],
      [null, /Some Alpha progress on this PC may not have been uploaded/],
    ] as const) {
      const { api, user } = mount({ account: "signed_in", league: "kept_local" }, "ready", (a) => {
        const status = a.getAlphaLeagueStatus;
        a.getAlphaLeagueStatus = async () => ({ ...(await status()), sync: { state: "kept_local", reason } }) as AlphaLeagueStatus;
      });
      await choose(user, "Alpha League");
      expect((await screen.findByText(text)).textContent).not.toMatch(/differs|last/);
      cleanup();
      api.dispose();
    }
  });

  it.each([
    ["not_eligible", "pending", true],
    ["unavailable", "pending", true],
    ["not_eligible", "kept_local", false],
    ["unavailable", "kept_local", false],
  ] as const)("#425: refused Play (%s) with %s progress promises an upload only while one waits", async (access, league, uploads) => {
    const { user } = mount({ account: "signed_in", access, league });
    await choose(user, "Alpha League");
    await user.click(await play());
    const notice = (await screen.findByText(/doesn't have Alpha League access|can't be reached/)).parentElement!;
    expect(notice.textContent).toMatch(/progress on this PC is kept/);
    expect(/uploads once you can play again/.test(notice.textContent!)).toBe(uploads);
  });

  it.each([
    ["ready", "Play"],
    ["update", "Update"],
  ])("#425: a closed season stops %s's %s with its own notice, never the outage or a retry hint", async (scene, name) => {
    const { api, user } = mount({ account: "signed_in", league: "pending" }, scene);
    const closed = () => Promise.reject({ code: "alpha_season_closed", message: "frozen" });
    Object.assign(api, { playAlpha: closed, updateAlpha: closed });
    await choose(user, "Alpha League");
    await user.click(await screen.findByRole("button", { name }));
    const notice = (await screen.findByText(/season has ended or is frozen/)).parentElement;
    expect(notice?.textContent).toMatch(/progress on this PC is kept\./);
    expect(document.body.textContent).not.toMatch(/can't be reached|can't be played yet|to try again|to retry/);
  });

  it("#361: Loader settings refusals use verified UI steps or concise file steps without suggesting Repair or Clean install", async () => {
    const cases: [string, RegExp, RegExp?][] = [
      ["enable_console", /General → Modding Tools.*turn off Enable Developer Console/, /toml|enable_console =/i],
      ["allow_mod_extensions", /General → Advanced.*turn on Allow mod extensions/, /toml|allow_mod_extensions =/i],
      ["launch_arguments_debug", /launch_arguments includes a debug option/],
      ["ask_before_mod_extensions", /ask_before_mod_extensions is turned off/],
      ["trusted_mods", /trusted_mods includes a wildcard/],
      ["config_malformed", /isn't valid TOML/],
      ["config_missing", /d2rloader\/config\/d2rloader\.toml is missing/],
    ];
    for (const [reason, pattern, forbidden] of cases) {
      const { api, user } = mount({ account: "signed_in", league: "committed" });
      api.playAlpha = () =>
        Promise.reject({
          code: "alpha_loader_settings",
          message: `${reason}: Alpha League refused: C:\\secret\\path`,
        });
      await choose(user, "Alpha League");
      await user.click(await play());
      const toast = await screen.findByText(pattern);
      expect(toast.textContent).not.toMatch(/Repair|Clean install|aren't the ones|secret/i);
      if (forbidden) expect(toast.textContent).not.toMatch(forbidden);
      cleanup();
      api.dispose();
    }
  });

  it.each([
    ["inventory_mismatch", 'GlobalExtensions(["plugins/secret.dll"])', /global D2RLoader plugins or patches.*Close any apps/],
    ["recovery_required", 'HeldExtensions("could not set aside plugins/secret.dll: os error 32")', /set aside.*locked.*Close the game/],
    ["recovery_required", 'HeldExtensions("could not put back secret.dll: os error 32")', /restore.*locked.*Close the game/],
    ["recovery_required", 'HeldExtensions("d2rloader/pd2r-league-held/plugins/secret.dll already exists; both files are kept")', /same name.*Both files were kept.*backup folder/],
    ["recovery_required", 'HeldExtensions("patches/secret.json exists both in its folder and in d2rloader/pd2r-league-held; both files are kept")', /same name.*Both files were kept.*backup folder/],
    ["recovery_required", 'HeldExtensions("d2rloader/pd2r-league-held/plugins/secret.dll changed")', /missing or changed files/],
  ] as const)("#356: offers safe steps for %s %s", async (code, reason, guidance) => {
    const { api, user } = mount({ account: "signed_in", league: "committed" });
    api.playAlpha = () => Promise.reject({ code, message: `Alpha League refused: ${reason}` });
    await choose(user, "Alpha League");
    await user.click(await play());
    const toast = await screen.findByText(guidance);
    expect(toast.textContent).toMatch(/try Play again/);
    expect(toast.textContent).not.toMatch(/Repair|Clean install|secret|os error/i);
  });

  it("#361: genuine install mismatch on Alpha Play still recommends Repair or Clean install", async () => {
    const { api, user } = mount({ account: "signed_in", league: "committed" });
    api.playAlpha = () =>
      Promise.reject({
        code: "inventory_mismatch",
        message: 'Alpha League refused: MissingFile("d2rloader/patches/fix.json")',
      });
    await choose(user, "Alpha League");
    await user.click(await play());
    const toast = await screen.findByText(/aren't the ones the launcher installed/);
    expect(toast.textContent).toMatch(/Repair or Clean install/);
    expect(toast.textContent).not.toContain("MissingFile");
  });
});

describe("who sees Alpha League data", () => {
  it("a refused role check after Play keeps the same board and only the owner's pending notice", async () => {
    const { api, user } = mount({ account: "signed_in", league: "pending" });
    await choose(user, "Alpha League");
    sameBoard();
    api.setAccess("not_eligible");
    await user.click(await play());
    expect(await screen.findByText(/doesn't have Alpha League access/)).toBeTruthy();
    sameBoard();
    expect(screen.getByText(/progress on this PC is kept/)).toBeTruthy();
  });

  it("sign-out keeps the board but hides cached progress", async () => {
    const { user } = mount({ account: "signed_in", league: "committed" });
    await choose(user, "Alpha League");
    sameBoard();
    await user.click(await screen.findByRole("button", { name: "Signed in" }));
    await user.click(screen.getByRole("menuitem", { name: "Sign out" }));
    await screen.findByRole("button", { name: "Account" });
    sameBoard();
    expect(screen.queryByText(/progress uploaded/)).toBeNull();
    expect(screen.getByText(/Alpha League · sign in to play/)).toBeTruthy();
  });

  it("an older status read that answers late never replaces the newer one", async () => {
    const a = createFixtureApi("ready", { tick: 60_000, account: { account: "signed_in" }, signInMs: null });
    const answers: ((s: AlphaLeagueStatus) => void)[] = [];
    a.getAlphaLeagueStatus = () => new Promise((resolve) => answers.push(resolve));
    let changed!: () => void;
    a.onStateChanged = (h) => ((changed = h), Promise.resolve(() => {}));
    const { result } = renderHook(() => useAlphaLeague(true), {
      wrapper: ({ children }) => <ApiContext.Provider value={a}>{children}</ApiContext.Provider>,
    });
    act(() => changed());
    expect(answers).toHaveLength(2);
    const at = (season: string) => ({ state: "available", season }) as AlphaLeagueStatus;
    await act(async () => answers[1](at("newer")));
    await act(async () => answers[0](at("older")));
    expect(result.current[0]).toEqual(at("newer"));
  });

  it("another account's cached progress stays hidden; the board does not", async () => {
    const { user } = mount({ account: "signed_in", league: "pending", cache: "other" });
    await choose(user, "Alpha League");
    sameBoard();
    expect(screen.queryByText(/progress saved on this PC/)).toBeNull();
    expect(screen.queryByText(/progress uploaded/)).toBeNull();
    expect(screen.getByText("Ready · alpha 0.4.2 (latest)")).toBeTruthy();
  });

  it("an expired eligibility keeps the board and the owner's pending notice", async () => {
    const { user } = mount({ account: "signed_in", league: "pending", cache: "expired" });
    await choose(user, "Alpha League");
    sameBoard();
    expect(screen.getByText(/progress saved on this PC · uploads automatically/)).toBeTruthy();
  });

  it("a lost session refreshes the shared account and asks for a sign-in; the board stays", async () => {
    const { api, user } = mount({ account: "signed_in", league: "committed" });
    await choose(user, "Alpha League");
    expect(await screen.findByRole("button", { name: "Signed in" })).toBeTruthy();
    api.loseSession();
    await user.click(await play());
    expect(await screen.findByText(/Alpha League needs a Project account/)).toBeTruthy();
    expect(await screen.findByRole("button", { name: "Account" })).toBeTruthy();
    sameBoard();
    expect(accountCalls(api)).toEqual(["getAlphaAccess"]);
  });

  it("Standard and Alpha League show the same board below the news, without calling the account", async () => {
    const { api, user } = mount({ account: "signed_out", league: "committed" });
    await waitFor(() => expect(standings()).toBeTruthy());
    expect((await toggle()).getAttribute("aria-label")).toBe("Play mode: Standard");
    expect(within(panel()).getByRole("heading").textContent).toBe("Alpha League");
    expect(panel().innerHTML).not.toContain(FIXTURE_SEASON);
    const side = panel().closest(".side")!;
    const news = await waitFor(() => side.querySelector<HTMLElement>(".feed-item")!);
    // News first, then the league.
    expect(news.compareDocumentPosition(panel()) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    const before = panel().innerHTML;
    await choose(user, "Alpha League");
    expect(panel().innerHTML).toBe(before);
    await choose(user, "Standard");
    sameBoard();
    expect(accountCalls(api)).toEqual([]);
  });

  it("the board is the same for every account state", async () => {
    const fixtures: AccountFixture[] = [
      { account: "signed_out", league: "none" },
      { account: "signed_in", league: "committed" },
      { account: "signed_in", access: "not_eligible", league: "committed" },
      { account: "signed_in", access: "unavailable", league: "committed" },
      { account: "signed_in", league: "committed", cache: "expired" },
      { account: "signed_in", league: "committed", cache: "other" },
    ];
    const boards = [];
    for (const fixture of fixtures) {
      const { api } = mount(fixture);
      await waitFor(() => expect(standings()).toBeTruthy());
      sameBoard();
      boards.push(panel().textContent);
      cleanup();
      api.dispose();
    }
    expect(new Set(boards).size).toBe(1);
  });

  it("no board, an old or unknown season's board: one neutral line, never a sign-in ask", async () => {
    const cases: [AccountFixture, RegExp][] = [
      [{ account: "signed_out", league: "committed", board: "none" }, /No current Alpha League standings/],
      [{ account: "signed_out", league: "committed", board: "old" }, /No current Alpha League standings/],
      [{ account: "signed_out", league: "committed", board: "unknown" }, /No current Alpha League standings/],
      [{ account: "signed_out", league: "committed", board: "empty" }, /No characters yet/],
    ];
    for (const [fixture, text] of cases) {
      const { api } = mount(fixture);
      expect(await within(await screen.findByRole("region", { name: /^Alpha League/ })).findByText(text)).toBeTruthy();
      expect(standings()).toBeNull();
      if (fixture.board !== "empty") expect(within(panel()).queryByRole("tab")).toBeNull();
      expect(panel().textContent).not.toMatch(/sign in|invite|alpha-\d|fixture-account/i);
      expect(within(panel()).getByRole("heading").textContent).toBe("Alpha League");
      expect(accountCalls(api)).toEqual([]);
      cleanup();
      api.dispose();
    }
  });

  it("the season id never shows, in text or on hover, even a long one", async () => {
    mount({ account: "signed_out", league: "committed", board: "long" });
    await waitFor(() => expect(standings()).toBeTruthy());
    const h = within(panel()).getByRole("heading");
    expect(h.textContent).toBe("Alpha League");
    expect(h.hasAttribute("title")).toBe(false);
    expect(panel().innerHTML).not.toContain(FIXTURE_LONG_SEASON);
    expect(panel().innerHTML).not.toContain(FIXTURE_SEASON);
    expect(panel().querySelector("[title]")).toBeNull();
    const css = readFileSync("src/product/product.css", "utf8");
    expect(css).toMatch(/\.standings-head h2 \{\s*max-width: 100%;\s*overflow: hidden;\s*text-overflow: ellipsis;\s*white-space: nowrap;/);
  });
});

describe("the global Sign in", () => {
  it("sits in the top-right menu above Settings on every product", async () => {
    const { user } = mount({ account: "signed_out" });
    const trigger = await screen.findByRole("button", { name: "Account" });
    expect(within(sidebar()).queryByRole("button", { name: /^Sign (in|out)/ })).toBeNull();
    expect(within(sidebar()).queryByRole("button", { name: /^Settings/ })).toBeNull();
    await user.click(trigger);
    expect(within(screen.getByRole("menu")).getAllByRole("menuitem").map((m) => m.textContent?.trim())).toEqual([
      "Sign in",
      "Settings",
    ]);
    await user.keyboard("{Escape}");
    await user.click(screen.getByRole("button", { name: "Era of Destruction" }));
    expect(screen.getByRole("button", { name: "Account" })).toBeTruthy();
    // The league panel is PD2R's only.
    expect(screen.queryByRole("region", { name: /^Alpha League/ })).toBeNull();
    const css = readFileSync("src/shell/shell.css", "utf8");
    expect(css).toMatch(/\.launcher-header \{\s*position: absolute;\s*z-index: 4;\s*top: var\(--titlebar-height\);/);
  });

  it("cancel while waiting for the browser: aria-disabled while cancelling, no error, and a late answer does not sign in", async () => {
    const { api, user } = mount({ account: "signed_out" });
    let finishCancel!: () => void;
    const realCancel = api.cancelSignIn.bind(api);
    api.cancelSignIn = () =>
      new Promise<boolean>((resolve) => {
        finishCancel = () => void realCancel().then(resolve);
      });
    await user.click(await screen.findByRole("button", { name: "Account" }));
    await user.click(screen.getByRole("menuitem", { name: "Sign in" }));
    await user.click(await screen.findByRole("button", { name: /^Signing in…/ }));
    await screen.findByText("Finish in browser");
    const cancel = screen.getByRole("menuitem", { name: /Cancel sign-in/ });
    expect(cancel.getAttribute("aria-disabled")).toBeNull();
    await user.click(cancel);
    const cancellingTrigger = await screen.findByRole("button", { name: /^Cancelling…/ });
    await user.click(cancellingTrigger);
    const cancellingItem = screen.getByRole("menuitem", { name: /Cancel sign-in/ });
    expect(cancellingItem.getAttribute("aria-disabled")).toBe("true");
    await user.click(cancellingItem);
    // Still open because a disabled item is a true no-op (doesn't close the menu).
    expect(screen.getByRole("menu")).toBeTruthy();
    finishCancel();
    expect(await screen.findByRole("button", { name: "Account" })).toBeTruthy();
    api.finishSignIn(true);
    await waitFor(() => expect(screen.queryByRole("button", { name: "Signed in" })).toBeNull());
    expect(screen.queryByRole("alert")).toBeNull();
    expect(accountCalls(api)).toEqual(["signIn", "cancelSignIn"]);
  });

  it("a refused sign-in says so; sign-out returns to Sign in", async () => {
    const { api, user } = mount({ account: "signed_out" });
    await user.click(await screen.findByRole("button", { name: "Account" }));
    await user.click(screen.getByRole("menuitem", { name: "Sign in" }));
    await user.click(await screen.findByRole("button", { name: /^Signing in…/ }));
    await screen.findByText("Finish in browser");
    await user.keyboard("{Escape}");
    api.finishSignIn(false);
    expect(await screen.findByText("Sign-in didn't complete. Try again.")).toBeTruthy();
    await user.click(await screen.findByRole("button", { name: "Account" }));
    await user.click(screen.getByRole("menuitem", { name: "Sign in" }));
    api.finishSignIn(true);
    await user.click(await screen.findByRole("button", { name: "Signed in" }));
    await user.click(screen.getByRole("menuitem", { name: "Sign out" }));
    expect(await screen.findByRole("button", { name: "Account" })).toBeTruthy();
  });
});

describe("axe-core (#328)", () => {
  it("the mode menu, standings, the sign-in notice and the sign-in wait have no violations", async () => {
    const { api, user } = mount({ account: "signed_out", league: "committed" });
    await user.click(await toggle());
    expect(await violations()).toEqual([]);
    await user.click(screen.getByRole("menuitemradio", { name: "Alpha League" }));
    await user.click(await play());
    await screen.findByText(/Alpha League needs a Project account/);
    sameBoard();
    expect(await violations()).toEqual([]);
    await user.click(await screen.findByRole("button", { name: "Account" }));
    await user.click(screen.getByRole("menuitem", { name: "Sign in" }));
    await user.click(await screen.findByRole("button", { name: /^Signing in…/ }));
    await screen.findByText("Finish in browser");
    expect(await violations()).toEqual([]);
    api.finishSignIn(true);
    await screen.findByRole("button", { name: "Signed in" });
    expect(await violations()).toEqual([]);
  });

  it("the board has no violations", async () => {
    const { user } = mount({ account: "signed_in", league: "committed" });
    await choose(user, "Alpha League");
    expect(standings()).toBeTruthy();
    expect(await violations()).toEqual([]);
  });
});

describe("Alpha League setup progress and outcomes (#365)", () => {
  it("shows reusing, downloading, preparing, verifying, and launching phases while locking Play past BUSY_SAFETY_MS", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const { api } = mount({ account: "signed_in", league: "committed" });
    const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });

    let rejectPlay!: (e: unknown) => void;
    api.playAlpha = () => {
      api.calls.push({ name: "playAlpha", args: [] });
      return new Promise((_, reject) => {
        rejectPlay = reject;
      });
    };

    await choose(user, "Alpha League");
    await user.click(await play());
    await waitFor(() => expect(accountCalls(api)).toEqual(["getAlphaAccess", "playAlpha"]));

    const emit = (phase: "reusing" | "downloading" | "packing" | "verifying" | "launching", bytes: [number, number] | null = null, files: [number, number] | null = null) =>
      act(() =>
        api.emitProgress({
          product_id: "pd2r-alpha",
          kind: "install",
          phase,
          boundary: null,
          bytes_done: bytes?.[0] ?? null,
          bytes_total: bytes?.[1] ?? null,
          files_done: files?.[0] ?? null,
          files_total: files?.[1] ?? null,
        }),
      );

    emit("reusing");
    expect(screen.getByRole("progressbar", { name: "Reusing existing Standard files" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Play" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Cancel" })).toBeNull();

    emit("downloading", [80 * 1024 * 1024, 175 * 1024 * 1024]);
    expect(screen.getByRole("progressbar", { name: "Downloading Alpha League files" })).toBeTruthy();

    emit("packing", null, [0, 0]);
    expect(screen.getByRole("progressbar", { name: "Preparing Alpha League MPQ" })).toBeTruthy();
    expect(screen.queryByText(/0 of 0 files/)).toBeNull();
    expect(screen.getByText(/Building Alpha League archive locally · this can take a few minutes/)).toBeTruthy();

    emit("packing", null, [14_200, 32_558]);
    expect(screen.getByRole("progressbar", { name: "Preparing Alpha League MPQ" })).toBeTruthy();
    expect(screen.getByText(/14,200 of 32,558 files/)).toBeTruthy();

    // Advance past the 120 s BUSY_SAFETY_MS timeout during slow local MPQ assembly: Play stays locked!
    await act(() => vi.advanceTimersByTimeAsync(188_000));
    expect(screen.getByRole("progressbar", { name: "Preparing Alpha League MPQ" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Play" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Manage PD2R" })).toBeNull();

    // Leaving PD2R for Settings and returning keeps progress visible and Play locked.
    await user.click(await screen.findByRole("button", { name: "Signed in" }));
    await user.click(screen.getByRole("menuitem", { name: "Settings" }));
    await user.keyboard("{Escape}");
    expect(await screen.findByRole("progressbar", { name: "Preparing Alpha League MPQ" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Play" })).toBeNull();

    emit("verifying", null, [32_558, 32_558]);
    expect(screen.getByRole("progressbar", { name: "Verifying Alpha League files" })).toBeTruthy();
    expect(await violations()).toEqual([]);

    emit("launching");
    expect(screen.getByRole("progressbar", { name: "Launching Alpha League" })).toBeTruthy();

    expect(accountCalls(api)).toEqual(["getAlphaAccess", "playAlpha"]);
    act(() =>
      api.emitOutcome({
        status: "succeeded",
        product_id: "pd2r-alpha",
        kind: "install",
        report: { preserved: [], remaining: [], clean_install_backups: [] },
      }),
    );
    await act(async () => rejectPlay({ code: "cancelled", message: "did not launch" }));

    expect(await screen.findByText(/Alpha League is ready\./)).toBeTruthy();
    expect(screen.getByText(/Choose Play to launch Alpha League\./)).toBeTruthy();
    expect(blocked(await play())).toBe(false);
    expect(await violations()).toEqual([]);
  });

  it("shows an actionable error notice when Alpha setup fails and lets the player retry", async () => {
    const { user } = mount({ account: "signed_in", league: "committed", alphaSetup: "error" });
    await choose(user, "Alpha League");
    await user.click(await play());
    expect(await screen.findByText(/Alpha League setup couldn't finish\./)).toBeTruthy();
    expect(screen.getByText(/Not enough free disk space: 4\.0 GB needed, 1\.0 GB free\./)).toBeTruthy();
    expect(blocked(await play())).toBe(false);
    expect(await violations()).toEqual([]);
  });

  it("shows the ready outcome from the alphaSetup fixture without opening Diablo", async () => {
    const { user } = mount({ account: "signed_in", league: "committed", alphaSetup: "ready" });
    await choose(user, "Alpha League");
    await user.click(await play());
    expect(await screen.findByText(/Alpha League is ready\./)).toBeTruthy();
    expect(screen.getByText(/Choose Play to launch Alpha League\./)).toBeTruthy();
    expect(blocked(await play())).toBe(false);
  });

  it("ignores late pd2r-alpha progress events after playAlpha rejects so Play stays enabled", async () => {
    const { api, user } = mount({ account: "signed_in", league: "committed" });
    api.playAlpha = () => {
      api.calls.push({ name: "playAlpha", args: [] });
      return Promise.reject({ code: "game_running", message: "Diablo II: Resurrected is already running." });
    };

    await choose(user, "Alpha League");
    await user.click(await play());
    await waitFor(() => expect(accountCalls(api)).toEqual(["getAlphaAccess", "playAlpha"]));
    expect(blocked(await play())).toBe(false);
    expect(screen.queryByRole("progressbar")).toBeNull();

    for (const phase of ["launching", "reusing"] as const) {
      act(() =>
        api.emitProgress({
          product_id: "pd2r-alpha",
          kind: "install",
          phase,
          boundary: null,
          bytes_done: null,
          bytes_total: null,
          files_done: null,
          files_total: null,
        }),
      );
    }

    expect(screen.queryByRole("progressbar")).toBeNull();
    expect(blocked(await play())).toBe(false);
  });

  it("routes already-installed Alpha play failures with only launching or no setup phase to a toast", async () => {
    const cases = [
      {
        error: { code: "game_running", message: "Diablo II: Resurrected is already running." },
        emitLaunching: true,
        expected: /Close Diablo II: Resurrected|already running|Quit Diablo II: Resurrected/i,
      },
      {
        error: { code: "alpha_loader_settings", message: "enable_console: Alpha League refused" },
        emitLaunching: false,
        expected: /General → Modding Tools.*turn off Enable Developer Console/,
      },
    ];

    for (const c of cases) {
      const { api, user } = mount({ account: "signed_in", league: "committed" });
      api.playAlpha = () => {
        api.calls.push({ name: "playAlpha", args: [] });
        if (c.emitLaunching) {
          api.emitProgress({
            product_id: "pd2r-alpha",
            kind: "install",
            phase: "launching",
            boundary: null,
            bytes_done: null,
            bytes_total: null,
            files_done: null,
            files_total: null,
          });
        }
        return Promise.reject(c.error);
      };

      await choose(user, "Alpha League");
      await user.click(await play());

      const toast = await screen.findByText(c.expected);
      expect(toast.closest(".toasts")).toBeTruthy();
      expect(screen.queryByText(/Alpha League setup couldn't finish\./)).toBeNull();
      expect(blocked(await play())).toBe(false);
      cleanup();
      api.dispose();
    }
  });

  it("still shows the setup-failure notice when a setup phase arrived before playAlpha failed", async () => {
    const { api, user } = mount({ account: "signed_in", league: "committed" });
    api.playAlpha = () => {
      api.calls.push({ name: "playAlpha", args: [] });
      api.emitProgress({
        product_id: "pd2r-alpha",
        kind: "install",
        phase: "reusing",
        boundary: null,
        bytes_done: null,
        bytes_total: null,
        files_done: null,
        files_total: null,
      });
      api.emitProgress({
        product_id: "pd2r-alpha",
        kind: "install",
        phase: "packing",
        boundary: null,
        bytes_done: null,
        bytes_total: null,
        files_done: 0,
        files_total: 0,
      });
      return Promise.reject({
        code: "insufficient_space",
        message: "4294967296 bytes needed, 1073741824 free on C:\\",
      });
    };

    await choose(user, "Alpha League");
    await user.click(await play());

    expect(await screen.findByText(/Alpha League setup couldn't finish\./)).toBeTruthy();
    expect(screen.getByText(/Not enough free disk space: 4\.0 GB needed, 1\.0 GB free\./)).toBeTruthy();
    expect(blocked(await play())).toBe(false);
  });
});

describe("Alpha League direct Update (#367)", () => {
  const updateBtn = () => screen.findByRole("button", { name: "Update" });

  it("offers Update directly in Alpha mode, updates once keeping Alpha selected, and returns to Play", async () => {
    const { api, user } = mount({ account: "signed_in", league: "committed" }, "update");
    expect((await toggle()).getAttribute("aria-label")).toBe("Play mode: Standard");
    expect(await updateBtn()).toBeTruthy();
    expect(screen.getByRole("button", { name: "Play 0.4.1" })).toBeTruthy();

    await choose(user, "Alpha League");
    expect((await toggle()).getAttribute("aria-label")).toBe("Play mode: Alpha League");
    expect(screen.queryByRole("button", { name: /^Play \d/ })).toBeNull();
    expect(screen.getByText(/Alpha League · alpha 0\.4\.2 available/)).toBeTruthy();
    expect(await violations()).toEqual([]);

    await user.click(await updateBtn());
    expect(await screen.findByText(/PD2R and Alpha League are updated to 0\.4\.2\./)).toBeTruthy();
    expect(screen.getByText(/Choose Play to launch Alpha League\./)).toBeTruthy();
    expect((await toggle()).getAttribute("aria-label")).toBe("Play mode: Alpha League");
    expect(blocked(await play())).toBe(false);
    expect(api.calls.filter((c) => c.name === "updateAlpha")).toHaveLength(1);
    expect(api.calls.filter((c) => c.name === "startOperation")).toHaveLength(0);
    expect(await violations()).toEqual([]);
  });

  it("skips Standard update when Standard is already current and only updates Alpha", async () => {
    const { api, user } = mount({ account: "signed_in", league: "committed", alphaUpdate: "alpha_only" }, "ready");
    await choose(user, "Alpha League");
    expect(screen.getByText(/Alpha League · update available \(Standard is already up to date\)/)).toBeTruthy();
    await user.click(await updateBtn());
    expect(await screen.findByText(/Alpha League is updated to 0\.4\.2\./)).toBeTruthy();
    expect(screen.getByText(/Standard was already up to date\./)).toBeTruthy();
    expect(blocked(await play())).toBe(false);
    expect(api.calls.filter((c) => c.name === "updateAlpha")).toHaveLength(1);
    expect(api.calls.filter((c) => c.name === "startOperation")).toHaveLength(0);
  });

  it("shows progress phases for both steps and locks Update past BUSY_SAFETY_MS and across page switches", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const { api } = mount({ account: "signed_in", league: "committed" }, "update");
    const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });

    let updated = false;
    const realState = api.getProductState.bind(api);
    api.getProductState = async (id) => {
      const s = await realState(id);
      return updated ? { ...s, readiness: { status: "ready" }, installed: s.installed ? { ...s.installed, release_id: "pd2r-0.4.2-alpha", display_version: "0.4.2" } : null } : s;
    };
    const realLeague = api.getAlphaLeagueStatus.bind(api);
    api.getAlphaLeagueStatus = async () => {
      const l = await realLeague();
      return updated && l.state === "available" ? { ...l, update_available: false } : l;
    };
    let resolveUpdate!: (v: { standard_updated: boolean; alpha_updated: boolean; release_id: string; display_version: string }) => void;
    api.updateAlpha = () => {
      api.calls.push({ name: "updateAlpha", args: [] });
      return new Promise((resolve) => {
        resolveUpdate = (v) => {
          updated = true;
          resolve(v);
        };
      });
    };

    await choose(user, "Alpha League");
    await user.click(await updateBtn());
    await waitFor(() => expect(api.calls.some((c) => c.name === "updateAlpha")).toBe(true));

    const emit = (
      phase: "planning" | "downloading" | "reusing" | "packing" | "verifying",
      bytes: [number, number] | null = null,
      files: [number, number] | null = null,
    ) =>
      act(() =>
        api.emitProgress({
          product_id: "pd2r-alpha",
          kind: "update",
          phase,
          boundary: null,
          bytes_done: bytes?.[0] ?? null,
          bytes_total: bytes?.[1] ?? null,
          files_done: files?.[0] ?? null,
          files_total: files?.[1] ?? null,
        }),
      );

    emit("downloading", [600 * 1024 * 1024, 1200 * 1024 * 1024]);
    expect(screen.getByRole("progressbar", { name: "Updating shared PD2R files" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Update" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Cancel" })).toBeNull();

    emit("reusing");
    expect(screen.getByRole("progressbar", { name: "Reusing existing Standard files" })).toBeTruthy();

    emit("packing", null, [14_200, 32_558]);
    expect(screen.getByRole("progressbar", { name: "Preparing Alpha League MPQ" })).toBeTruthy();

    await act(() => vi.advanceTimersByTimeAsync(188_000));
    expect(screen.getByRole("progressbar", { name: "Preparing Alpha League MPQ" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Update" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Manage PD2R" })).toBeNull();

    await user.click(await screen.findByRole("button", { name: "Signed in" }));
    await user.click(screen.getByRole("menuitem", { name: "Settings" }));
    await user.keyboard("{Escape}");
    expect(await screen.findByRole("progressbar", { name: "Preparing Alpha League MPQ" })).toBeTruthy();

    emit("verifying", null, [32_558, 32_558]);
    expect(screen.getByRole("progressbar", { name: "Verifying Alpha League files" })).toBeTruthy();
    expect(await violations()).toEqual([]);

    await act(async () =>
      resolveUpdate({ standard_updated: true, alpha_updated: true, release_id: "pd2r-alpha-0.4.2", display_version: "0.4.2" }),
    );
    expect(await screen.findByText(/PD2R and Alpha League are updated to 0\.4\.2\./)).toBeTruthy();
    expect(blocked(await play())).toBe(false);
  });

  it("explains partial failure after Standard succeeded and retries only Alpha cleanly", async () => {
    const { api, user } = mount({ account: "signed_in", league: "committed", alphaUpdate: "partial_error" }, "update");
    await choose(user, "Alpha League");
    await user.click(await updateBtn());
    expect(await screen.findByText(/Update couldn't finish\./)).toBeTruthy();
    expect(screen.getByText(/Standard PD2R updated to 0\.4\.2, but Alpha League couldn't finish\./)).toBeTruthy();
    expect(screen.getByText(/Standard won't be downloaded again\./)).toBeTruthy();
    expect(blocked(await updateBtn())).toBe(false);
    expect(await violations()).toEqual([]);

    // Retry skips Standard (already 0.4.2) and completes Alpha.
    await user.click(await updateBtn());
    expect(await screen.findByText(/Alpha League is updated to 0\.4\.2\./)).toBeTruthy();
    expect(screen.getByText(/Standard was already up to date\./)).toBeTruthy();
    expect(blocked(await play())).toBe(false);
    expect(api.calls.filter((c) => c.name === "updateAlpha")).toHaveLength(2);
  });

  it("explains when the shared Standard update fails and keeps retry safe", async () => {
    const { user } = mount({ account: "signed_in", league: "committed", alphaUpdate: "standard_error" }, "update");
    await choose(user, "Alpha League");
    await user.click(await updateBtn());
    expect(await screen.findByText(/Update couldn't finish\./)).toBeTruthy();
    expect(screen.getByText(/The shared PD2R update couldn't finish, so Alpha League wasn't updated\./)).toBeTruthy();
    expect(screen.getByText(/Your saves weren't touched\./)).toBeTruthy();
    expect(blocked(await updateBtn())).toBe(false);

    await user.click(await updateBtn());
    expect(await screen.findByText(/PD2R and Alpha League are updated to 0\.4\.2\./)).toBeTruthy();
    expect(blocked(await play())).toBe(false);
  });

  it("keeps Standard's update flow unchanged when Standard mode is selected", async () => {
    const { api, user } = mount({ account: "signed_in", league: "committed" }, "update");
    await toggle();
    await user.click(await updateBtn());
    await screen.findByRole("progressbar");
    expect(api.calls.some((c) => c.name === "startOperation")).toBe(true);
    expect(api.calls.some((c) => c.name === "updateAlpha")).toBe(false);
  });

  it("requires sign-in when clicking Update in Alpha mode while signed out", async () => {
    const { api, user } = mount({ account: "signed_out", league: "committed" }, "update");
    await choose(user, "Alpha League");
    await user.click(await updateBtn());
    expect(await screen.findByText(/Alpha League needs a Project account\./)).toBeTruthy();
    expect(screen.getByText(/then choose Update\./)).toBeTruthy();
    expect(api.calls.some((c) => c.name === "updateAlpha")).toBe(false);
  });
});
