# News feed (`news.json`)

The product page's news feed (bottom right, `docs/specs/launcher-ui.md`) reads one launcher-owned file, `news.json`. Decided by the owner on [#80](https://github.com/Project-Resurrected/resurrected-launcher/issues/80):

- It is separate from the release feed. The release feed, schema 3 (`docs/specs/release-manifest.md`) and the d2rAI-toolkit packager are unchanged.
- One file serves every product. It is an asset of the launcher repo's mutable `catalog` release (next to `feed.json`), so the launcher reads `https://github.com/Project-Resurrected/resurrected-launcher/releases/download/catalog/news.json` (`app::news::DEFAULT_NEWS_URL`, [#162](https://github.com/Project-Resurrected/resurrected-launcher/issues/162)). Launcher releases never touch it. pd2-resurrected is unchanged.
- The owner (or the orchestrator on the owner's behalf) updates it at any time, with no launcher release, from the browser: on GitHub open `news/news.json`, click the pencil (Edit this file), make the change, then **Commit changes** to `main`. The **Publish news** workflow (`.github/workflows/news.yml`, [#167](https://github.com/Project-Resurrected/resurrected-launcher/issues/167)) runs on that push (or by hand from the Actions tab): it checks the file with the launcher's own parser (the `published_news_parses` test) and, only if it passes, uploads it to the `catalog` release as `news.json`. The next `get_news` reads it. An invalid file fails the workflow and the published feed stays as it was. The workflow touches no other release and never marks `catalog` as latest.
- There is no cache, on disk or in memory: every `get_news` downloads the file again. Offline, or a missing or invalid file, reads "News needs a connection. Retry".

## Format

```json
{
  "schema_version": 1,
  "items": [
    {
      "product_id": "pd2r",
      "kind": "announcement",
      "title": "TCP/IP co-op testing weekend",
      "summary": "Two days of open direct co-op games on the alpha.",
      "published": "2026-11-01",
      "url": "https://discord.com/invite/KWGqVxmpDR"
    }
  ]
}
```

`fixtures/news/valid.json` is a complete example.

| Field | Rule |
| --- | --- |
| `schema_version` | `1`. Any other value rejects the file. |
| `items` | At most 50 items, across all products and kinds. |
| `product_id` | A catalog product id (`pd2r`, `project-09`, `project-classic`), by the catalog's rule: 1 to 64 of `a-z 0-9 . _ -`, starting with a letter or digit. Items for other products are ignored. |
| `kind` | `announcement` (tag "Announcement") or `guide` (tag "Guide") are shown. `release_notes` and any other kind are dropped, because Patch Notes owns release notes. |
| `title` | Plain text, 1 to 120 characters after trimming. No control or bidirectional-override characters. It is never parsed as HTML. |
| `summary` | Optional short description shown under the title ([#139](https://github.com/Project-Resurrected/resurrected-launcher/issues/139)). When present, the same rule as `title` with 1 to 200 characters. The feed shows two lines at most. |
| `published` | `YYYY-MM-DD` or `YYYY-MM-DDTHH:MM:SSZ` (UTC), a real date from 2000 on. |
| `url` | At most 512 characters, `https` on a public host (the release feed's rule: no port, user info, IP literal or dot segment) and the host is exactly one of `github.com`, `discord.gg` or `discord.com`. Add `projectd2r.com` once the website is hosted. After the host, only ASCII `A-Z a-z 0-9 - . _ ~ / ? # [ ] @ ! $ & ' ( ) * + ; = %`: no comma (explorer.exe splits on commas), quote, backslash, space, `^`, `` ` ``, `|`, `<`, `>`, `{`, `}` or non-ASCII. Percent-encode anything else. |

Unknown fields are ignored. Any other invalid item rejects the whole file. The file is at most 64 KiB; the download stops at the cap.

The feed shows a product's first three items, newest first. A date-only `published` sorts as the start of its day (UTC), and items with the same instant keep file order. The webview receives tag, title, summary and date only. Links stay native: `open_news_link(product_id, index)` opens entry `index` of the latest-started `get_news` reply for that product through `explorer.exe`, after checking the URL against the same rule again. The frontend likewise shows only its latest request's reply, so overlapping requests (a Retry during a fetch) cannot shift an index. A refused open shows its error and reloads the feed. No remote HTML or image is ever rendered, and remote content gets no command or capability.

## "About <product>"

`open_product_page(product_id)` opens a page from `src/products.json`, which Rust bundles at build time (`include_str!`) and the frontend imports, so there is one table. It is never fetched. Every listed product has one, its GitHub repository. No page shows the button today. A product without a release shows **Follow for updates on Discord ↗**, which calls `open_community_page()` directly: it takes nothing and opens the project Discord bundled in Rust (`COMMUNITY_URL`, `https://discord.com/invite/KWGqVxmpDR`, checked by the link rule) (#135).
