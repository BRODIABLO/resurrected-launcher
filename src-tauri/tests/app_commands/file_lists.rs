//! Schema-5 releases through the commands, real TLS responses and 7-Zip.
use super::*;
use resurrected_launcher_lib::contract::Sha256Digest;

const FEED: &str = "/feed.json";

#[derive(Clone)]
struct ListAsset {
    path: String,
    bytes: Vec<u8>,
    digest: Sha256Digest,
}

fn rig(host: Box<dyn Host>) -> Rig {
    Rig::tuned(host, |launcher, server| {
        launcher.releases = Box::new(CachedReleases::default());
        launcher.downloader = Downloader::with_tls(server.tls_config())
            .with_fixture_origin(FIXTURE_HOST, &server.url(""));
        launcher.feed_url = format!("{FIXTURE_HOST}{FEED}");
    })
}

fn serve(rig: &Rig, release: &mut FixtureRelease, schema: u32) -> Vec<ListAsset> {
    if schema == 3 {
        rig.server.serve(release);
        let pin = release.manifest.archive.as_ref().unwrap();
        let path = pin.url.strip_prefix(FIXTURE_HOST).unwrap();
        rig.server.route(path, Reply::Body(release.archive.clone()));
        return Vec::new();
    }
    rig.server.serve_packs(release);
    let mut doc: Value = serde_json::from_slice(&release.manifest_json).unwrap();
    doc["release_id"] = json!(release.release_id());
    let mut assets = Vec::new();
    if schema == 5 {
        doc["schema_version"] = json!(5);
        let files = doc.as_object_mut().unwrap().remove("files").unwrap();
        let files = files.as_array().unwrap();
        doc["shipped_defaults"] = json!(files
            .iter()
            .filter(|f| f["ownership"] == "shipped_default")
            .map(|f| {
                let mut row = json!({ "path": f["path"] });
                if let Some(previous) = f.get("previous_default_sha256") {
                    row["previous_default_sha256"] = previous.clone();
                }
                row
            })
            .collect::<Vec<_>>());
        for (idx, pack) in doc["packs"].as_array_mut().unwrap().iter_mut().enumerate() {
            let members: Vec<_> = files
                .iter()
                .filter(|f| f["pack"].as_u64() == Some(idx as u64))
                .map(|f| json!({ "path": f["path"], "size": f["size"], "sha256": f["sha256"] }))
                .collect();
            let bytes =
                serde_json::to_vec(&json!({ "schema_version": 1, "files": members })).unwrap();
            let url = pack["archive"]["url"].as_str().unwrap();
            let (prefix, _) = url.rsplit_once('/').unwrap();
            let id = pack["content_id"].as_str().unwrap();
            let url = format!("{prefix}/files-{id}.json");
            let path = url.strip_prefix(FIXTURE_HOST).unwrap().to_owned();
            let digest = sha256(&bytes);
            pack["file_list"] = json!({"url": url, "size": bytes.len(), "sha256": digest});
            rig.server.route(&path, Reply::Body(bytes.clone()));
            assets.push(ListAsset {
                path,
                bytes,
                digest,
            });
        }
    }
    // Both schemas use the same JSON serialization for the transfer comparison.
    release.manifest_json = serde_json::to_vec(&doc).unwrap();
    rig.server.route(
        &release.manifest_path(),
        Reply::Body(release.manifest_json.clone()),
    );
    assets
}

fn publish(rig: &Rig, releases: &[&FixtureRelease]) {
    rig.server.route(FEED, Reply::Body(feed(releases)));
    rig.invoke("refresh_catalog", json!({})).unwrap();
    wait_until("catalog refresh", || {
        matches!(
            rig.state().catalog,
            CatalogState::Refreshed { .. } | CatalogState::Failed { .. }
        )
    });
    match rig.state().catalog {
        CatalogState::Refreshed { product_errors } => {
            assert!(product_errors.is_empty(), "{product_errors:?}")
        }
        other => panic!("catalog did not refresh: {other:?}"),
    }
}

fn list_cache(rig: &Rig, asset: &ListAsset) -> PathBuf {
    rig._state_dir
        .path()
        .join("file-lists")
        .join(format!("{}.json", asset.digest))
}

