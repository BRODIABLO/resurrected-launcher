# Warn on save-breaking updates without forcing a new save folder

**Status:** superseded by [#350](https://github.com/Project-Resurrected/resurrected-launcher/issues/350): the launcher no longer warns or asks for acknowledgement.

The owner chose warning and acknowledgement over mandatory save-folder isolation: an incompatible release may continue using the existing save folder. The launcher preserves saves during installation and does not convert them, but the new game release may reject or modify those saves after launch; restoring an older installation does not restore save compatibility. See the [release/update contract resolution](https://github.com/Project-Resurrected/resurrected-launcher/issues/6) for the decision and its limits.

## #350: no warning and no acknowledgement

The owner removed the warning and the acknowledgement for every product, for install, update, clean install, adoption and private staging, accepting that an incompatible release may make existing characters unusable or change them without notice. Still unchanged: saves stay in the same folder and are never converted, deleted or moved by the launcher; there is still no forced save-folder isolation; restoring an older installation still does not restore save compatibility. Clean install keeps its own consent, and backups, rollback and release verification are unchanged. Release manifests may still carry `save_breaking`, `incompatibility_notice`, `save_format_version` and `unnumbered_compatible_releases`; the launcher parses and validates them but nothing depends on them.
