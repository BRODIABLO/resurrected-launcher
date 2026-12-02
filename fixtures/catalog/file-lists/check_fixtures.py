"""Check the shared fixture pins and schema-4 parity. The launcher validates the contract."""
import hashlib
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
PACKS = HERE.parent / "packs"
sys.path.insert(0, str(PACKS))
from pack_identity import content_id, problems as inline_pack_problems


def read(path):
    return json.loads(path.read_bytes())


def check_pin(data, size, sha256):
    assert len(data) == size, (len(data), size)
    assert hashlib.sha256(data).hexdigest() == sha256, sha256


def load_inventory(manifest):
    defaults = {row["path"].upper(): row for row in manifest.get("shipped_defaults", [])}
    inventory = {}
    for index, pack in enumerate(manifest["packs"]):
        ref = pack["file_list"]
        name = f"files-{pack['content_id']}.json"
        assert ref["url"].endswith("/" + name), ref
        data = (HERE / "lists" / name).read_bytes()
        check_pin(data, ref["size"], ref["sha256"])
        doc = json.loads(data)
        assert set(doc) == {"schema_version", "files"} and doc["schema_version"] == 1
        files = doc["files"]
        assert files and content_id(files) == pack["content_id"]
        assert len(files) == pack["archive"]["file_count"]
        assert sum(row["size"] for row in files) == pack["archive"]["total_size"]
        for row in files:
            assert set(row) == {"path", "size", "sha256"}, row
            key = row["path"].upper()
            assert key not in inventory, key
            default = defaults.pop(key, None)
            inventory[key] = dict(row, pack=index, ownership="shipped_default" if default else "managed")
            if default and "previous_default_sha256" in default:
                inventory[key]["previous_default_sha256"] = default["previous_default_sha256"]
    assert not defaults, defaults
    if archive := manifest.get("archive"):
        assert len(inventory) == archive["file_count"], archive
        assert sum(row["size"] for row in inventory.values()) == archive["total_size"], archive
    return inventory


def pack_changes(old, new):
    old_pins = {p["name"]: p["file_list"]["sha256"] for p in old["packs"]}
    return {p["name"] for p in new["packs"] if old_pins.get(p["name"]) != p["file_list"]["sha256"]}