fn layout(assets: &[ListAsset], release: &FixtureRelease) -> ListAsset {
    let pack_path = FixtureServer::pack_path(release, "layouts");
    let list_path = pack_path
        .replace("/pack-", "/files-")
        .replace(".7z", ".json");
    assets.iter().find(|a| a.path == list_path).unwrap().clone()
}

fn assert_layout(root: &Path, target: &FixtureRelease) {
    assert_eq!(
        fs::read(root.join(LAYOUT_ACT1)).unwrap(),
        target.payload[LAYOUT_ACT1]
    );
}

fn successful(rig: &Rig, kind: &str, extra: Value) {
    let outcome = rig.run(kind, extra);
    assert_eq!(outcome["status"], "succeeded", "{outcome}");
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Metadata {
    feed: (usize, usize),
    manifest: (usize, usize),
    lists: (usize, usize),
    archive: (usize, usize),
}

fn measured_update(schema: u32) -> Metadata {
    let rig = rig(Box::new(SystemHost));
    let (mut r1, mut r2) = (pack_release(PACK_1), pack_release(PACK_2));
    let mut legacy = release(FOREVER_1);
    serve(&rig, &mut legacy, 3);
    let first = serve(&rig, &mut r1, schema);
    publish(&rig, &[&r1, &legacy]);
    assert_eq!(
        rig.server.hits().len(),
        3,
        "refresh loads the feed and two manifests only"
    );
    let root = rig.game.product_root(&r1);
    let background = rig.inspect("install", json!({"metadata_cache_only": true}));
    assert_eq!(background.is_err(), schema == 5);
    assert_eq!(
        rig.server.hits().len(),
        3,
        "background inspection never requests a list"
    );
    successful(&rig, "install", json!({}));
    assert_layout(&root, &r1);
    for list in &first {
        assert_eq!(fs::read(list_cache(&rig, list)).unwrap(), list.bytes);
    }
    let edited = edit_loot_filter(&root);
    let before = rig.server.hits().len();
    wait_until("initial TLS transfers complete", || {
        rig.server.responses().len() == before
    });
    let changed_lists = serve(&rig, &mut r2, schema);
    publish(&rig, &[&r2, &legacy]);
    let refreshed = rig.server.hits().len();
    assert_eq!(refreshed, before + 2);
    if schema == 5 {
        let estimate = rig.inspect("update", json!({ "record_only": true }));
        assert!(
            estimate.is_err(),
            "record-only inspection needs a cache hit"
        );
        assert_eq!(
            rig.server.hits().len(),
            refreshed,
            "estimate must not fetch a file list"
        );
    }
    successful(&rig, "update", json!({}));
    assert_layout(&root, &r2);
    assert_eq!(fs::read(root.join(LOOT_FILTER)).unwrap(), edited);
    assert_eq!(rig.state().installed.unwrap().release_id, PACK_2);

    let mut expected = vec![FEED.to_owned(), r2.manifest_path()];
    if schema == 5 {
        expected.push(layout(&changed_lists, &r2).path);
    }
    expected.push(FixtureServer::pack_path(&r2, "layouts"));
    assert_eq!(rig.server.hits()[before..], expected);
    wait_until("update TLS transfers complete", || {
        rig.server.responses().len() == before + expected.len()
    });
    let mut totals = Metadata::default();
    for (path, bytes) in &rig.server.responses()[before..] {
        let bucket = if path == FEED {
            &mut totals.feed
        } else if path.ends_with("/release-manifest.json") {
            &mut totals.manifest
        } else if path.ends_with(".7z") {
            &mut totals.archive
        } else {
            &mut totals.lists
        };
        bucket.0 += 1;
        bucket.1 += bytes;
    }
    totals
}

#[test]
fn single_pack_update_measures_schema_four_and_five_metadata_over_tls() {
    let inline = measured_update(4);
    let split = measured_update(5);
    assert_eq!(
        inline.feed.0, split.feed.0,
        "compare the same feed accounting"
    );
    assert_eq!(
        inline.archive, split.archive,
        "payload transfer is unchanged"
    );
    assert_eq!(inline.manifest.0, 1);
    assert_eq!(inline.lists, (0, 0));
    assert_eq!(split.manifest.0, 1);
    assert_eq!(split.lists.0, 1);
    assert!(
        split.manifest.1 + split.lists.1 < inline.manifest.1,
        "{inline:?} vs {split:?}"
    );
    for (schema, m) in [(4, inline), (5, split)] {
        let requests = m.feed.0 + m.manifest.0 + m.lists.0;
        let bytes = m.feed.1 + m.manifest.1 + m.lists.1;
        println!("Schema {schema} {m:?}; metadata total = {requests} requests, {bytes} response-body bytes");
    }
}

#[test]
fn schema_five_repairs_offline_metadata_and_refetches_a_tampered_list() {
    let rig = rig(Box::new(SystemHost));
    let mut r1 = pack_release(PACK_1);
    let lists = serve(&rig, &mut r1, 5);
    publish(&rig, &[&r1]);
    let root = rig.game.product_root(&r1);
    successful(&rig, "install", json!({}));
    let layout = layout(&lists, &r1);
    rig.server.route(&layout.path, Reply::Status(404));
    let before = rig.server.hits().len();
    successful(&rig, "repair", json!({}));
    assert_eq!(
        rig.server.hits().len(),
        before,
        "verified metadata and intact payload need no network"
    );

    fs::write(root.join(LAYOUT_ACT1), b"broken").unwrap();
    fs::write(list_cache(&rig, &layout), vec![b' '; layout.bytes.len()]).unwrap();
    let refused = rig.inspect("repair", json!({})).unwrap_err();
    assert_eq!(refused.code, ErrorCode::DownloadFailed);
    assert_eq!(
        &rig.server.hits()[before..],
        std::slice::from_ref(&layout.path)
    );
    assert_eq!(fs::read(root.join(LAYOUT_ACT1)).unwrap(), b"broken");
    assert_eq!(rig.state().installed.unwrap().release_id, PACK_1);

    rig.server
        .route(&layout.path, Reply::WrongHash(layout.bytes.clone()));
    let refused = rig.inspect("repair", json!({})).unwrap_err();
    assert_eq!(refused.code, ErrorCode::VerificationFailed);
    rig.server
        .route(&layout.path, Reply::Body(layout.bytes.clone()));
    successful(&rig, "repair", json!({}));
    assert_layout(&root, &r1);
    assert_eq!(fs::read(list_cache(&rig, &layout)).unwrap(), layout.bytes);
}

#[test]
fn one_inspection_reuses_verified_lists_even_if_cache_writes_fail() {
    let rig = rig(Box::new(SystemHost));
    let (mut r1, mut r2) = (pack_release(PACK_1), pack_release(PACK_2));
    let first = serve(&rig, &mut r1, 5);
    publish(&rig, &[&r1]);
    rig.game.product_root(&r1);
    successful(&rig, "install", json!({}));
    let dir = rig._state_dir.path().join("file-lists");
    fs::rename(&dir, dir.with_file_name("held-file-lists")).unwrap();
    fs::write(&dir, b"test cache write failure").unwrap();
    let second = serve(&rig, &mut r2, 5);
    publish(&rig, &[&r2]);
    let before = rig.server.hits().len();
    rig.inspect("update", json!({})).unwrap();
    let hits = rig.server.hits();
    let actual: std::collections::HashSet<_> = hits[before..].iter().collect();
    let expected: std::collections::HashSet<_> =
        first.iter().chain(&second).map(|a| &a.path).collect();
    assert_eq!(actual, expected);
    assert_eq!(
        hits.len() - before,
        expected.len(),
        "each shared list is read once"
    );
}

#[test]
fn schema_five_skipped_update_and_unchanged_release_keep_player_files() {
    let rig = rig(Box::new(SystemHost));
    let (mut r1, mut r3) = (pack_release(PACK_1), pack_release(PACK_3));
    serve(&rig, &mut r1, 5);
    publish(&rig, &[&r1]);
    let root = rig.game.product_root(&r1);
    successful(&rig, "install", json!({}));
    let edited = edit_loot_filter(&root);
    serve(&rig, &mut r3, 5);
    publish(&rig, &[&r3]);
    successful(&rig, "update", json!({}));
    assert_layout(&root, &r3);
    assert_eq!(fs::read(root.join(ART_ACT1)).unwrap(), r3.payload[ART_ACT1]);

    let mut unchanged = r3.clone();
    // The helper expects an inline source; publish its exact same packs again.
    unchanged.manifest_json = pack_release(PACK_3).manifest_json;
    unchanged.manifest.release_id = "pd2r-unchanged-schema5".into();
    serve(&rig, &mut unchanged, 5);
    publish(&rig, &[&unchanged]);
    let before = rig.server.hits().len();
    successful(&rig, "update", json!({}));
    assert_eq!(rig.server.hits().len(), before);
    assert_eq!(fs::read(root.join(LOOT_FILTER)).unwrap(), edited);
    assert_eq!(
        rig.state().installed.unwrap().release_id,
        unchanged.release_id()
    );
}

#[derive(Clone, Default)]
struct ArmedCrash {
    checks: Arc<AtomicUsize>,
    armed: Arc<AtomicBool>,
}

impl Host for ArmedCrash {
    fn free_space(&self, path: &Path) -> std::io::Result<u64> {
        SystemHost.free_space(path)
    }

    fn processes_using(&self, _: &[PathBuf]) -> Vec<String> {
        if self.armed.load(Ordering::Relaxed) && self.checks.fetch_add(1, Ordering::Relaxed) == 1 {
            panic!("simulated interruption before activation");
        }
        Vec::new()
    }
}

#[test]
fn migrations_from_each_inline_schema_recover_without_file_lists() {
    for schema in [3, 4] {
        let host = ArmedCrash::default();
        let rig = rig(Box::new(host.clone()));
        let mut baseline = if schema == 3 {
            release(PD2R_1)
        } else {
            pack_release(PACK_1)
        };
        serve(&rig, &mut baseline, schema);
        publish(&rig, &[&baseline]);
        let root = rig.game.product_root(&baseline);
        successful(&rig, "install", json!({}));
        let edited = edit_loot_filter(&root);

        let mut target = pack_release(PACK_2);
        let lists = serve(&rig, &mut target, 5);
        publish(&rig, &[&target]);
        host.armed.store(true, Ordering::Relaxed);
        let outcome = rig.run("update", json!({}));
        assert_eq!(outcome["status"], "failed", "{outcome}");
        let journal = root.with_file_name("PD2R.resurrected-journal.json");
        assert!(
            journal.is_file(),
            "schema {schema}: no interrupted transaction"
        );
        for list in &lists {
            fs::remove_file(list_cache(&rig, list)).unwrap();
            rig.server.route(&list.path, Reply::Status(404));
        }
        let before = rig.server.hits().len();
        let recovery: RecoveryView = data(
            rig.invoke("recover_product", json!({"product_id": "pd2r"}))
                .unwrap(),
        );
        assert!(matches!(recovery, RecoveryView::RolledBack));
        assert!(!journal.exists());
        assert_eq!(
            rig.server.hits().len(),
            before,
            "restart recovery uses the recorded plan"
        );
        assert_eq!(
            rig.state().installed.unwrap().release_id,
            baseline.release_id()
        );
        assert_eq!(fs::read(root.join(LOOT_FILTER)).unwrap(), edited);
        for list in &lists {
            rig.server
                .route(&list.path, Reply::Body(list.bytes.clone()));
        }
        successful(&rig, "update", json!({}));
        assert_layout(&root, &target);
        assert_eq!(fs::read(root.join(LOOT_FILTER)).unwrap(), edited);
    }
}

#[test]
fn interrupted_first_install_recovers_the_original_root_after_refresh() {
    let host = ArmedCrash::default();
    let rig = rig(Box::new(host.clone()));
    let mut first = pack_release(PACK_1);
    let lists = serve(&rig, &mut first, 5);
    publish(&rig, &[&first]);
    let root = rig.game.product_root(&first);
    let journal = root.with_file_name("PD2R.resurrected-journal.json");
    host.armed.store(true, Ordering::Relaxed);
    assert_eq!(rig.run("install", json!({}))["status"], "failed");
    assert!(journal.is_file());
    assert!(rig.state().installed.is_none());
    for list in &lists {
        fs::remove_file(list_cache(&rig, list)).unwrap();
        rig.server.route(&list.path, Reply::Status(404));
    }

    let mut new = rehome(pack_release(PACK_2), "pd2r", "NewRoot", "new-root");
    serve(&rig, &mut new, 4);
    publish(&rig, &[&new]);
    let before = rig.server.hits().len();
    let blocked = rig.inspect("install", json!({})).unwrap_err();
    assert_eq!(blocked.code, ErrorCode::RecoveryRequired);
    let recovery: RecoveryView = data(
        rig.invoke("recover_product", json!({"product_id": "pd2r"}))
            .unwrap(),
    );
    assert!(matches!(recovery, RecoveryView::RolledBack));
    assert_eq!(rig.server.hits().len(), before);
    assert!(!journal.exists());
    assert!(!rig.root(&new).exists());
    assert_eq!(fs::read_dir(root).unwrap().count(), 1);
}

#[test]
fn startup_recovers_a_pending_product_removed_from_the_feed() {
    let host = ArmedCrash::default();
    let rig = rig(Box::new(host.clone()));
    let mut first = pack_release(PACK_1);
    let lists = serve(&rig, &mut first, 5);
    publish(&rig, &[&first]);
    let root = rig.game.product_root(&first);
    let journal = root.with_file_name("PD2R.resurrected-journal.json");
    host.armed.store(true, Ordering::Relaxed);
    assert_eq!(rig.run("install", json!({}))["status"], "failed");
    assert!(journal.exists());
    for list in &lists {
        fs::remove_file(list_cache(&rig, list)).unwrap();
        rig.server.route(&list.path, Reply::Status(404));
    }
    publish(&rig, &[]);
    let before = rig.server.hits().len();
    let launcher = rig.webview.state::<Arc<Launcher>>();
    launcher.inner().start_up(rig.webview.app_handle());
    wait_until("startup catalog refresh", || {
        matches!(rig.state().catalog, CatalogState::Refreshed { .. })
    });
    assert!(!journal.exists());
    assert_eq!(fs::read_dir(root).unwrap().count(), 1);
    assert!(rig.server.hits()[before..].iter().all(|p| p == FEED));
}

#[test]
fn interrupted_file_list_transfer_leaves_the_installed_release_intact() {
    let rig = rig(Box::new(SystemHost));
    let (mut r1, mut r2) = (pack_release(PACK_1), pack_release(PACK_2));
    serve(&rig, &mut r1, 5);
    publish(&rig, &[&r1]);
    let root = rig.game.product_root(&r1);
    successful(&rig, "install", json!({}));
    let edited = edit_loot_filter(&root);

    let lists = serve(&rig, &mut r2, 5);
    let missing = layout(&lists, &r2);
    publish(&rig, &[&r2]);
    rig.server.once(
        &missing.path,
        Reply::Reset {
            body: missing.bytes.clone(),
            after: 8,
        },
    );
    let before = rig.server.hits().len();
    let failure = rig.inspect("update", json!({})).unwrap_err();
    assert!(matches!(
        failure.code,
        ErrorCode::DownloadFailed | ErrorCode::VerificationFailed
    ));
    assert_eq!(
        &rig.server.hits()[before..],
        std::slice::from_ref(&missing.path)
    );
    assert!(!list_cache(&rig, &missing).exists());
    assert!(!root
        .with_file_name("PD2R.resurrected-journal.json")
        .exists());
    assert_eq!(installed(&rig, "pd2r"), PACK_1);
    assert_layout(&root, &r1);
    assert_eq!(fs::read(root.join(LOOT_FILTER)).unwrap(), edited);
    successful(&rig, "update", json!({}));
    assert_layout(&root, &r2);
}

#[test]
fn an_inline_schema_three_noop_keeps_its_legacy_archive_behavior() {
    let rig = rig(Box::new(SystemHost));
    let mut installed_release = release(PD2R_1);
    serve(&rig, &mut installed_release, 3);
    publish(&rig, &[&installed_release]);
    let root = rig.game.product_root(&installed_release);
    successful(&rig, "install", json!({}));
    let edited = edit_loot_filter(&root);
    let mut next = installed_release.clone();
    let mut doc: Value = serde_json::from_slice(&next.manifest_json).unwrap();
    doc["release_id"] = json!("inline-unchanged");
    next.manifest_json = serde_json::to_vec(&doc).unwrap();
    next.manifest = ReleaseManifest::parse(&next.manifest_json).unwrap();
    serve(&rig, &mut next, 3);
    publish(&rig, &[&next]);
    let before = rig.server.hits().len();
    successful(&rig, "update", json!({}));
    let archive = next
        .manifest
        .archive
        .as_ref()
        .unwrap()
        .url
        .strip_prefix(FIXTURE_HOST)
        .unwrap();
    assert_eq!(rig.server.hits()[before..], [archive]);
    assert_eq!(fs::read(root.join(LOOT_FILTER)).unwrap(), edited);
    assert_eq!(installed(&rig, "pd2r"), next.release_id());
}

fn rehome(mut release: FixtureRelease, product: &str, folder: &str, id: &str) -> FixtureRelease {
    let mut doc: Value = serde_json::from_slice(&release.manifest_json).unwrap();
    doc["product_id"] = json!(product);
    doc["release_id"] = json!(id);
    doc["install_root"] = json!(format!("mods/{folder}"));
    doc["saves"]["folder"] = json!(folder);
    for row in doc["files"].as_array_mut().unwrap() {
        if row["path"] == LOOT_FILTER {
            row["ownership"] = json!("managed");
        }
    }
    for (i, pack) in doc["packs"].as_array_mut().unwrap().iter_mut().enumerate() {
        let members = release.manifest.packs[i]
            .inventory
            .files()
            .iter()
            .map(|f| (f.path.to_string(), release.payload[f.path.as_str()].clone()))
            .collect();
        let bytes = archive(folder, &members, &[], None);
        let cid = pack["content_id"].as_str().unwrap();
        let url = format!("{FIXTURE_HOST}/{product}/{id}/pack-{cid}.7z");
        pack["archive"]["url"] = json!(url);
        pack["archive"]["size"] = json!(bytes.len());
        pack["archive"]["sha256"] = json!(sha256(&bytes));
        release.packs[i] = bytes;
    }
    release.manifest_json = serde_json::to_vec(&doc).unwrap();
    release.manifest = ReleaseManifest::parse(&release.manifest_json).unwrap();
    release
}

fn installed(rig: &Rig, id: &str) -> String {
    let view: ProductState = data(
        rig.invoke("get_product_state", json!({"product_id": id}))
            .unwrap(),
    );
    view.installed.unwrap().release_id
}

#[test]
fn products_update_independently_and_reuse_only_file_list_bytes() {
    const COMPANION: &str = "fixture-companion";
    const LEGACY: &str = "project-forever";
    let rig = rig(Box::new(SystemHost));
    let mut primary = pack_release(PACK_1);
    let mut companion = rehome(pack_release(PACK_1), COMPANION, "Companion", "companion-r1");
    let mut legacy = release(FOREVER_1);
    let primary_lists = serve(&rig, &mut primary, 5);
    let companion_lists = serve(&rig, &mut companion, 5);
    assert_eq!(
        primary_lists.iter().map(|l| l.digest).collect::<Vec<_>>(),
        companion_lists.iter().map(|l| l.digest).collect::<Vec<_>>()
    );
    assert_ne!(primary_lists[0].path, companion_lists[0].path);
    serve(&rig, &mut legacy, 3);
    publish(&rig, &[&primary, &companion, &legacy]);

    let primary_root = rig.game.product_root(&primary);
    let companion_root = rig.game.product_root(&companion);
    rig.game.product_root(&legacy);
    successful(&rig, "install", json!({}));
    let before = rig.server.hits().len();
    successful(&rig, "install", json!({"product_id": COMPANION}));
    let companion_hits = rig.server.hits();
    assert_eq!(companion_hits.len() - before, companion.packs.len());
    assert!(companion_hits[before..]
        .iter()
        .all(|p| p.starts_with("/fixture-companion/") && p.ends_with(".7z")));
    successful(&rig, "install", json!({"product_id": LEGACY}));
    let edited = edit_loot_filter(&primary_root);
    edit_loot_filter(&companion_root);

    let mut secondary_update = rehome(pack_release(PACK_2), COMPANION, "Companion", "companion-r2");
    let lists = serve(&rig, &mut secondary_update, 5);
    publish(&rig, &[&primary, &secondary_update, &legacy]);
    let before = rig.server.hits().len();
    successful(&rig, "update", json!({"product_id": COMPANION}));
    assert_layout(&companion_root, &secondary_update);
    assert_eq!(
        rig.server.hits()[before..]
            .iter()
            .filter(|p| p.ends_with(".json"))
            .count(),
        1
    );
    assert_eq!(installed(&rig, COMPANION), "companion-r2");
    assert_eq!(installed(&rig, "pd2r"), PACK_1);
    assert_eq!(installed(&rig, LEGACY), FOREVER_1);
    assert_layout(&primary_root, &primary);

    let mut primary_update = pack_release(PACK_2);
    let next = serve(&rig, &mut primary_update, 5);
    let shared = layout(&lists, &secondary_update);
    assert_eq!(shared.digest, layout(&next, &primary_update).digest);
    publish(&rig, &[&primary_update, &secondary_update, &legacy]);
    let before = rig.server.hits().len();
    successful(&rig, "update", json!({}));
    assert_eq!(
        rig.server.hits()[before..],
        [FixtureServer::pack_path(&primary_update, "layouts")]
    );
    assert_eq!(fs::read(primary_root.join(LOOT_FILTER)).unwrap(), edited);
    // The same path is a managed file in the companion. Repair restores it.
    successful(&rig, "repair", json!({"product_id": COMPANION}));
    assert_eq!(
        fs::read(companion_root.join(LOOT_FILTER)).unwrap(),
        companion.payload[LOOT_FILTER]
    );
    assert_eq!(installed(&rig, LEGACY), FOREVER_1);
}

#[test]
fn mixed_schema_roots_cannot_alias_a_schema_five_install_or_its_scratch() {
    let rig = rig(Box::new(SystemHost));
    let mut primary = pack_release(PACK_1);
    serve(&rig, &mut primary, 5);
    publish(&rig, &[&primary]);
    rig.game.product_root(&primary);
    successful(&rig, "install", json!({}));

    for (id, root) in [
        ("overlap", "mods/pd2r"),
        ("scratch-overlap", "mods/pd2r.resurrected-packs"),
    ] {
        let mut legacy = release(FOREVER_1);
        let mut doc: Value = serde_json::from_slice(&legacy.manifest_json).unwrap();
        doc["release_id"] = json!(id);
        doc["install_root"] = json!(root);
        legacy.manifest_json = serde_json::to_vec(&doc).unwrap();
        legacy.manifest = ReleaseManifest::parse(&legacy.manifest_json).unwrap();
        serve(&rig, &mut legacy, 3);
        publish(&rig, &[&primary, &legacy]);
        let before = rig.server.hits().len();
        let e = rig
            .inspect("install", json!({"product_id": "project-forever"}))
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::MetadataInvalid);
        assert!(e.message.contains("conflicts"), "{e:?}");
        assert_eq!(rig.server.hits().len(), before);
        assert_eq!(installed(&rig, "pd2r"), PACK_1);
    }

    // An inline target still cannot claim a root when the recorded installed
    // manifest is gone or damaged and its namespace cannot be established.
    let launcher = rig.webview.state::<Arc<Launcher>>();
    launcher
        .state
        .lock()
        .unwrap()
        .put_cached(&format!("manifest/pd2r/{PACK_1}"), b"{}")
        .unwrap();
    let e = rig
        .inspect("install", json!({"product_id": "project-forever"}))
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::MetadataInvalid);
    assert_layout(&rig.root(&primary), &primary);
}

