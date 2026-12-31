// @vitest-environment jsdom
// Issue 350: no save compatibility warning or acknowledgement before Install or Update; Clean
// install keeps its own consent.
import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { ApiContext } from "../api/context";
import { createFixtureApi, sceneByKey, type FixtureApi } from "../api/fixtures";
import { ToastProvider } from "../ui/Toast";
import { Shell } from "./Shell";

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

const started = (a: FixtureApi) => a.calls.filter((c) => c.name === "startOperation");

beforeEach(() => localStorage.clear());
afterEach(() => {
  cleanup();
  api?.dispose();
  api = null;
});

describe("no save compatibility prompt (issue 350)", () => {
  it("an update to a new save format starts at once, with no dialog and no acknowledgement", async () => {
    const { api, user } = mount("build-unsupported-update");
    await user.click(await screen.findByRole("button", { name: /^Update$/ }));
    await waitFor(() => expect(started(api)).toHaveLength(1));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(started(api)[0].args[0]).toEqual({ product_id: "pd2rx", kind: "update" });
  });

  it("Clean install still asks for its own consent, and Not now starts nothing", async () => {
    const { api, user } = mount("ready");
    await user.click(await screen.findByRole("button", { name: "Manage pd2rX" }));
    await user.click(within(screen.getByRole("menu")).getByRole("menuitem", { name: "Clean install…" }));
    let dialog = await screen.findByRole("dialog");
    await user.click(within(dialog).getByRole("button", { name: "Not now" }));
    expect(started(api)).toHaveLength(0);

    await user.click(screen.getByRole("button", { name: "Manage pd2rX" }));
    await user.click(within(screen.getByRole("menu")).getByRole("menuitem", { name: "Clean install…" }));
    dialog = await screen.findByRole("dialog");
    await user.click(await within(dialog).findByRole("button", { name: "Clean install" }));
    await waitFor(() => expect(started(api)).toHaveLength(1));
    expect(started(api)[0].args[0]).toEqual({ product_id: "pd2rx", kind: "clean_install", consent_clean_install: true });
  });
});