def main():
    valid = HERE / "valid"
    names = ["sequence-r1", "sequence-r2", "sequence-r3", "packs-and-archive"]
    manifests = [read(valid / f"{name}.json") for name in names]
    for name, manifest in zip(names, manifests):
        old = read(PACKS / "valid" / f"{name}.json")
        inventory = load_inventory(manifest)
        assert inventory == {row["path"].upper(): row for row in old["files"]}, name
        assert [{k: v for k, v in p.items() if k != "file_list"} for p in manifest["packs"]] == old["packs"]
        for key in ("format", "size", "sha256", "file_count", "total_size"):
            assert (manifest.get("archive") or {}).get(key) == (old.get("archive") or {}).get(key), (name, key)
        for key in ("install_root", "empty_dirs", "compatibility", "saves"):
            assert manifest[key] == old[key], (name, key)
    r1, r2, r3, _ = manifests
    r4 = read(valid / "policy-only-r4.json")
    companion = read(valid / "companion.json")
    r3_inventory, r4_inventory = load_inventory(r3), load_inventory(r4)
    companion_inventory = load_inventory(companion)
    assert pack_changes(r1, r2) == {"layouts"}
    assert pack_changes(r1, r3) == {"layouts", "art-act1", "art-act2"}
    pins_by_content = {}
    for manifest in (r1, r2, r3):
        for pack in manifest["packs"]:
            assert pins_by_content.setdefault(pack["content_id"], pack["file_list"]) == pack["file_list"]
    assert r3["packs"] == r4["packs"]
    assert [p for p in r4_inventory if r4_inventory[p] != r3_inventory[p]] == [
        "SYNTH.MPQ/DATA/LOCAL/LNG/STRINGS/EMPTY.JSON"
    ]
    assert companion["release_id"] == r2["release_id"]
    for key in ("product_id", "install_root", "saves"):
        assert companion[key] != r2[key], key
    core = next(p for p in r2["packs"] if p["name"] == "core")
    shared = companion["packs"][0]
    assert core["content_id"] == shared["content_id"]
    assert core["archive"]["sha256"] != shared["archive"]["sha256"]
    assert core["file_list"]["url"] != shared["file_list"]["url"]
    for key in ("size", "sha256"):
        assert core["file_list"][key] == shared["file_list"][key], key
    assert companion_inventory["D2RLOADER/CONFIG/D2RLOADER.TOML"]["ownership"] == "managed"

    feed = read(valid / "mixed-feed.json")
    assert feed["schema_version"] == 3
    assert len({entry["product_id"] for entry in feed["products"]}) == 4
    feed_files = [valid / f"{name}.json" for name in ("sequence-r2", "companion", "inline-schema4", "legacy-schema3")]
    schemas = []
    roots, saves = set(), set()
    for entry, path in zip(feed["products"], feed_files, strict=True):
        pin = entry["recommended"]
        data = path.read_bytes()
        check_pin(data, pin["manifest_size"], pin["manifest_sha256"])
        manifest = json.loads(data)
        assert entry["product_id"] == manifest["product_id"]
        assert pin["release_id"] == manifest["release_id"]
        schemas.append(manifest["schema_version"])
        roots.add(manifest["install_root"].upper())
        saves.add(manifest["saves"]["folder"].upper())
    assert schemas == [5, 5, 4, 3]
    assert len(roots) == len(saves) == len(feed_files)
    assert not inline_pack_problems(read(valid / "inline-schema4.json"))

    baseline = load_inventory(r1)
    target = load_inventory(r2)
    assert baseline.keys() - target.keys(), "the schema-5 target must remove a file"
    legacy_files = [{k: v for k, v in row.items() if k != "pack"} for row in baseline.values()]
    legacy = read(valid / "migration-schema3.json")
    inline = read(valid / "migration-schema4.json")
    for previous, schema, files in ((legacy, 3, legacy_files), (inline, 4, baseline.values())):
        assert previous["schema_version"] == schema
        assert previous["release_id"] != r2["release_id"]
        for field in ("product_id", "install_root", "saves"):
            assert previous[field] == r2[field], field
        assert sorted(previous["files"], key=lambda row: row["path"]) == sorted(files, key=lambda row: row["path"])
    assert legacy["archive"]["file_count"] == len(legacy_files)
    assert legacy["archive"]["total_size"] == sum(row["size"] for row in legacy_files)
    assert not inline_pack_problems(inline)

    vectors = {v["name"]: v for v in read(HERE / "encoding-vectors.json")}
    for vector in vectors.values():
        data = vector["utf8_json"].encode("utf-8")
        check_pin(data, vector["size"], vector["sha256"])
        assert content_id(json.loads(data)["files"]) == vector["content_id"], vector["name"]
    assert vectors["r1-core"]["sha256"] == core["file_list"]["sha256"]
    assert vectors["r1-core"]["content_id"] == vectors["r1-core-alternate-encoding"]["content_id"]
    assert vectors["r1-core"]["sha256"] != vectors["r1-core-alternate-encoding"]["sha256"]
    invalid = HERE / "invalid"
    core_files = json.loads(vectors["r1-core"]["utf8_json"])["files"]
    bad_members = read(invalid / "identity-mismatch.json")["files"]
    assert len(bad_members) == len(core_files)
    assert sum(row["size"] for row in bad_members) == core["archive"]["total_size"]
    assert content_id(bad_members) != core["content_id"]
    layout = next(p for p in r1["packs"] if p["name"] == "layouts")
    core_paths = {row["path"].upper() for row in core_files}
    for case in ("case-collision", "ancestor-collision"):
        members = read(invalid / f"{case}.json")["files"]
        paths = {row["path"].upper() for row in members}
        assert len(members) == len(paths) == layout["archive"]["file_count"], case
        assert sum(row["size"] for row in members) == layout["archive"]["total_size"], case
        assert content_id(members) != layout["content_id"], case
        if case == "case-collision":
            assert paths & core_paths
        else:
            assert any(p.startswith(c + "/") for p in paths for c in core_paths)
    print("OK: schema-5 pins, schema-4 inventory parity, migration baselines, mixed feed and encoding vectors")


if __name__ == "__main__":
    main()
