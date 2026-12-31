# Alpha League challenges

Part of the [League save sync spec](alpha-sync.md).

## Challenges (`get_alpha_challenges`, #355, #378)

`GET /v1/projects/{project}/challenges` is sent with `Account::send_as` as the signed-in account (bearer, renewed once on 401, 64 KiB JSON limit). No UI reads it yet. The answer is the account's one track, merged by the service from both modes: `{season, build, frozen, end?, catalog: {revision, sha256}, completed, objectives: [{id, label, value, target, done}], rewards: [{id, label, objectives, reward, unlocked}], facts: {key: count}}`. The command answers it as parsed (`end` is `null` when not configured). Sizes come from the season's pinned catalog; no objective or milestone count is fixed here. It is refused whole unless it is consistent: catalog revision from 1 and a 64-hex SHA-256; `end` as `YYYY-MM-DDTHH:MM:SSZ`, a real UTC time from 1970; ids `a-z`, `0-9`, `-` (1-40), unique across objectives and milestones; labels of 1-80 characters; each objective's `target` at least 1, `value` at most `target` and `done` exactly when they are equal; `completed` the number done; milestone `objectives` strictly growing up to the number of objectives, `unlocked` exactly when `completed` reaches it; fact keys printable ASCII. It fails closed and the command caches nothing:

| Case | Error |
|---|---|
| No pinned season or no account service | `account_unavailable` |
| Signed out (nothing is sent) | `not_signed_in` |
| Alpha League not installed (nothing is sent) | `product_not_installed` |
| Signed out or another account signed in while the request ran | `not_signed_in` |
| Non-200 (404 in a season without a catalog), unreadable JSON or the wrong shape | `account_unavailable` |
| `season` other than this build's pinned season, or `build` other than the installed Alpha release id | `game_build_unsupported` |

## Confirmed-track and catalog files (#378, #382)

`pd2r-challenges-track.txt` in the Alpha save folder, PD2R's confirmed-track format (`docs/features/season-challenges/`): `pd2r-challenge-track 1`, `season`, `revision` and `catalog-sha256` (the answer's `catalog`), `state open` (`closed` when `frozen`), `end <unix seconds>` (plain unsigned digits; only when the answer has `end`), then `objective <id> <value> <target> [done]` in order and `milestone <id> unlocked|locked`. LF line ends, no BOM.

`pd2r-challenges-catalog.json` beside it: the season's pinned catalog, the exact bytes of `GET /v1/projects/{project}/challenges/catalog` (bearer as the track, renewed once on 401, at most 256 KiB as PD2R's `CatalogCap`; 404 when the season has none), accepted only when their SHA-256 is the track's `catalog.sha256`.

- **Written** from the track above, the catalog first and then the track, each as the account that played, for this season and the profile's Alpha release id: after each Play pull, into the staged folder so it arrives with the profile's swap; after each matching receipt, only while the save folder holds that upload's own profile, replacing the files atomically (`<name>.tmp` flushed, then renamed over it) even while the game runs. The track is written only with its catalog: freshly fetched and verified, or already in the folder with the track's SHA-256.
- **Tracked Play (#387).** A fresh access response containing `challenge_catalog_sha256` requires a matching open track and exact catalog before save publication and spawn. A null or malformed pin, a closed or elapsed track (`alpha_season_closed`), an unavailable pair or a catalog mismatch refuses Play. The previous files cannot authorize another session. Only omission permits the legacy fallback.
- **Kept** on unpinned Play or after an upload on any failure (unreachable, non-200, malformed, another season or build; for the catalog also 404, over 256 KiB or a SHA-256 mismatch): Play and sync go on as before and the profile keeps its last confirmed pair; the track never moves to a catalog revision whose bytes are not in the folder. Neither file is ever uploaded (not synced names) and a snapshot carrying either is refused.
- **Profile-scoped**: both travel with their profile when the folder is parked and come back with it; a profile swapped in without a fetched track keeps only its own earlier files, or none. With no game running, the background pass removes both once another account than the folder's owner is signed in.
