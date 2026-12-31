// @vitest-environment jsdom
import { cleanup, render, screen } from "@testing-library/react";
import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it } from "vitest";
import { alphaProgressView } from "./AlphaPlay";
import { Progress } from "./Progress";

afterEach(cleanup);

const fill = (percent: number | null) => {
  const { container } = render(
    <Progress label="x" percent={percent} detail="" cancelLabel="Cancel" onCancel={() => {}} striped />,
  );
  return container.querySelector<HTMLElement>(".fill")!;
};

describe("Progress fill", () => {
  it.each([
    [0, "0"],
    [50, "0.5"],
    [100, "1"],
    [null, "0"],
  ])("at %s the clip fraction is %s, with no transform to distort the stripes", (percent, p) => {
    const el = fill(percent);
    expect(el.style.getPropertyValue("--p")).toBe(p);
    expect(el.style.transform).toBe("");
  });

  it("the stylesheet clips the full-width fill by --p and never scales it", () => {
    const css = readFileSync("src/product/product.css", "utf8");
    const rule = /\n\.fill \{[^}]*\}/.exec(css)![0];
    expect(rule).toContain("clip-path: inset(0 calc((1 - var(--p)) * 100%) 0 0)");
    expect(rule).not.toContain("scale");
  });
});

describe("indeterminate packing", () => {
  it("omits '0 of 0 files' and percentage when files_total is 0", () => {
    const view = alphaProgressView([
      {
        at: 0,
        event: {
          product_id: "pd2r-alpha",
          kind: "install",
          phase: "packing",
          boundary: null,
          bytes_done: null,
          bytes_total: null,
          files_done: 0,
          files_total: 0,
        },
      },
    ]);
    expect(view.percent).toBeNull();
    expect(view.detail).not.toMatch(/0 of 0/);
    const { container } = render(
      <Progress label={view.label} percent={view.percent} detail={view.detail} cancelLabel="In progress" hideCancel />,
    );
    expect(container.querySelector(".pct")).toBeNull();
    expect(container.querySelector(".fill.indeterminate")).toBeTruthy();
    expect(screen.getByText(/this can take a few minutes/)).toBeTruthy();
    expect(screen.queryByText(/0 of 0 files/)).toBeNull();
  });
});

describe("table of contents clipping", () => {
  it("the list is clipped only while the panel animates", () => {
    const css = readFileSync("src/product/product.css", "utf8");
    expect(/\.notes-toc ol \{[^}]*overflow/.test(css)).toBe(false);
    expect(/\.notes-toc-panel\.animating ol \{[^}]*overflow: hidden/.test(css)).toBe(true);
  });
});
