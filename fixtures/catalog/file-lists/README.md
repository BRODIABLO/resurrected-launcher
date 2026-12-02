# Shared schema-5 file-list fixtures

These fixtures accompany the [schema-5 contract](../../../docs/specs/release-file-lists.md). All products and URLs are synthetic. File-list, manifest and feed pointer hashes are real. Archive digests and compressed sizes are fixture values. Use the matching [schema-4 listings](../packs/README.md) to test membership for the three synthetic depot releases, or build generated archives for end-to-end tests.

| Fixture | Purpose |
| --- | --- |
| `valid/sequence-r1.json` | Pack-only baseline for `synth-depot`. The inventory, ownership and archive pins match the schema-4 baseline. |
| `valid/sequence-r2.json` | Changes only the `layouts` list. One edit, one deletion. |
| `valid/sequence-r3.json` | Changes two art lists. A direct update from r1 still uses the layouts list from r2's tag. |
| `valid/policy-only-r4.json` | Same list and archive pins as r3. A former managed path becomes a shipped default and has a previous-default hash. |
| `valid/packs-and-archive.json` | The baseline with the optional complete archive. |
| `valid/companion.json` | A second schema-5 product uses an identical core list from a different URL. Its release ID matches r2's, with a different install root, save folder, archive and ownership policy. |
| `valid/mixed-feed.json` | Recommends r2, the companion, `inline-schema4.json`, and `legacy-schema3.json`, with distinct mod and save folders. The schema-4 fixture has its own synthetic archive for `mods/InlinePacks`. The schema-3 copy keeps its bytes stable on all checkouts. |
| `valid/migration-schema3.json`, `valid/migration-schema4.json` | Alternative installed baselines for `synth-depot`. Each has r1's inventory and the same mod and save folders as r2. Recommend schema-5 r2 to exercise a layout edit and managed-file removal. In a separate run, inject a failure during the update and verify restoration of the baseline's release record and files. |
| `lists/files-<content_id>.json` | One exact file-list body for each unique pack membership in the sequence. Route fixture URLs by descriptor or serve copies under their declared filenames. |
| `encoding-vectors.json` | Exact UTF-8 JSON carried in `utf8_json`, byte size, raw SHA-256 and the unchanged schema-4 content ID. Includes a zero-byte member, UTF-8 sorting across the UTF-16 boundary, and two valid core encodings that share the same content ID and differ in raw SHA-256. |

The fixture minimum launcher version, `0.3.0`, is a test input. The first production version is a release decision. The [schema-4 identity vectors](../packs/identity-vectors.json) remain the shared reference for the logical content ID.

## Rejection cases

The baseline is r1. Except where the byte pin itself is under test, pin the served bytes to isolate the intended error. When altering a compact manifest behind a fixture feed, repin the manifest in the feed as well.

| Case | Fixture or mutation | Expected rejection |
| --- | --- | --- |
| Strict JSON | Replace the core list with `invalid/duplicate-key.json` or `invalid/unknown-field.json`, updating its byte pins. | Invalid metadata before inventory assembly. |
| Content identity | Replace the core list with `invalid/identity-mismatch.json` and update the byte pins. Keep the original pack content ID and asset basenames. | The byte pin, count and total all match. The computed member identity fails. |
| Cross-pack path conflicts | Substitute `invalid/case-collision.json` or `invalid/ancestor-collision.json` for the layouts list. Recompute its content ID and byte pins and update both asset basenames. The file sizes and counts stay the same. | Both packs validate individually. The combined inventory fails. |
| Declared empty directory | Replace r1's `empty_dirs` with `["d2rloader/config"]`. | The combined inventory fails. |
| Ownership and settings | Give a nonmember a shipped-default override, repeat one with different case, or remove r1's default override while leaving its required setting. | Invalid release ownership or invalid setting reference. |
| Size or digest mismatch | Serve a truncated body or change bytes without updating the descriptor. Repeat with the bad bytes placed at the expected cache path. | Discard the cache hit. With no verified replacement, resolution fails before any live change. |
| Missing list | Have the source return a missing response for layouts. Repeat with the source offline. | Missing verified local bytes block the operation. A verified cache hit is usable offline. |
| Metadata bounds | Test each limit and limit-plus-one in the spec. Include a declared aggregate above the cap made up of individually valid references. | Refuse oversize metadata and avoid list requests when descriptor preflight fails. |
| Shape and launcher version | Add top-level `files: null`, remove a pack's list descriptor, or validate with launcher 0.2.0. | Reject the invalid shape or require a launcher update, respectively. |
| Same content ID, different encoding | Seed the cache with the canonical core bytes. Pin the descriptor to the alternate encoding vector. | Fetch or read the alternate exact bytes. The canonical entry cannot satisfy the alternate descriptor. |
| Product isolation | Set the companion's installation root to r1's root with a case change, or to one of its transaction siblings. | Reject before opening a transaction against the conflicting destination. |

Run the independent byte, identity and parity check from the repository root.

```text
py -3 -B fixtures/catalog/file-lists/check_fixtures.py
```

When copying these fixtures into the toolkit, copy the whole folder alongside `packs/` so the checker can verify parity and use the existing pack content identity. Record the launcher repository URL and full merged source commit in a `SOURCE` file next to the copy, as for the schema-4 fixtures. Preserve bytes and update by copying from the launcher source.
