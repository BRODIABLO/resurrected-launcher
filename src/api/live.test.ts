import { beforeEach, describe, expect, expectTypeOf, it, vi } from "vitest";

const invoke = vi.fn();
const listen = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke, isTauri: () => false }));
vi.mock("@tauri-apps/api/event", () => ({ listen }));

const { createLiveApi } = await import("./live");
const { selectApi } = await import("./index");
const { CONTRACT_VERSION } = await import("../ipc");
type LauncherApi = import("./types").LauncherApi;

const reply = (data: unknown) => ({ contract_version: CONTRACT_VERSION, data });

beforeEach(() => {
  invoke.mockReset();
  listen.mockReset();
});

describe("live adapter", () => {
  it("satisfies LauncherApi with no casts", () => {
    const live = createLiveApi();
    expectTypeOf(live).toExtend<LauncherApi>();
    const api: LauncherApi = live;
    expect(api).toBe(live);
  });

  it("passes window commands straight through to ipc", async () => {
    const live = createLiveApi();
    invoke.mockResolvedValue(undefined);
    await live.minimizeWindow();
    await live.closeWindow();
    await live.startWindowDrag();
    await live.quitLauncher();
    expect(invoke.mock.calls.map((c) => c[0])).toEqual([
      "minimize_window",
      "close_window",
      "start_window_drag",
      "quit_launcher",
    ]);
  });

  it("passes account and Alpha League commands through to native (#330)", async () => {
    const live = createLiveApi();
    invoke.mockResolvedValue(reply({ state: "signed_out" }));
    expect(await live.getAccountStatus()).toEqual({ state: "signed_out" });
    await live.signIn();
    await live.signOut();
    invoke.mockResolvedValue(reply(true));
    expect(await live.cancelSignIn()).toBe(true);
    invoke.mockResolvedValue(reply({ status: "eligible" }));
    await live.getAlphaAccess();
    expect(invoke.mock.calls.map((c) => c[0])).toEqual(["get_account_status", "sign_in", "sign_out", "cancel_sign_in", "get_alpha_access"]);
    invoke.mockClear();
    invoke.mockResolvedValue(reply({ state: "unavailable" }));
    expect(await live.getAlphaLeagueStatus()).toEqual({ state: "unavailable" });
    invoke.mockRejectedValue({ code: "not_signed_in", message: "the signed-in account changed" });
    await expect(live.playAlpha()).rejects.toMatchObject({ code: "not_signed_in" });
    invoke.mockResolvedValue(reply({ season: "s1" }));
    expect(await live.getAlphaChallenges()).toEqual({ season: "s1" });
    expect(invoke.mock.calls.map((c) => c[0])).toEqual(["get_alpha_league_status", "play_alpha", "get_alpha_challenges"]);
  });

  it("unwraps Versioned replies and subscribes to the native events", async () => {
    const live = createLiveApi();
    invoke.mockResolvedValue(reply("rolled_back"));
    expect(await live.recoverProduct("pd2rx")).toBe("rolled_back");
    expect(invoke).toHaveBeenCalledWith("recover_product", { product_id: "pd2rx" });
    listen.mockResolvedValue(() => {});
    await live.onStateChanged(() => {});
    await live.onProgress(() => {});
    await live.onOutcome(() => {});
    await live.onTrayRequest(() => {});
    expect(listen.mock.calls.map((c) => c[0])).toEqual([
      "product-state-changed",
      "operation-progress",
      "operation-outcome",
      "tray-request",
    ]);
  });

  it("passes news commands through with product ids and indexes only", async () => {
    const live = createLiveApi();
    invoke.mockResolvedValueOnce(reply({ status: "offline" }));
    expect(await live.getNews("pd2rx")).toEqual({ status: "offline" });
    invoke.mockResolvedValue(undefined);
    await live.openNewsLink("pd2rx", 2);
    await live.openProductPage("pd2rx");
    await live.openCommunityPage();
    await live.openSocialLink("kofi");
    expect(invoke.mock.calls).toEqual([
      ["get_news", { product_id: "pd2rx" }],
      ["open_news_link", { product_id: "pd2rx", index: 2 }],
      ["open_product_page", { product_id: "pd2rx" }],
      ["open_community_page"],
      ["open_social_link", { link: "kofi" }],
    ]);
  });
});

describe("selectApi with live", () => {
  it("selects the live adapter under Tauri", () => {
    const s = selectApi("", false, true);
    expect(s.ok && s.mode).toBe("live");
  });

  it("?fixture= still selects a fixture in dev builds under Tauri", () => {
    const s = selectApi("?fixture=install", true, true);
    expect(s.ok && s.mode === "fixture" && s.key).toBe("install");
  });

  it("ignores ?fixture= outside dev builds under Tauri", () => {
    const s = selectApi("?fixture=install", false, true);
    expect(s.ok && s.mode).toBe("live");
  });
});
