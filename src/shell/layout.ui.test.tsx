// @vitest-environment jsdom
// Issue 123: vitest doesn't load CSS, and the release build ships every stylesheet as one global
// bundle, so a page's rule can restyle the shell. These tests load all of src/**/*.css into the
// document, then check the sidebar's cascaded styles. jsdom computes the cascade but not layout,
// so the spec's "Settings at the bottom" and "products clickable" are checked as the rules that
// produce them.
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import { cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from "vitest";
import { ApiContext } from "../api/context";
import { createFixtureApi, type FixtureApi } from "../api/fixtures";
import { ToastProvider } from "../ui/Toast";
import { Shell } from "./Shell";

function cssFiles(dir: string): string[] {
  return readdirSync(dir).flatMap((name) => {
    const path = join(dir, name);
    if (statSync(path).isDirectory()) return cssFiles(path);
    return path.endsWith(".css") ? [path] : [];
  });
}

const sheets = cssFiles("src").map((f) => f.replaceAll("\\", "/"));
let styles: HTMLStyleElement[] = [];
let api: FixtureApi | null = null;

beforeAll(() => {
  styles = sheets.map((file) => {
    const style = document.createElement("style");
    style.dataset.file = file;
    style.textContent = readFileSync(file, "utf8");
    document.head.append(style);
    return style;
  });
});
afterAll(() => styles.forEach((s) => s.remove()));
beforeEach(() => localStorage.clear());
afterEach(() => {
  cleanup();
  api?.dispose();
  api = null;
});

function mount() {
  api = createFixtureApi("ready", { tick: 60_000 });
  render(
    <ApiContext.Provider value={api}>
      <ToastProvider>
        <Shell product="pd2rx" />
      </ToastProvider>
    </ApiContext.Provider>,
  );
  return userEvent.setup();
}

const sidebar = () => screen.getByRole("navigation", { name: "Launcher" });
const sidebarItems = () => [...sidebar().querySelectorAll<HTMLElement>("button")];
const socialRow = () => screen.getByRole("group", { name: "Community links" });

async function openSettings(user: ReturnType<typeof userEvent.setup>) {
  await user.click(await screen.findByRole("button", { name: "Account" }));
  await user.click(screen.getByRole("menuitem", { name: "Settings" }));
}

/** Every style rule in `file`, including those inside media queries. */
function rules(file: string): CSSStyleRule[] {
  const sheet = styles.find((s) => s.dataset.file === file)!.sheet!;
  const out: CSSStyleRule[] = [];
  const walk = (list: CSSRuleList) => {
    for (const rule of list) {
      if (rule instanceof CSSStyleRule) out.push(rule);
      else if ("cssRules" in rule) walk((rule as CSSGroupingRule).cssRules);
    }
  };
  walk(sheet.cssRules);
  return out;
}

describe("the sidebar with every stylesheet loaded (issue 123)", () => {
  it("loads the stylesheets the sidebar and Settings use", () => {
    expect(sheets).toContain("src/shell/shell.css");
    expect(sheets).toContain("src/settings/settings.css");
  });

  for (const view of ["a product page", "Settings"]) {
    it(`keeps every sidebar item in the column's flow on ${view}`, async () => {
      const user = mount();
      if (view === "Settings") await openSettings(user);
      await screen.findByRole("heading", { name: view === "Settings" ? "Settings" : /./ });
      for (const item of sidebarItems()) {
        const style = getComputedStyle(item);
        // An absolute item covers the sidebar (it is position: relative) and takes every click.
        expect([item.textContent, style.position]).toEqual([item.textContent, "static"]);
      }
      // Auto margins centre the products between the dividers and push the social row to the bottom
      // (jsdom resolves a computed auto margin to 0px, so the matching rules are checked).
      expect(getComputedStyle(sidebar()).flexDirection).toBe("column");
      const auto = rules("src/shell/shell.css").filter((r) => [r.style.marginTop, r.style.marginBottom].includes("auto"));
      expect(auto.map((r) => [r.selectorText, r.style.marginTop, r.style.marginBottom])).toEqual([[".products", "auto", "auto"]]);
      expect(sidebar().lastElementChild).toBe(socialRow());
    });
  }

  it("no page stylesheet styles anything in the sidebar, title bar, or launcher header", async () => {
    const user = mount();
    await openSettings(user);
    await screen.findByRole("heading", { name: "Settings" });
    const titlebar = document.querySelector<HTMLElement>(".titlebar")!;
    const header = document.querySelector<HTMLElement>(".launcher-header")!;
    const inChrome = [
      sidebar(),
      ...sidebar().querySelectorAll("*"),
      titlebar,
      ...titlebar.querySelectorAll("*"),
      header,
      ...header.querySelectorAll("*"),
    ];
    // The shell's own rules live in shell.css; the self-update dot styles itself (selfupdate.css).
    const pages = sheets.filter((f) => !/^src\/(shell|selfupdate|ui)\/|^src\/(tokens|styles)\.css$/.test(f));
    const leaks = pages.flatMap((file) =>
      rules(file)
        .filter((r) => inChrome.some((el) => el.matches(r.selectorText)))
        .map((r) => `${file}: ${r.selectorText}`),
    );
    expect(leaks).toEqual([]);
  });
});

describe("scrolling pages and the window controls (issue 135)", () => {
  /** Rules that scroll a whole page, not a box inside a dialog (Settings is one) or the news column (#328), whose max-height keeps it under the tabs. */
  const pageScrollers = () =>
    sheets
      .flatMap((file) => rules(file).map((r) => ({ file, r })))
      .filter(({ r }) => /auto|scroll/.test(r.style.overflowY || r.style.overflow) && !r.selectorText.includes(".dialog") && ![".side", ".sscroll"].includes(r.selectorText));

  it("the window controls are --titlebar-height tall and the launcher header sits below the title bar", () => {
    const own = rules("src/shell/shell.css");
    for (const selector of [".titlebar", ".win"]) {
      expect(own.find((r) => r.selectorText === selector)!.style.height, selector).toBe("var(--titlebar-height)");
    }
    const header = own.find((r) => r.selectorText === ".launcher-header")!;
    expect(header.style.top).toBe("var(--titlebar-height)");
    expect(own.find((r) => r.selectorText === ".account-menu-trigger")!.style.height).toBe("var(--header-height)");
  });

  it("every page scroller starts below the title bar, so its scrollbar is clear of the close button", () => {
    const found = pageScrollers().map(({ r }) => r.selectorText);
    expect(found).toEqual(expect.arrayContaining([".notes"]));
    for (const { file, r } of pageScrollers()) {
      const top = r.style.marginTop || r.style.top || r.style.inset;
      expect([file, r.selectorText, top]).toEqual([file, r.selectorText, expect.stringMatching(/^var\(--titlebar-height\)/)]);
    }
    // Settings is centred with 40px above it, and its layer lies under the title bar.
    const settings = readFileSync("src/settings/settings.css", "utf8");
    expect(settings).toMatch(/\.settings \{[^}]*height: min\(820px, 100% - 80px\)/);
    expect(settings).toMatch(/\.settings-layer \{[^}]*z-index: 4;/);
    expect(rules("src/shell/shell.css").find((r) => r.selectorText === ".titlebar")!.style.zIndex).toBe("5");
  });
});
