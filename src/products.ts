import type { HeroProductId } from "./art";
// The one table of "About <product>" pages, also bundled by Rust (`app::news`).
import PRODUCT_PAGES from "./product-pages.json";

/** A product as the sidebar and product page show it. Display copy is provisional (GLOSSARY.md). */
export interface Product {
  /** The catalog's product id. */
  id: string;
  hero: HeroProductId;
  /** Display name, in the sidebar and dialogs. */
  name: string;
  /** Short name for buttons and Patch Notes titles ("PD2R"). */
  short: string;
  /** Ribbon tag above the title. */
  ribbon: string;
  /** The extra line of the logo lockup: above (PD2R) or below (09) the Diablo II: Resurrected logo. */
  wordmark: { above?: string; below?: string };
  /** The hero title: always exactly these two lines. */
  title: [string, string];
  description: string;
  /** False for products without a release (09 today): no tabs, no install. */
  hasRelease: boolean;
  /** "About <product>" (products without a release) opens a public page: the product has an
   *  entry in `product-pages.json`. 09 has no public page yet, so its About opens
   *  "Follow for updates on Discord" instead (issue 135). */
  aboutPage: boolean;
}

/** In the spec's sidebar order. */
export const PRODUCTS: readonly Product[] = [
  {
    id: "pd2rx",
    hero: "pd2r",
    name: "pd2rX",
    short: "pd2rX",
    wordmark: { above: "Project" },
    ribbon: "Playable alpha",
    title: ["The game you know.", "A world reborn."],
    description: "A maintained Project Diablo 2 experience on Diablo II: Resurrected.",
    hasRelease: true,
    aboutPage: "pd2rx" in PRODUCT_PAGES,
  },
  {
    id: "project-09",
    hero: "09",
    name: "Diablo II: Resurrected 09",
    short: "09",
    wordmark: { below: "09" },
    ribbon: "Coming soon",
    title: ["An earlier era.", "A world revisited."],
    description: "Lord of Destruction 1.09d, ported to Diablo II: Resurrected.",
    hasRelease: false,
    aboutPage: "project-09" in PRODUCT_PAGES,
  },
];

export const DEFAULT_PRODUCT_ID = "pd2rx";

export function productById(id: string): Product | undefined {
  return PRODUCTS.find((p) => p.id === id);
}
