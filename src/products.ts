import { LOCKUP_SRC, type HeroProductId } from "./art";
// Short names and "About <product>" pages, also bundled by Rust (`app::news`).
import TABLE from "./products.json";

/** A product as the sidebar and product page show it. Display copy is provisional (GLOSSARY.md). */
export interface Product {
  /** The catalog's product id. */
  id: string;
  hero: HeroProductId;
  /** Display name, in the sidebar and dialogs. */
  name: string;
  /** Short name for buttons, Settings and Patch Notes titles ("PD2R"). */
  short: string;
  /** Ribbon tag above the title; "Coming soon" until the catalog offers a release. */
  ribbon: string;
  /** The rest of the logo lockup: art above the Diablo II: Resurrected logo (PD2R) or below it. */
  wordmark: { above?: string; below?: string };
  /** The hero title: always exactly these two lines. */
  title: [string, string];
  description: string;
}

/** In the spec's sidebar order. The pd2rX fork offers only pd2rX, not upstream's other products. */
export const PRODUCTS: readonly Product[] = [
  {
    id: "pd2rx",
    hero: "pd2r",
    name: "pd2rX",
    short: TABLE["pd2rx"].short,
    wordmark: { above: LOCKUP_SRC.pd2r },
    ribbon: "Playable alpha",
    title: ["The game you know.", "A world reborn."],
    description: "A maintained Project Diablo 2 experience on Diablo II: Resurrected.",
  },
];

export const DEFAULT_PRODUCT_ID = "pd2rx";

export function productById(id: string): Product | undefined {
  return PRODUCTS.find((p) => p.id === id);
}
