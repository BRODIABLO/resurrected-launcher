# Launcher UI design spec

Status: **awaiting owner approval** in [#20](https://github.com/Project-Resurrected/resurrected-launcher/issues/20). Implementing it in the Tauri app is the next effort. Map: [Chart the launcher UI look and feel](https://github.com/Project-Resurrected/resurrected-launcher/issues/12). Behaviour comes from the [launcher v1 spec](launcher-v1.md). This document covers only how that behaviour looks and feels, and adds no features.

## Approved prototype

Tag [`launcher-ui-prototype-v1`](https://github.com/Project-Resurrected/resurrected-launcher/tree/launcher-ui-prototype-v1/prototypes/launcher-shell-prototype) (commit `7c5a629` on the throwaway `prototype/launcher-shell` branch). It is never merged. To run it, use `npx vite prototypes/launcher-shell-prototype`. `&size=1024` gives the minimum window.

| Page | What it shows |
| --- | --- |
| `/?variant=E` | Shell, Overview and Patch Notes |
| `/journey.html?state=<key>&tab=overview\|notes` | Every journey state (← → cycles) |
| `/settings.html?variant=B` | Settings and troubleshooting |
| `/tray.html?variant=A&tray=<state>` | Tray icon and menu (tag [`launcher-tray-prototype-v1`](https://github.com/Project-Resurrected/resurrected-launcher/tree/launcher-tray-prototype-v1/prototypes/launcher-shell-prototype), branch `prototype/launcher-tray`) |
| `/selfupdate.html?variant=C&phase=<phase>&product=<state>` | Launcher self-update notice (tag [`launcher-self-update-prototype-v1`](https://github.com/Project-Resurrected/resurrected-launcher/tree/launcher-self-update-prototype-v1/prototypes/launcher-shell-prototype), branch `prototype/launcher-self-update`) |

Other variants (A–D, F; settings A, C, D) are kept for the record only. Copy, versions and paths in the prototype are illustrative.

## Tokens

Launcher-owned CSS custom properties in `src/tokens.css`. The look and motion follow the website's design standard ([DESIGN.md](https://github.com/Project-Resurrected/resurrected-web/blob/main/DESIGN.md)); there is no shared package ([web ADR 0002](https://github.com/Project-Resurrected/resurrected-web/blob/main/docs/adr/0002-shared-design-and-switchable-themes.md)). Values were read at web `0851d29`.

From the website's `launcher` theme and shared `--ui-*` styles:

| Token | Value | Use |
| --- | --- | --- |
| `--bg` | `#0a0a0a` | page, sidebar, menus |
| `--panel` | `#141112` | panels and dialogs |
| `--text` | `#fbf8f5` | |
| `--hero-copy` | `#ddd6d3` | body copy; the website's `--muted` |
| `--link` | `#ffc5c5` | links |
| `--focus` | `#ffd0d2` | focus ring |
| `--button` | `#c72d37` | the one red action in a view |
| `--button-hover` | `#ab2029` | |
| `--detail` | `#eb626b` | the website's accent: destructive items, status dots, a release's tag |
| `--line` | `#272626` | neutral borders and dividers |
| `--edge` | `#6f6e6d` | outline of a quiet button, 3:1 |
| `--control` | `#0f0d0e` | quiet button |
| `--hover` | `#242122` | hovered or selected row, tab or card |

The launcher's own:

| Token | Value | Use |
| --- | --- | --- |
| `--muted` | `#b1adac` | third text level: dates, status, unselected tabs |
| `--accent` | `#e3353d` | attention dots |
| `--fill` | `#353233` | progress track, badges, hovered quiet button |
| `--raised` | `#1b1819` | cards and hovered sections in Settings |
| `--veil` | `#0000009e` | the dimmed launcher behind Settings |

- **Type (pd2rX)**: all text is in Exocet, the game's face, except file paths, code and the window signs. The fork's own sizes are in `src/pd2rx.css`; the Inter rules below are upstream's.
- **Type**: Inter, the website's file, bundled in `src/ui/fonts` (OFL). Titles are weight 770 at −0.045em, section headings 730 at −0.036em, buttons 700. Everything is in sentence case. Text is at least 12px. Monospace (`Consolas`) is for file paths, file names and code; numbers that change use tabular figures. The extra lines in the logo lockups (PD2R's PROJECT, ERA OF DESTRUCTION, CLASSIC) are art.
- **Corners**: 12px for panels, dialogs, menus, toasts and sidebar tiles; 8px for controls; 6px for rows inside them; pills for badges, switches and the hero label.
- **Surfaces**: a neutral 1px `--line` border. Only what floats (menus, dialogs, toasts, a mark's name) has a shadow. Red means the main action, an error or a risk, never decoration.

## Window

- Frameless with a **seamless title bar**: content runs to the top edge, and the minimise and close controls float top-right over it. There is no title-bar mark or name.
- A fixed size, not resizable (#203): **1600×900**, or **1280×720** when the primary monitor's work area is smaller than that. Like the Riot Client, there is no maximise: no Maximise button, double-clicking the title bar does nothing and Windows maximise (Win+↑, snap to top) is off (#135). Every layout below is checked at both sizes.
- Scrolling pages (Patch Notes) start below the 32px title bar, so their scrollbar never sits under the window controls (#135).
- Closing the window keeps the launcher in the tray, and Quit lives in the tray menu (see [Tray](#tray)).

## Layout

**Sidebar** (113px, on `--bg`), marks only, from the owner's brand sheet:
- The red Project Resurrected swirl at the top, 44px in a 72px slot, above a 72px divider. The name is its accessible name; it is provisional and lives in one swappable place.
- The products' marks in this order: ivory PD/2R with a red X for pd2rX, ice-blue EOD, crimson C. The group is centred between the two dividers at every window height and never closer than 12px to either. Each is about 34px tall (EOD, the widest, 31px) in a 76px tile, 12px apart: the Riot Client's proportion of mark to tile. PD2R, solid and brightest, is drawn at about 27px so the three look equally heavy, and each is centred by eye, not by its box (the C sits half a pixel right). The product's full name is the button's accessible name, and opens beside the mark on hover and keyboard focus.
- Mark states, all in the product's own colour:
  - **Idle**: the mark alone, in full colour.
  - **Hover**: a `--panel` tile, a mark 6% larger, light crossing it once, a short bar at the window's edge and the name.
  - **Selected**: a tile filled with a faint tint of the product's colour, a full 40px edge bar and a glow. It has no outline, so an outline always means keyboard focus. The name does not open on hover: the page shows it.
  - **Focus**: the 2px `--focus` ring around the tile, and the name. **Pressed**: a mark 3% smaller.
- Community links (GitHub, Discord, Ko-fi) are one group at the foot of the sidebar that mirrors its head: a 72px divider, 22px, then three 48px squares 4px apart on the products' axis, with the last mark as far from the bottom edge as the swirl is from the top. The marks are scaled to look equally heavy. Hover is a `--panel` tile and a mark 6% larger, pressed 3% smaller, as on the products.
- There is no Home entry; the launcher opens on a product. D2R Tools does not appear.

**Launcher header** (separate row below the 32px title bar, right-aligned over the main area; #363):
- One round 38px avatar button (the launcher's own person icon; the service sends no picture) sits right-aligned below the native window controls, never in the same row as minimise and close (#437). Its name opens below it on hover and keyboard focus and is its accessible name. It opens a 256px card on `--raised`: a larger avatar, a title and one line, then bold menu rows. Settings is always one of them. The card's text names the menu for screen readers.
- Signed out: named **Account**. Card: **Not signed in**, "Optional. Sign in to show your account's looks in PD2R Standard."; rows **Sign in**, **Settings**. The text names PD2R only: other products don't use the account yet.
- Waiting for the browser: a spinner in place of the icon, named **Signing in…** (or **Cancelling…**). Card: the same title with "Finish in browser"; rows **Cancel sign-in** (`aria-disabled` while cancelling), **Settings**.
- Signed in: a small `--signed-in` green dot on the avatar, which means signed in, not online: the launcher has no presence. Named with the Discord display name, or a neutral **Signed in** when native reports none or it is unusable (#375); never an account id. The hover name is one line, at most 180px, ending in an ellipsis; the card shows a 32-character name in full, on two lines when needed, or **Project account**, over "Signed in". Rows: **Account details ↗** (the website's account page in the browser, a bundled link opened by id like the community links), **Settings**, **Sign out** (while signing out, **Signing out…** and disabled).
- A build without the account service (`unavailable`) renders a gear alone (no dropdown, no account label; [alpha-play-ui.md](alpha-play-ui.md), #328). Its accessible name is **Settings**, which also opens below it on hover and keyboard focus. The gear turns 45° on hover and further while Settings is open.
- When a launcher self-update needs attention, the red dot appears on both the closed avatar and the **Settings** item inside the menu (or on the gear when the account service is unavailable), clearing when Settings opens.

**Sidebar badges**: a small pill on the corner of the product's tile shows progress %, `↑` (update), `●` (running) or `!` (error, on `--button`).

**Product page, Overview tab** (layout E, approved in #20):
- Full-bleed hero art behind the whole main area, under a top, left and bottom gradient.
- **Overview | Patch Notes** is one segmented control, top-centre, on `--frame` (`--bg` at 92%) with a `--line` border. Both tabs are the same width, and a `--hover` thumb slides to the selected one.
- Hero copy sits left at about 44% height: a quiet pill ("Playable alpha"), a **title that is always exactly two lines** (scaling between 30px and 58px, or 50px in the 1280×720 window, instead of wrapping), and one line of description (two for EOD at 1280×720).
- The bottom-left holds the action row. Play is solid red, at least 260px × 60px. Next to it is the 60px `⋯` **Manage** menu (Repair, Clean install…, Open saves folder, Open settings folder, divider, Uninstall… in `--detail`) and one readiness line ("● Ready · alpha 0.4.2 (latest)"). When a secondary button shares the row, the primary narrows to 200px.
- **Notices** sit directly above the action row: a panel with a `--line` border, or a red one for errors.
- The bottom-right holds a text-only news feed of cards stacked vertically ([#139](https://github.com/Project-Resurrected/resurrected-launcher/issues/139)), `clamp(300px, 32vw, 440px)` wide (about 330px at 1024, 410px at 1280). Each card is one link on a `--scrim` panel with a 1px `--line` border and 16px × 18px padding: tag · relative date, a 17px headline with ↗, and the item's optional 14px summary in up to two lines. With three cards only the titles show, so they don't cover Rathma; the summary is then the card's hover text. The hero copy narrows so it stays left of the feed. It has no images and no in-launcher article view. **The feed shows announcements and guides only; release notes live in Patch Notes.** An empty feed renders nothing: no NEWS heading and no placeholder ([#183](https://github.com/Project-Resurrected/resurrected-launcher/issues/183)). Source, format and link rules: `docs/specs/news-feed.md`. On PD2R in a build with a League season, the Alpha League panel sits below the cards in the same column, which scrolls when the window is short ([alpha-play-ui.md](alpha-play-ui.md), #328).

**Product page, Patch Notes tab** (approved in #20):
- Fills the whole main area except the sidebar, with no hero art. It scrolls with a dark scrollbar, and content passes under a solid top fade.
- The state's main action moves top-left at 44px height. There is no Manage button. Secondary buttons, readiness and detail lines are hidden, and progress shrinks to a 250px bar with Cancel.
- If the state has a notice, a red dot on the Overview tab points to it. Notices are shown on Overview only.
- Layout follows the League client's patch notes in structure and feel, with our tokens and no Riot branding (owner design pass, #128):
  - **Banner**: the product's bundled hero art (`src/art`, never a remote image), 260px high across an 880px column, 1px `--line` frame.
  - **Release head**, centred in a 760px column, newest release first: a 36px title in two lines, the product name over "Patch 0.2.0 notes". The patch version drops a leading or trailing status; the status becomes the tag. Then the notes' opening paragraph as the summary (17px), and the meta row: tag (`--detail`: Alpha, Beta or Release) · date.
  - **Table of contents**: one `--panel`, collapsed by default, with a "Table of contents" row and `+`/`−`. Opened, it lists every section heading as a row. Choosing one scrolls smoothly to that section (over 300ms, `--ease-standard`; instantly under reduced motion) and moves focus to its heading. Entries are buttons, because the webview has no links.
  - **Sections**: a 26px heading, then a `--panel` on the same left edge. In the panel: an optional description or `>` quote (quotation marks in `--muted`), a divider, `###` sub-headings (19px) and bullets nested up to three levels (disc, then circle). Body text is 16px at line height 1.65.
- Notes are a Markdown subset (`docs/specs/release-manifest.md`). It is parsed into data and rendered as React text: HTML, links and images are never interpreted, so notes never load an image. The only remote image is the optional `release_notes_header_image` banner (#179), whose hosts `img-src` lists; it falls back to the hero art when absent or failing to load.
- The installed release's notes ship with it and display offline. Newer releases offline show "Patch notes for newer releases need a connection. Retry".

**Rules for both tabs:**
- **A product the cached feed offers no release of, and that isn't installed** (`ProductState.coming_soon`) shows no tabs. It gets only the Coming soon ribbon, the description and **Follow for updates on Discord ↗**, which opens the bundled project Discord directly (#135), with no install, date, signup or account. The page appears by itself once the feed offers a release.
- **Default tab**: Overview. The first launch after an update installs opens Patch Notes once, on the new release.

**Settings** (concept C, a dialog after the Riot Client's; it replaced layout B of [#19](https://github.com/Project-Resurrected/resurrected-launcher/issues/19)):
- A dialog over the page it was opened from, which stays as it was under a blurred `--veil`. It is up to 1240px × 820px, at least 48px from the window's sides and 40px from its top and bottom, so the title bar stays in reach. The ×, Esc and a press outside it close it, and focus returns to the control that opened it.
- It is `--control`, with a 278px section list on the left and one section on the right: a title with the product's mark (the swirl for the launcher's own sections), a scrolling body and the line "Changes are saved automatically." Rows fade out at the body's edges while there is more to scroll to.
- Type scale and contrast (#135): body 16px in `--text`; row labels and section tabs 16px (unselected tabs in `--muted`); hints, notes and notices 15px in `--hero-copy`; the section's title 22px and "Settings" 30px; a group's label is 13px capitals. Each group is one `--raised` card with hairlines between rows. A `--hover` thumb with a red bar at its edge slides to the selected tab.
- The section list holds the tabs **PD2R · EOD · Classic**, a divider, then **Launcher · Troubleshooting**, and opens on the product last shown. One section shows at a time, and each row has a label, a hint and a right-hand control.
- **One tab per product**. Nothing in it changes another product.
  - **Game installation**: the D2R location with its store and build, and "Change…", which opens the location dialog for that product. Choosing a location moves nothing. When other products use the same folder, the row names them and says only this product moves.
  - Browsing to a folder without `D2R.exe` shows an inline error, and a notice reports the recheck result.
  - While the game runs, the control is disabled with "Quit the game to change this"; while an operation runs, with "Wait for the update to finish" ([#272](https://github.com/Project-Resurrected/resurrected-launcher/issues/272)).
  - **PD2R folders** (EOD, Classic): saves, settings and filters, the product's plugins ("Loads only with PD2R"), and **Global plugins** of its D2R folder ("Loads for every product in this D2R folder"). Before the product is installed only Global plugins has a button.
  - Opening a missing plugins folder for the first time creates it. A failure shows a red toast and never asks for administrator rights.
  - A note says where plugins are allowed: offline and in direct TCP/IP co-op.
- **Launcher → Startup**: **Start with Windows** switch, off by default, which opens to the tray.
- **Launcher → Updates → Launcher version** (#28): the version and its update status, with **Check for updates**. When an update is ready or has failed, the control becomes Restart to update or Try again (see [Launcher self-update](#launcher-self-update)).
- **Launcher → Updates → Download launcher updates automatically** (#28): switch, on by default. Hint when on: "Updates download in the background and install when you restart or Quit." Hint when off: "You'll be told when an update is available. Nothing downloads until you choose Download."
- **Troubleshooting**:
  - "Export diagnostics" on a product page opens Settings on this tab ([#272](https://github.com/Project-Resurrected/resurrected-launcher/issues/272)).
  - "Export diagnostics…" opens a review dialog: the full report text, a never-included list, the Windows user name replaced by `<you>`, and an optional launcher-log checkbox.
  - The launcher log is `launcher.log` in app-local data (`%LOCALAPPDATA%\com.brodiablo.pd2rx.launcher`), written in release builds too: a line at every start, state file problems, and failures that have no other trace (startup recovery, catalog refresh, launcher update download or install, the first-close notice). It is rotated to `launcher.log.1` at 1 MiB. The report includes its last 64 KiB, redacted ([#125](https://github.com/Project-Resurrected/resurrected-launcher/issues/125)).
  - "Save as file…" shows a toast with "Show in folder". Nothing is sent.
  - A pointer says Repair is in the product's `⋯` menu.

**Feedback surfaces**:
- **Notice**: explains a state in words, as above.
- **Dialog**: on `--panel` with a `--line` border, or a red one for destructive or risky actions, over a `#000000b3` backdrop.
- **Toast**: bottom-right, 380px wide, text 17px with 15px actions (#138). Information is muted and auto-dismisses; errors have a red border and stay until dismissed. A closing toast fades and drops 8px over 140ms ease-in, and is inert meanwhile; under reduced motion it leaves at once ([#156](https://github.com/Project-Resurrected/resurrected-launcher/issues/156)).
- **Outcome feedback is short and stale-proof** ([#156](https://github.com/Project-Resurrected/resurrected-launcher/issues/156)): player-facing copy never shows a full path or a `\?\` prefix; an Open action opens the folder instead. An operation's failure toasts and the clean-install notice clear when a newer operation on that product starts. A failure that arrives before its own start answers stays.
- **Busy actions** (#138): from the click until the result or dialog arrives, the chosen button keeps the disabled look and shows a small round spinner beside its unchanged label (`aria-busy`). Every other action in its group is `aria-disabled` (still focusable). A second click sends nothing. A request counts as answered only when its effect shows: the product state shows the operation running, the uninstall outcome report arrives (the Uninstall confirm stays busy until then), or the launcher reports its next self-update phase. An outcome that arrives before the start answers ends the wait at once. As a safety net, busy never lasts more than 2 minutes without an answer. The product's pending action is kept per product, so leaving the page and coming back mid-request keeps it busy. This covers the product actions and the `⋯` Manage menu, Settings folder buttons, the location dialog, and the launcher self-update Download, Try again and Restart to update.
- **Error copy** ([#272](https://github.com/Project-Resurrected/resurrected-launcher/issues/272)): every failure toast (operation outcomes, failed actions, tray requests, Settings) is player wording chosen by error code (`operationFailureText` in `format.ts`); Rust's message is never shown, and insufficient_space shows its sizes ("2.0 GB needed, 1.0 GB free"). Update or Install that finds edited files or settings (`conflicts`) opens the Clean install consent dialog with an explanation instead of starting.
- **Dialogs open on the click**: a consent dialog that needs an inspection (Clean install, Uninstall) opens at once with a spinner and "Checking…" line in place of its body; its confirm button waits until the inspection answers. Not now closes it meanwhile, and the page's actions are free again at once. Update inspects first (busy) because only the answer says whether edited files or settings need Clean install. There is no save compatibility warning or acknowledgement before Install, Update or Clean install ([#350](https://github.com/Project-Resurrected/resurrected-launcher/issues/350)).

## Tray

Variant A (plain menu), approved in [#27](https://github.com/Project-Resurrected/resurrected-launcher/issues/27). Variants B (status menu with notifications) and C (launcher-styled flyout) are kept on the prototype branch for the record only.

- **Icon**: the swirl at 16px, simplified so it survives at that size, plus one overlay per state:
  - Idle: no overlay.
  - Update available: `↑` on an accent square, bottom-right.
  - Game running: a white dot, bottom-right.
  - Progress: a bar along the bottom edge in accent over `--line`, filled to the %.
  - Error: `!` on a `--button` square, bottom-right.
  The icon sits on its own dark square, so it reads on both dark and light taskbars. Windows 11 puts new icons in the ⌃ overflow by default, and the launcher does not try to change that.
- **Tooltip**: "Project Resurrected", then one line per listed product, "PD2R: <status>" (for example "Ready · alpha 0.4.2 (latest)" or "Downloading alpha 0.4.2 · 52%").
- **Left-click**: opens the window, restoring and focusing it if it is hidden or minimised. It never hides the window.
- **Right-click**: a native Windows menu that follows the system theme:
  1. **Open Project Resurrected** (bold, the default item)
  2. separator
  3. For each installed product, or PD2R when none is installed, the action for the state, naming the product: Play PD2R · Update PD2R and Play 0.4.1 · a disabled "PD2R is running" · a disabled "Downloading PD2R · 52%" and Cancel download · Try again and Show what happened (opens the window).
  4. separator
  5. **Quit**
- Tray actions don't open the window, except Show what happened.
- **Closing the window** hides it to the tray. The first close ever shows one Windows notification: "Still running in the tray. Downloads and update checks carry on here. To exit, right-click the icon and choose Quit." There are no other tray notifications in v1.
- **Start with Windows** starts in the tray only: no window and no notification.
- **Quit**:
  - Idle, update available or error: exits at once.
  - Game running: the launcher exits and the game keeps running.
  - Downloading: the window opens on a dialog, "Quit while PD2R is downloading?", with **Cancel download and quit** and **Keep downloading**. The installed release stays playable.
  - Final application (`applying`, `cancelling`): Quit is not designed; the default is the same dialog, and quitting waits for the safe stop.

## Launcher self-update

Variant C (toast, then a dot on Settings — moved to the top-right Account/Settings menu and its Settings item in #363), approved in [#28](https://github.com/Project-Resurrected/resurrected-launcher/issues/28). Variants A (sidebar block) and B (titlebar chip) are kept on the prototype branch for the record only. Updates are signed Tauri updates ([ADR 0003](../adr/0003-tauri-with-signed-launcher-updates.md)). The notice never enters a product's hero, notice or action row.

- **Download** happens in the background with no notice. Settings → Launcher shows "Downloading 1.3.0 · 38%".
- **Automatic downloads off**: the launcher still checks for updates. When one exists, an information toast, "Launcher 1.3.0 is available", offers **Download**, **What's new** and **Later**, and Settings → Launcher shows **Download** in place of Check for updates. After Download, the flow is the same as above.
- **Ready**: an information toast, "Launcher 1.3.0 is ready", with **Restart to update**, **What's new** and **Later**. It does not auto-dismiss. Later closes it and puts a red dot on the top-right Account/Settings menu trigger and its **Settings** item (or on the gear when the account service is unavailable) until the update installs or the player opens Settings (#363).
- **Install** happens on Restart to update, or the next time the player quits the launcher (tray Quit or the window's Quit, #113). Both check the kept installer's signature again first. Quit installs without relaunching the launcher. Quit is refused while an operation runs, so it never installs during an install transaction. While a game runs, Quit still exits but leaves the update kept for a later Quit or Restart to update.
- **Held restart**: while a product is running or any of its operations is in progress, Restart to update is disabled and the text says why, naming the operation: "Restarts after you quit PD2R", or "Restarts after PD2R finishes downloading" (install, update, clean install), "…finishes repairing", "…finishes uninstalling" or "…finishes setting up" (adopt). The ready toast adds what Quit does meanwhile. While a game runs, Quit closes the launcher without installing, and the update stays ready ("Quitting the launcher while PD2R runs doesn't install it; it stays ready for later"). While an operation runs, Quit itself waits, so the toast says "After that, it also installs when you Quit".
- **Restarting**: the main area shows the mark, "Updating the launcher…" and "Back in a few seconds." When Quit installs the update instead, the second line is "The launcher closes now. Start it again whenever you like.", because Quit doesn't relaunch.
- **Updated**: after the restart, an information toast "Updated to launcher 1.3.0" with **What's new**, which auto-dismisses.
- **Failures** use the error toast, which stays until dismissed. Later leaves the Settings dot. The current launcher always keeps working.
  - Download failed: "Couldn't download the launcher update", with **Try again**.
  - Signature check failed: "Launcher update rejected", saying the update was deleted and nothing was installed, with **Export diagnostics**.
- **Tray**: no self-update item or notification in v1.

## Journey states

Every state keeps the hero, ribbon, title and description. The state appears in the action row, a notice or a dialog ([#18](https://github.com/Project-Resurrected/resurrected-launcher/issues/18) has the full treatment of each).

| State | Key | Treatment |
| --- | --- | --- |
| D2R not found | `d2r-missing` | "Locate D2R", a red dot with "wasn't found on this PC", and a notice to choose the folder with `D2R.exe`. Nothing is moved or copied. |
| Choose D2R location | `d2r-choose` | Dialog with a radio list of detected installations (path, store, build, and the products installed there) and "Browse for another folder…". The choice is remembered and can be changed in Settings. |
| Loader not ready | `loader-missing` | "Get D2RLoader" opens the official page for the release's loader pin in the system browser (see below), plus "Check again". The notice says D2RLoader is missing, or names the found version, and lists the versions this release allows; for a page on Nexus Mods it adds "under Old files". When an allowed version's bytes don't match the release's pinned official file (`loader_modified`, [#148](https://github.com/Project-Resurrected/resurrected-launcher/issues/148)), it says "D2RLoader.exe doesn't match the official D2RLoader 1.3.1-beta download, so it may be damaged or changed" and asks the player to reinstall it from the official page. The launcher never downloads or runs the loader installer ([#60](https://github.com/Project-Resurrected/resurrected-launcher/issues/60)). |
| Loader another product needs | `loader-missing` | The D2R folder's loader is not one this product allows, but another installed product there needs it (`loader_guidance.needed_by`): "Choose another D2R folder…" is primary and "Get D2RLoader <version>" is outlined. The notice says to keep this folder for the other product and use a second copy of the D2R folder. One D2R folder holds one D2RLoader. |
| Ready to install | `install` | "Install", plus the release, download size and free space needed. When some of the release's files are already in the product folder and none differ, the line also says how many are missing; Install adds only those ([#126](https://github.com/Project-Resurrected/resurrected-launcher/issues/126)). |
| Existing install to adopt | `adopt` | Nothing installed by the launcher, but the product folder already holds every file of the offered release: "Adopt" replaces Install, with "alpha 0.4.2 is already in your game folder · Adopt uses it without downloading". Adopt writes only the launcher's record ([#126](https://github.com/Project-Resurrected/resurrected-launcher/issues/126)). |
| Clean install finished | — | After a clean install, a notice above the action row: "**Clean install finished.** Your previous files were backed up." with **Open backup** (opens the newest backup folder) and **Dismiss**. No path is shown. It clears when another operation on the product starts ([#156](https://github.com/Project-Resurrected/resurrected-launcher/issues/156)). |
| Existing install that differs | `clean-install` | The product folder holds files that differ from the offered release (an older version, or changed managed files), so Install would be refused: "Clean install…" replaces Install, with a warning line "The PD2R in your game folder isn't alpha 0.4.2 · older or changed files". It opens an accent-topped consent dialog: the whole folder is moved aside as a backup in `mods` and never deleted, edited settings are carried forward (listed), a count of files that stay only in the backup, and saves, D2R, D2RLoader and other products aren't touched. "Clean install" or "Not now" ([#126](https://github.com/Project-Resurrected/resurrected-launcher/issues/126)). |
| Install progress | `downloading` | A progress bar replaces Play: label, %, size, speed and time left, with "Cancel". The sidebar badge shows the %. After the download, each step before any game file changes shows its own label and measure, never the download's: "Unpacking alpha 0.4.2" (% of the archive unpacked) with "Your game folder hasn't changed yet", then "Checking alpha 0.4.2" with "Checked 12,480 of 29,756 files" ([#307](https://github.com/Project-Resurrected/resurrected-launcher/issues/307)). |
| Final application | `applying` | Each step with the % of files it has done: "Backing up current files", "Installing files", "Keeping your files" ("Removing files" for uninstall), then "Checking installed files"; "Cancel safely" plus "Cancelling now waits until it's safe to stop, or rolls back", and a cancel during the check rolls back. Once the record is committed, "Finishing up" with "Almost done · too late to cancel" and Cancel disabled. A failed step rolling back shows "Restoring the previous files" with "Don't close the launcher" and Cancel disabled ([#307](https://github.com/Project-Resurrected/resurrected-launcher/issues/307)). |
| Unmeasured step | — | A step that has not reported a measure yet shows an opaque segment sweeping the bar, no %, and a `…` badge; never a percentage carried over from an earlier step. Under reduced motion the bar is full and striped ([#307](https://github.com/Project-Resurrected/resurrected-launcher/issues/307)). |
| Safe stop | `cancelling` | A striped bar, "Stopping safely…", "Restoring the previous files. Don't close the launcher.", and Cancel disabled. |
| Ready | `ready` | Play, `⋯`, and the readiness line. |
| Update vs play installed | `update` | "Update" (primary) next to "Play 0.4.1" (outlined), plus an `↑` badge. |
| Blocked prerequisites | `blocked` | Play disabled, "Check again", and an error notice with the reason, recovery steps and "How to fix". `!` badge. When a loader the installed release doesn't allow is allowed by the recommended release, the `update` row shows instead (Update, `⋯`, a notice). While recovery is pending (`recovery_required`), Check again reports why recovery failed (Explorer windows open in the folder, or the game running), "Export diagnostics" is offered, and `⋯` Repair, Clean install… and Uninstall… are disabled ([#267](https://github.com/Project-Resurrected/resurrected-launcher/issues/267)). |
| Running, another product | `running` | The launcher started another product from the same D2R folder: Play is disabled with "PD2R is running from the same D2R folder · Quit it to play EOD", and this product has no `●` badge. |
| Running | `running` | Disabled panel-coloured "Playing" with a pulsing dot, `⋯`, "Started 12 min ago · Repair and updates wait until you quit", and a `●` badge. When the start time is unknown (the process listing failed) the line reads "Can't tell whether D2R is running · Check again" ([#272](https://github.com/Project-Resurrected/resurrected-launcher/issues/272)). The `⋯` menu stays: the folder items work, and Repair, Clean install… and Uninstall… are `aria-disabled` (still focusable) with "Quit PD2R first" under each ([#156](https://github.com/Project-Resurrected/resurrected-launcher/issues/156)). |
| Startup failure | `startup-failed` | "Try again", "Repair", "Export diagnostics" and `⋯`, with an error notice giving the exit code and next steps. When an update is available, the `update` row shows instead, with the same notice above it ([#267](https://github.com/Project-Resurrected/resurrected-launcher/issues/267)). |
| Repair | `repair` | Progress with files checked and to restore, and "saves and edited filters are kept". |
| Repair didn't finish | `repair-needed` | A Repair was ended (launcher killed, failure or cancel) before it committed, so readiness is `repair_needed` until one finishes ([#155](https://github.com/Project-Resurrected/resurrected-launcher/issues/155)): solid "Repair", ghost "Update" when a newer release is offered, ghost "Play <version>", `⋯`, and an error notice that files may be missing or damaged. `!` badge. |
| Manage menu | `manage` | `⋯` open: Repair, Clean install…, Open saves folder, Open settings folder, then Uninstall…. |
| Uninstall | `uninstall` | Red-bordered dialog: removes PD2R's files only; when changed release files exist it says "N changed files move to a backup folder next to the PD2R folder." **Kept:** saves and settings with path and Open. **Not touched:** D2R, D2RLoader and other products. Once it succeeds, the dialog becomes a short result: "PD2R was uninstalled" and "Your saves and settings were kept.", plus "N files stayed in the PD2R folder: your edited settings and files the launcher didn't install." when any stayed, with **Done**, **Open saves folder**, **Open PD2R folder** (the product folder) when files stayed and **Open backup folder** when this uninstall made one. Managed files that differ from the release are not left behind: they move to a labelled backup beside the product folder (the clean-install backup naming); only edited shipped defaults and files the release doesn't list stay (#266). No file lists ([#156](https://github.com/Project-Resurrected/resurrected-launcher/issues/156)). |
| Offline | `offline` | Play still works: "Offline · alpha 0.4.1 verified · can't check for updates". The news feed reads "News needs a connection. Retry". When the catalog failed for another reason the line says that instead of Offline ([#272](https://github.com/Project-Resurrected/resurrected-launcher/issues/272)): "A launcher update is needed for the latest PD2R · Settings → Launcher → Check for updates", or "The latest PD2R release information couldn't be read · Try again later". |
| Offline, never installed | `offline-empty` | No release to offer: Install is replaced by "Can't reach the release catalog" (or the same launcher-update and unreadable-release lines as Offline) with "Try again" (refreshes the catalog). Nothing is downloaded or installed until it loads. |
| Coming soon | `coming-soon` | Ribbon, description and "Follow for updates on Discord ↗"; no tabs. |

**Loader page** ([#320](https://github.com/Project-Resurrected/resurrected-launcher/issues/320)). `game::loader_setup::download_page` picks it from the `compatibility` pin of the installed (else offered) release, so a new pin needs no launcher change. The frontend sends only the product ID, never a URL.

| Pin | Page |
| --- | --- |
| One exact version, 1.4 or later | `https://github.com/D2RLoader/D2RLoader/releases/tag/v<version>` |
| Exactly 1.3.1-beta (EOD, Classic) | `https://www.nexusmods.com/diablo2resurrected/mods/1119?tab=files&file_id=6442`, its file under Old files |
| Other versions or series before 1.4 | `https://www.nexusmods.com/diablo2resurrected/mods/1119?tab=files` (GitHub has no releases that old, and D2RLoader's website offers only the latest) |
| A series, or several versions | `https://github.com/D2RLoader/D2RLoader/releases` |

## Motion

Subtle only, with no video and no hero rotation: the hero changes only when the player picks a product.
- **Timing** is the website's: hover, press and everything that leaves takes 140ms; dialogs, menus, tabs and toasts arrive in 205ms; hero art and progress take 300ms. Entering and hover use `--ease-out` (`cubic-bezier(.22, 1, .36, 1)`), leaving uses `--ease-in`. Nothing bounces.
- Dialogs and menus fade and scale from 98%; a menu also moves 5px away from its button. A tab's panel slides in 8px from its side and stays opaque. A new action row lifts 6px.
- Settings is solid throughout: it unfolds from the gear over `--dur-glide` while its sections and groups settle into place one after the other, and folds back in 205ms. Only the veil behind it fades. A section arrives 14px from the side its tab is on, and its mark turns upright.
- Sidebar marks settle over `--dur-glide` (480ms), with the same easing. Choosing a product glides the edge bar to it. The swirl turns a third of a turn on hover, over 960ms, and light crosses a mark in the same time. Nothing in the layout shifts. Under reduced motion each state shows at once, with no size change, turn or light.
- Buttons change colour on hover without moving, and dip to 98.5% while pressed.
- Progress width transitions over 300ms. The running dot pulses on a 1.6s cycle.
- A busy button's spinner (a 14px ring, three quarters drawn) turns once every 800ms (#138). Under reduced motion it stays still.
- A closing toast fades and drops 8px over 140ms ease-in ([#156](https://github.com/Project-Resurrected/resurrected-launcher/issues/156)).
- Switching tabs and ordinary scrolling are instant. A table-of-contents jump in Patch Notes scrolls smoothly over 300ms with `--ease-standard` (#231); under reduced motion it jumps.
- No text in the window can be selected by dragging or double-clicking (`user-select: none` on `body`); text inputs stay selectable (#230).
- **Under `prefers-reduced-motion: reduce`, every animation and transition is off.** The running pulse becomes a static dot, and progress bars jump to their value.

## Accessibility

Target **WCAG 2.2 AA**: 4.5:1 for text, 3:1 for large text (24px, or 18.66px bold) and UI components. Measurements: [launcher shell contrast](../research/launcher-shell-contrast.md).
- Every text token passes on `--bg`, `--panel` and `--hover`, as do white on `--button` (5.44) and on `--button-hover`; `src/gate/contrast.gate.test.ts` measures them. A quiet button's outline is at least 3:1.
- Over the hero art, measured against the pixels behind each line at both window sizes: PD2R and Classic pass everywhere. On EOD less than 0.5% of the area behind a line is below the target, where a spark or a lit edge passes behind a letter.
- Hero art has no visible credit line. Each hero has an accessible name (e.g. "Reign of the Warlock key art (official D2R promotional art)"). The art credit is not shown in the launcher.

**Keyboard and focus** (drafted in #20; check them in implementation):
- Tab order: window controls (minimise, close) → account/settings menu → sidebar → tabs → main action and its row (or the Patch Notes action) → main content → news feed → Wheel of Fate and wiki cards.
- Arrow keys move within the sidebar list, the tab list and open menus. Enter and Space activate. The vertical Settings section list takes ← → as well as ↑ ↓ (#127).
- Esc closes the open menu or dialog, the topmost first.
- Dialogs trap focus, take Tab and Esc even when a disabled or removed control has dropped it, and return it to the control that opened them. Menus return focus to the control that opened them (`⋯` or the account/settings menu trigger).
- Every focusable element shows the 2px `--focus` ring at a 3px offset, at once: it never animates. Selection is a fill, never an outline. The window controls use an **inset** ring, because an outset ring is clipped at the window's top edge.
- Tabs use `tablist`/`tab`/`tabpanel` roles. The Overview attention dot has an accessible label ("needs attention").
- Disabled controls keep their visible label and explain why next to them (e.g. "Quit the game to change this").

## Artwork

Official D2R promotional art, © Blizzard Entertainment, **never presented as mod gameplay**. The images match resurrected-web's hero set and are bundled in `src/art` as optimised WebP ([#165](https://github.com/Project-Resurrected/resurrected-launcher/issues/165)). The launcher shows no credit list (#199).

| Product | Image | Framing |
| --- | --- | --- |
| pd2rX | Its own painting: a ruined cathedral under a full moon with Mendeln, Uber Diablo, Rathma and Lucion | `100% center`, cover |
| EOD | Assassin and Druid art, 2048×863 ([#262](https://github.com/Project-Resurrected/resurrected-launcher/issues/262)) | `2% 0%`, `cover` |
| Classic | The five original classes around the portal, set at 88% to the right of a 1660×1080 black canvas | `100% 45%`, cover |

The sidebar marks are vector tracings of the owner's brand sheet, one transparent SVG each in `src/art/mark-*.svg`, in the `--mark-*` colours of `src/tokens.css`.

Source URLs are in the prototype's `src/data.js`. The real app **bundles or caches** the art instead of hotlinking it, so heroes still show offline.

**Release gate:** no licence covers using this art in a third-party launcher. Before a public release, either get permission or replace the art.

## Not specified

Each item has a default to build to unless a later decision replaces it.

| Gap | Default |
| --- | --- |
| First-run onboarding | No separate onboarding; use the inline states `d2r-missing`, `d2r-choose` and `loader-missing`. |
| Splash or loading screen | None. The window opens on the last product, or PD2R. |
| News feed size | Up to three items, newest first. Offline and empty lines as above. pd2rX adds fixed Wheel of Fate and wiki cards under it. |
| "Reset player settings" | Not designed. It must be separate from Repair ([#5](https://github.com/Project-Resurrected/resurrected-launcher/issues/5) Q9). |
| Clean-install recovery for unrecognised files | Before anything is installed: `clean-install` above. With a release installed (an update that meets unrecognised files): not designed; use the `blocked` notice treatment. |
| Patch Notes contrast and keyboard checks | Not measured. Check them against the targets above during implementation. |