#[test]
fn schema_five_prunes_orphaned_bytes_and_keeps_verified_history() {
    let rig = rig(Box::new(SystemHost));
    let (mut r1, mut r2) = (pack_release(PACK_1), pack_release(PACK_2));
    let lists = serve(&rig, &mut r1, 5);
    publish(&rig, &[&r1]);
    rig.game.product_root(&r1);
    successful(&rig, "install", json!({}));
    let old_layout = layout(&lists, &r1);
    serve(&rig, &mut r2, 5);
    publish(&rig, &[&r2]);
    successful(&rig, "update", json!({}));

    let orphan = sha256(b"unused");
    let dir = rig._state_dir.path().join("file-lists");
    let stray = dir.join(format!("{orphan}.json"));
    let partial = dir.join(format!("{orphan}.json.123-456.tmp"));
    fs::write(&stray, b"unused").unwrap();
    fs::write(&partial, b"partial").unwrap();
    rig.server.route(FEED, Reply::Status(503));
    let launcher = rig.webview.state::<Arc<Launcher>>();
    launcher.inner().start_up(rig.webview.app_handle());
    wait_until("orphan cleanup", || !stray.exists() && !partial.exists());
    assert_eq!(
        fs::read(list_cache(&rig, &old_layout)).unwrap(),
        old_layout.bytes
    );
}
