# Release manifest schema 5 with per-pack file lists

The contract for [launcher #304](https://github.com/synpoox/resurrected-launcher/issues/304) was approved in [PR #309](https://github.com/synpoox/resurrected-launcher/pull/309). [Shared fixtures](../../fixtures/catalog/file-lists/README.md) define the byte-level examples for the launcher and [toolkit #380](https://github.com/synpoox/d2rAI-toolkit/issues/380).

## Wire format and compatibility

The feed remains schema 3. A feed can recommend a schema-3, schema-4, or schema-5 manifest independently for each product. Keep [schema 3](release-manifest.md) and [schema 4](release-packs.md) readable with their existing validation, caps and defaults. Schema 5 inherits schema 4, including the optional complete archive (for manual use), `empty_dirs`, compatibility, required settings, release notes, saves and release immutability. The following changes apply only to schema 5.

| Field | Schema-5 rule |
| --- | --- |
| `schema_version` | The integer `5`. |
| `files` | Removed. Reject the key even if its value is `null`. |
| `packs` | Required, non-empty. Use the schema-4 pack fields `name`, `content_id` and `archive`, plus a required `file_list` on every pack. Unique pack names and content IDs within the release. Pack order has no meaning for identity. |
| `packs[].file_list` | The object `{url, size, sha256}`. Apply the archive URL rules including public HTTPS validation on every redirect, no query or fragment on the declared URL, and an exact unescaped URL path suffix `/files-<content_id>.json`. The positive byte length and non-placeholder SHA-256 pin the exact JSON bytes. |
| `shipped_defaults` | Optional array, absent means empty. Each entry is `{path, previous_default_sha256?}` and must identify exactly one member of the combined inventory. Use the existing case-insensitive path key and reject duplicate entries. Each listed file is a `shipped_default`. All other inventory members are `managed`. The previous-hash list has the schema-3 rules. Required settings and the loader save-format setting must still refer to shipped defaults. |

Each file-list document is a UTF-8 JSON object with exactly two fields, `schema_version: 1` and `files`. Its `files` array is non-empty and each row has exactly `path`, `size`, and `sha256`. Membership follows from the containing document. Ownership and previous-default hashes come from the release manifest. All objects retain the duplicate/unknown-key and declarative-metadata rules. An unsupported file-list schema is invalid metadata for the referencing release. A new file-list format would require a new manifest schema.

```json
{
  "schema_version": 1,
  "files": [
    {
      "path": "maps/empty.dat",
      "size": 0,
      "sha256": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    }
  ]
}
```

### Content identity and byte identity

Compute `content_id` with the [schema-4 algorithm](release-packs.md#content-identity) and the [existing identity vectors](../../fixtures/catalog/packs/identity-vectors.json). The UTF-8 path spelling, numeric size and normalized lowercase file hash feed the algorithm. Release identity, product identity, pack name, ownership, history, archive encoding and install root are outside that digest. An ownership-only change still changes the release manifest and can change a plan. It can reuse the same file list and archive.

The file-list SHA-256 hashes the exact document bytes, including whitespace, member order and final newline if present. The reader accepts any valid JSON encoding that satisfies both pins. Writers should use UTF-8 without BOM, compact JSON, keys in the order shown above, files sorted by the UTF-8 bytes of their paths, lowercase hashes and one final LF. The exact bytes used in a pointer are authoritative. Two documents can have the same content ID and different byte digests. Each reference must match its own byte pin before use.

### Bounds

| Limit | Maximum |
| --- | ---: |
| Schema-5 release manifest | 1 MiB (1,048,576 bytes) |
| Packs per schema-5 release | 1,024 |
| Each file-list document | 8 MiB (8,388,608 bytes) |
| Sum of declared file-list sizes per release | 64 MiB (67,108,864 bytes) |
| Sum of declared pack member counts per release | 250,000 files |

Limits are inclusive. Pack member counts are positive. Check all descriptor limits, and checked sums of byte sizes, member counts and expanded payload sizes, before opening any list. Apply the existing archive caps and integer rules. The feed does not declare the manifest schema, so the initial manifest read keeps the existing feed pointer cap and streaming byte verification. Enforce the stricter schema-5 cap once the schema is known and before caching the manifest or resolving its references. Split pack groups deterministically if a list would exceed its limit. If splitting cannot meet the aggregate caps, fail packaging.

## Validation and inventory resolution

1. Refresh validates the feed and fetches each missing compact manifest by the feed pin. Validate the manifest's identity, schema, minimum launcher version, descriptors and all fields that can be checked independently of inventory. Preserve the existing manifest immutability check and per-product handling for unavailable or unsupported manifests. Browsing the catalog, checking save-format history and starting recovery use compact metadata without fetching file lists. A recommendation alone is insufficient to begin a file operation.
2. Resolve the selected operation's target and installed releases as needed. The first install needs every target list. Update needs every target and installed member to establish ownership, removals and collisions even if one pack changed. Resolve matching descriptors once and reuse verified cached bytes. Repair resolves the installed release and hashes its live files as before. Adopt, clean install, uninstall and checks that require a file inventory follow the same validation rules. No-op and pre-click inspections may use cached inventory. A background, record-only size estimate must leave the estimate unavailable if it would need to download lists.
3. For each reference, check exact size and raw SHA-256 before decoding. Enforce the bound while reading even if the reported length is missing or incorrect. Then check strict JSON, relative paths, file hashes (including the zero-byte rule), positive count, exact pack count and total size, and the computed content ID. Treat a byte mismatch as a verification failure. A missing document is an unavailable download. Bad shape, identity, counts or paths are invalid metadata under the existing rejection classes.
4. Build and validate one combined inventory using the same path and case-insensitive collision rules as schemas 3 and 4. Reject duplicate paths within or across packs (even equal hashes and sizes), files that are ancestors of other files or directories, and a file at or below a declared empty directory. Apply the complete existing `ExpectedInventory` rules to files and `empty_dirs`, then validate ownership membership, settings references and the optional complete archive's counts and total size. Lists validated in isolation never authorize a plan.
5. Only a successfully resolved inventory feeds the common planner and installer. Never convert a missing, invalid or partial inventory into an empty release, remove files on its authority, or fall back to the complete archive. Use the same normalized paths, content checks, verified staging, player-file preservation, save checks, installed-file record, backups and journal boundaries for all three schemas.

Clean install keeps the same-product published-default checks. The packager carries forward verified hashes from earlier releases of the same product at each current shipped-default path, including when it was formerly managed. Keep `previous_default_sha256` as release policy even when that pack has identical members. A cached older schema-5 manifest provides file evidence only through a fully verified local inventory. Do not fetch unrelated historical lists for routine work or infer ownership from missing history. Use the target's explicit history and any verified same-product cached evidence; preserve an edit when there is no evidence it was published. Save-format checks still use compact history even when its lists are unavailable.

## Verified local storage and offline behavior

- Store exact verified bytes in a launcher State file-list cache keyed by the normalized document SHA-256. A lookup must use the current manifest descriptor, check the declared length and digest again against the bytes it will parse, and validate the list and its pack pins. A filename, stat, cache index, installed-file record or valid list from another descriptor is insufficient. A different URL with the same byte pin can reuse a cache hit. A different byte pin requires its own verified document.
- Treat missing, truncated, malformed or tampered entries as unusable. Ignore and safely discard or replace a corrupt entry, retry the owning reference online, and fail inventory resolution if no verified bytes can be obtained. Refuse reparse-point or other unsafe cache paths. Write only bounded, verified lists with atomic publication into launcher-controlled State. Concurrent writers may race on immutable content, provided readers see only complete bytes and reverify them. Perform network, parsing and large reads outside the State lock. An in-flight operation retains its verified inventory even if an unrelated refresh or cache cleanup runs.
- During cache cleanup, mark references from retained verified manifests across all products and D2R locations, including installed, recommended and historical releases, plus any in-flight or pending transaction references. Sweep unreachable file-list blobs and abandoned temporary files in the file-list cache only, with deletion coordinated against readers and writers. If a reference scan cannot be completed safely, defer pruning. A product uninstall alone does not evict a shared list. Existing historical manifest retention remains in force, so reachable cache bytes can grow with retained release history. Clearing the list cache is safe for install records and product files, but may require another download for an inventory-dependent operation.
- Offline, use the last verified cached metadata. An inventory-dependent operation may proceed only if all required lists, and any payload bytes it needs, verify locally. A missing or corrupt list cannot establish that a previously installed file should be removed or overwritten. An installed product's startup recovery uses the existing journal and previously verified transaction state, without fetching metadata. Play may use existing installed metadata and must satisfy the same readiness checks as before. A check needing inventory uses verified local lists or remains unavailable.
- An interruption while reading metadata leaves the live installation unchanged. Resolve inventory before the transaction depends on it. Once started, rollback or roll-forward uses the already recorded plan and release pins, never a changed recommendation. Keep the existing record invalidation on rollback and recovery. Do not treat a verified list as evidence that live or extracted file bytes match it.

## Products and schema migration

Bind manifests and save/ownership history to `product_id` and `release_id`. Bind installed records, file stamps and transactions to the product and canonical D2R installation/root with the existing manifest digest pin. Product version, recommendation, ownership, player files and recovery state are independent even if two products reference identical file-list bytes. When either product uses schema 5, an operation must refuse a destination that aliases the other product's managed root or transaction paths at the selected D2R location. Check the canonical Windows paths of installed products and roots already reserved for concurrent operations under the same reservation boundary. Configure distinct product mod and save folders. Apply the existing path and write-boundary checks for all schemas. A release cannot reassign an existing installed root or move a product's data implicitly.

Schema-3 and schema-4 installs need no record rewrite when upgrading the launcher. Resolve inline inventories directly through the shared planner. A first update to schema 5 fetches any required file-list bytes without a verified cache entry, even when the previous release used the same pack content ID. An inline inventory alone cannot verify an exact JSON document. Schema transitions never require a reset, and rollback can restore the earlier install regardless of its schema. Add products via product/release configuration and the feed. Product display configuration is outside the distribution contract. Per-product archive download and cache behavior stays as in schema 4.

## Launcher gating and publication

- Launcher 0.2.0 rejects schema 5 as `launcher_update_required` before reading its fields, retains that product's last usable cached release and can refresh other products. Earlier launchers retain the behavior and feed-size caveats in [schema 4](release-packs.md#what-an-old-launcher-does). The 1 MiB schema-5 manifest cap is below the older feed pointer cap. Any schema-4 pointer above 8 MiB in a mixed feed still has the old-launcher limitation.
- Set schema 5's `min_launcher_version` to at least the first released schema-5-capable launcher version. The release owner must establish that version before publication. A schema-5 reader also applies the usual minimum-version check to supported manifests. Keep publishing schema 3/4 until the compatible launcher actually ships and the owner approves the product rollout. Changing a release's schema or rewriting a pointer requires a new release identity.
- Carry forward the previous release's exact `file_list` descriptor for each unchanged `content_id` after verifying the hosted asset against its byte pins. If the previous release has no matching descriptor, reuse one from an older release of the same product when available and verified. Match by content ID independently of archive reuse, name and install root. If the asset is unavailable, fail publication or publish a replacement under the new release tag. Preserve the exact bytes when available and verified, or regenerate from verified members and record the new byte pins. Each existing release keeps its original pointers.
- Build and validate the complete release locally, including every referenced file list. Verify hosted bytes for reused assets and apply the schema-4 archive reuse rules. Publish new lists, packs and the optional archive before the manifest. Verify the complete published dependency set, including assets on older tags, then replace the feed pointer last. Keep the assets available while any published release depends on them.

## Delivery checks

`validate-release` takes `--file-lists <dir>` for schema 5. Supply every referenced list, including reused ones. It applies the same descriptor and combined-inventory checks as the launcher. Schema-3/4 CLI arguments and archive checks still apply, including explicit reused archive coverage. Metadata-only validation reports when archive bytes were not checked.

For each of schemas 3, 4 and 5, exercise fresh install, no-op, a layout-only update, a skipped-version update, repair, rollback and interruption recovery. For schema 5, interrupt before and after inventory resolution. Test same-product updates from 3 to 5 and 4 to 5 and rollback to the earlier release. Cover mixed-schema products, cache corruption and pruning, and cross-pack collisions.

Measure requests and actual metadata response bytes through the download path with equivalent installed and target inventories, matching cache state and consistent feed accounting. With the previous release's unchanged list pins in the verified cache, a schema-5 single-pack update fetches one compact manifest and the changed pack's uncached list. It makes zero requests for unchanged lists or unrelated product inventories. Report the feed, manifest, list and total counts and bytes for schemas 4 and 5. Record archive transfers separately.
