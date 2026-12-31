// Hero art and the mark (spec: Artwork). pd2rX's hero is its own painting; the others are official
// D2R promotional art. All are bundled locally (the CSP is `img-src 'self'`).
// `?no-inline` keeps files bundled: the CSP blocks data: URLs.
import pd2rx from "./pd2rx.webp?no-inline";
import classic from "./classic.webp?no-inline";
import nine from "./09.webp?no-inline";
import projectMark from "./mark-project.svg?no-inline";
import pd2rxMark from "./mark-pd2rx.svg?no-inline";
import eodMark from "./mark-eod.svg?no-inline";
import classicMark from "./mark-classic.svg?no-inline";
import logo from "./d2r-logo.webp?no-inline";
import pd2rProject from "./pd2r-project.webp?no-inline";
import eodSubtitle from "./eod-subtitle.webp?no-inline";
import classicSubtitle from "./classic-subtitle.webp?no-inline";

export type HeroProductId = "pd2r" | "09" | "classic";

export interface HeroArt {
  src: string; // a bundled module import, never a remote URL
  position: string; // CSS background-position, from the spec's framing table
  size?: string; // CSS background-size; defaults to "cover"
  accessibleName: string; // the hero's accessible name
  scrim?: true; // darkens the top-left corner so the wordmark reads on bright art
}

const hero = (src: string, accessibleName: string, position: string, size?: string): HeroArt => ({
  src,
  position,
  size,
  accessibleName,
});

export const HERO_ART: Record<HeroProductId, HeroArt> = {
  pd2r: hero(
    pd2rx,
    "A ruined cathedral under a full moon, watched by Mendeln, Uber Diablo, Rathma and Lucion",
    "100% center",
  ),
  // The whole picture at 88% on its own black, moved right so the party stays clear of the title.
  classic: hero(
    classic,
    "The Barbarian, Necromancer, Amazon, Sorceress and Paladin around a blue portal in official Diablo II: Resurrected artwork",
    "100% 45%",
  ),
  "09": { ...hero(nine, "Official Diablo II: Resurrected Assassin and Druid artwork", "2% 0%"), scrim: true },
};

/** The sidebar's marks (and the project's on the restart screen), traced from the approved brand sheets. */
export const SIDEBAR_MARKS: Record<"project" | HeroProductId, string> = {
  project: projectMark,
  pd2r: pd2rxMark,
  "09": eodMark,
  classic: classicMark,
};

export const LOGO_SRC: string = logo;

/** The line above or under the logo, cut from the selected concepts: PD2R's 04E, Era of Destruction's 09 and Classic's 05D. */
export const LOCKUP_SRC = { pd2r: pd2rProject, "09": eodSubtitle, classic: classicSubtitle } satisfies Record<HeroProductId, string>;
