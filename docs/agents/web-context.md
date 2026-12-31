# Shared website decisions

The website lives in [resurrected-web](https://github.com/Project-Resurrected/resurrected-web). Its [project context](https://github.com/Project-Resurrected/resurrected-web/blob/main/docs/agents/project-context.md) is the entry point for web decisions; this page holds only what a launcher change needs.

- **Names**: the website's [`branding.json`](https://github.com/Project-Resurrected/resurrected-web/blob/main/branding.json) holds the current display names, and they are provisional. The mod is **Project Diablo 2: Resurrected**; never use PD2Resurrect as a public name. **Project Resurrected** is the provisional umbrella. The launcher's copies are in `src/products.ts`. A name change never renames repositories, installed paths or releases.
- **Look**: the owner wants the launcher to match the website. The [website design standard](https://github.com/Project-Resurrected/resurrected-web/blob/main/DESIGN.md) sets type, colour, corners and motion; the [launcher UI spec](../specs/launcher-ui.md) records the values the launcher uses and what is its own. There is no shared UI package, so a change to the website's tokens is copied here by hand.
- **Discord**: the launcher's invite link is `COMMUNITY_URL` in `src-tauri/src/app/news.rs`. The website links the same invite; change both together.
- **Ownership**: the launcher's glossary, ADRs and specs decide launcher behaviour, accounts on this device, installs and plugins. The website's directory of tools is documentation, not a plugin catalog ([ADR 0004](../adr/0004-manual-plugins-allowed-in-direct-coop.md)).

When a change affects both repositories, link its issue or PR from both and update the one document that owns the decision instead of copying it.
