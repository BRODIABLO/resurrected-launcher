// @vitest-environment jsdom
// Issue 262: each product's hero shows the logo lockup with its extra line, decoratively beside the one h1.
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, it } from "vitest";
import { HeroCopy } from "./Hero";
import { LOGO_SRC } from "../art";
import { PRODUCTS } from "../products";

afterEach(cleanup);

it.each(PRODUCTS.map((p) => [p.id, p] as const))("%s renders the logo and its extra line", (_id, product) => {
  render(<HeroCopy product={product} />);
  const mark = screen.getByTestId("wordmark");
  const kids = [...mark.children];
  // PROJECT sits above the logo; EOD and Classic sit below it.
  expect(kids.map((e) => e.getAttribute("src"))).toEqual(
    [product.wordmark.above, LOGO_SRC, product.wordmark.below].filter(Boolean),
  );
  for (const img of mark.querySelectorAll("img")) expect(img.getAttribute("alt")).toBe("");
  expect(mark.getAttribute("aria-hidden")).toBe("true");
  expect(screen.getAllByRole("heading")).toHaveLength(1);
});
