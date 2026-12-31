# Project account sign-in (native)

Issue [#327](https://github.com/Project-Resurrected/resurrected-launcher/issues/327), part of [#325](https://github.com/Project-Resurrected/resurrected-launcher/issues/325). Code: `src-tauri/src/account/`, commands in `src-tauri/src/app/account.rs`.

Sign-in is optional. Standard play never asks for it and works with no network. A signed-in **Project account** is one global identity reused by every product on this device; each device holds its own session.

## Flow

The launcher follows the project identity service's HTTPS contract (`POST /v1/auth/start`, `/exchange`, `/refresh`, `/logout`, `GET /v1/projects/{project}/access`):

1. Make a PKCE verifier (64 unreserved characters from 48 random bytes) and its S256 challenge ([RFC 7636](https://www.rfc-editor.org/rfc/rfc7636)).
2. Listen on `127.0.0.1:<ephemeral port>` only; `start` with `redirect_uri` exactly `http://127.0.0.1:<port>/callback` ([RFC 8252 §7.3](https://www.rfc-editor.org/rfc/rfc8252#section-7.3)).
3. Open the returned `authorization_url` in the system browser, only if it is `https://discord.com/oauth2/authorize` ([Discord OAuth2](https://docs.discord.com/developers/topics/oauth2)). Any other page is refused and nothing opens.
4. Accept one `GET /callback` whose `state` equals the one `start` returned. Wrong or missing state gets 400 and other paths 404; neither ends the wait, so a stray local request cannot cancel a sign-in. `error=access_denied` is a decline. The reply page has no links or scripts and sends `Referrer-Policy: no-referrer`. The listener closes after that one request.
5. `exchange` the code with the same state and the verifier.

A sign-in ends after 10 minutes (the service's state lifetime) or when `cancel_sign_in` is called. Declined, cancelled and timed out all reject with `cancelled`. A cancel or `sign_out` that lands while the final exchange is in flight wins (#328): the cancel flag is checked again under the sign-in lock before the session is stored, the late tokens are never stored and are ended at the service best-effort, and `sign_out` cancels any open sign-in first.

## Session

- **At rest**: only `{account_id, refresh_token}` and the optional `display_name`, sealed with Windows DPAPI for the current user (`CRYPTPROTECT_UI_FORBIDDEN`, purpose entropy) in `<app local data>/account/session.bin`, written by temp file and rename. DPAPI's MAC refuses tampered bytes; an unreadable file counts as signed out.
- **In memory**: the access token and its expiry. It is renewed 60 seconds before it ends, when missing (after a restart), or once when the service answers 401.
- **Rotation**: every refresh stores the newest refresh token before it is used again. Renewal holds the session lock across the request, so concurrent callers share one rotation and never present a retired token. Sign-out does not wait for that lock (below), and neither does the status: it reads a separate copy of the account id and display name, changed together with the session (#413).
- **Sign-out** is device-local and makes no network call: the session is forgotten at once and `logout` is queued (below). An outage does not block it; other devices stay signed in.
- **Display name** (#375): `exchange` and `refresh` may add `display_name` (the Discord name, presentation only; `account_id` stays the identity for authorization, eligibility and sync). Native keeps it only when, trimmed, it is 1–32 characters, has no control, bidi or line-break character, is not only invisible or filler characters, and is not the `account_id`; otherwise it is dropped and the sign-in stands. Every exchange and refresh replaces it, so a reply without one clears it; sign-out, a lost session and another account never keep it. Sessions stored before #375 load without one.
- **Losing the session**: only a refused refresh (400/401/403: revoked, replaced) signs the device out. Outages, 503 and malformed answers keep the session and report `unavailable`.

## Pending sign-outs (#334)

Sign-out, a cancelled late exchange and a session that could not be sealed all queue the retired refresh token for `logout`, so an outage or throttle cannot leave the session alive at the service.

- **At rest**: `<app local data>/account/logout.bin`, a separate file sealed the same way (current-user DPAPI). It is queued before `session.bin` is removed. If a crash leaves both, the session whose token is pending loads as signed out and its file is removed. Neither file parses as the other.
- **Use**: a pending token is only ever sent to `logout`. It never signs in, renews or authorizes a request, and a new sign-in or another device's session is never in the queue.
- **Retries**: a background worker, started only when the build has a service, sends due entries without holding the session or sign-in locks. Only 204 confirms: the service answers 204 for an ended or unknown session, so any other answer (outage, lost answer, 429, 5xx, other 2xx, 400/401/403) is no proof and is retried. It waits `Retry-After` when given, else 30 s doubling per failure, never more than 1 hour; a clock set back cannot push a due time or the worker's sleep past that hour. Entries survive restarts and are dropped only after 30 days by the local clock, a client-side cap since the service does not state refresh lifetimes (a clock set far ahead drops them early).
- **Bound**: nothing is evicted. With 32 or more pending, sign-in answers `unavailable` before it starts a new session, so the file stays at about 32 entries (a sign-out, a renewal and an open exchange can each add one).
- **Durability**: a pending entry is written before `session.bin` is removed. If that write fails, sign-out still clears the session at once; the entry is retried from memory and the worker rewrites the file every 30 s until it succeeds. A crash before then loses the retry, and the session then lives at the service until it expires. A write that fails after a 204 can leave a confirmed entry on disk; it is only re-sent.
- **Contention**: sign-out never waits for a renewal in flight. It queues the sealed token and forgets the session at once; the renewal, seeing the sign-out, never stores its rotated token and queues it (or the old one, if the renewal failed) instead. During Alpha handoff or a signed-in Standard launch, `while_signed_in_as` holds the session and then the sign-out lock through local handoff and spawn only. Sign-out during this step completes after spawn. Network requests run outside the handoff.

## Alpha access

`get_alpha_access` asks `GET /v1/projects/{project}/access` and answers `eligible`, `not_eligible`, `signed_out` or `unavailable` (with `retry_after` from a 503). Callers deny Alpha on anything but `eligible`. Not being eligible, or an outage, never signs out. The command is `app::alpha::get_alpha_access` (#330): only an `eligible` answer for the signed-in account sets the Alpha eligibility cache, and any other answer clears it.

## Commands (UI: [alpha-play-ui.md](alpha-play-ui.md), #328)

| Command | Returns |
|---|---|
| `get_account_status` | `{state: "unavailable" \| "signed_out" \| "signing_in"}` or `{state: "signed_in", account_id, display_name?}`; local, no network |
| `sign_in` | the new status, after the browser flow |
| `cancel_sign_in` | `true` when a sign-in was open |
| `sign_out` | the new status |
| `get_alpha_access` | `{status: ...}` as above |

New error codes: `account_unavailable` (no service in this build, or it did not answer), `not_signed_in`, `sign_in_refused`. No command takes a URL or returns a token, code, state or verifier; error messages carry none of them, nor the service URL.

## Authorized transport (for #329)

`Account::send(method, path, body)` sends JSON to `/v1/...` on the build-time service with the session's bearer token, renewing once on 401, and returns any other status with its body (64 KiB limit). Paths under `/v1/auth/`, dot segments, `//` and other characters are refused, so callers cannot reach the token endpoints or another host.

`Account::send_as(account_id, ..)` (#329) is the same, but only while `account_id` is the signed-in account, checked under the lock that hands out the token (also after a renewal); otherwise nothing is sent and it is `not_signed_in`. With `Limit::Snapshot` it reads up to 12 MiB and with `Limit::Chat` (the chat pipe's worker) up to 512 KiB, only on `/v1/projects/{project}/` routes; sign-in routes keep 64 KiB. See [alpha-sync.md](alpha-sync.md).

`Account::public_standings()` (#329) is the one credential-free call: `GET /v1/projects/{project}/standings` on the same build-time service and trust roots, with no bearer, cookie, renewal or session state (64 KiB limit). It works signed out and never changes the sign-in.

## Service setup

- **Shipped builds** come in three kinds (#437, [launcher-signing.md](../release/launcher-signing.md#account-and-alpha-league-variables-354-437)): Standard only, Standard with account sign-in, and both with League. The last two take the service base URL at compile time from `PROJECT_ACCOUNT_URL` (a public `https://` host, checked like other catalog URLs). A build without it shows `unavailable` and has no sign-in. Public releases accept only `https://api.projectd2r.com` (#407, `scripts/check_alpha_release.py`).
- **HTTP**: native `ureq` with rustls and WebPKI roots, HTTPS only, no redirects followed, 15 s connect and 30 s whole-request timeouts.
- **Local TLS fixture (#330)**: `Service::with_tls("https://127.0.0.1:<port>", tls)` adds the fixture's own root certificate. Certificate verification stays on; the shipped launcher never builds it.

## Signed account grant (#432)

A grant is the service's signed list of an account's looks, title and badge, made out to one device key. It belongs to the account, not to a mod: the grant, the key and the stored file name no product, and one of each serves every mod. For now the launcher hands it only to PD2R: Era of Destruction and Classic get none until they can use one, and no text suggests they show account looks (#437). It needs no League season. Code: `account/grant.rs`, `account/device.rs`. The launcher asks for it, keeps the last one and hands it to the game. The game alone checks the signature and the device key: the environment, the pipe and every file here can be edited by the player, so nothing the launcher says is trusted.

- **Device key**: an ECDSA P-256 key of the current Windows user, named `Project Resurrected account device`, in the Microsoft software key storage provider, not exportable. The launcher makes it when it is missing, and replaces one that is exportable, of another kind or broken; the game only opens it. Before each request it has the key sign a random challenge, silently: a key that never will again (after a forced password reset, for example) is replaced, and the grants stored for it are dropped. When the key store itself does not answer nothing is replaced: that is a failed call. A grant copied to another computer or Windows user has no matching key. Without a key store (or off Windows) nothing is asked and there is no grant.
- **Request**: `POST /v1/account/grant` with `{"device"}`, the public key `X || Y` as 86 characters of unpadded base64url, as the account that starts the game (`Account::send_as`).
- **Reply**: exactly `version` (1), `device`, `revision`, `issued_at`, `looks` (at most 16, unique ids), `title`, `badge` and `proof`, at most 2048 bytes, no escapes. An entry is `{"id","until"}`: `until` is an exclusive Unix-second end, or null for permanent; `title` and `badge` are an entry or null. Unknown ids pass; the game skips them. The device must be ours and the proof `<key_id>.<86 characters>`. It is stored and passed on compact. A repeated, missing or unknown member makes it a failed call: the proof covers the whole object, so unlike other replies (#414) it cannot gain a member.
- **Stored**: `<app local data>/account/grants.json`, account id to grant text, written atomically. An unreadable file, a grant that no longer passes the check above and one for another device key all count as absent. Sign-out keeps it.
- **Launch**: signed in, both launch paths (Standard Play and League Play) ask once. A good reply is stored and handed off. Any failure except "not signed in" hands off the stored grant of that same account, so an offline start keeps its looks and waits for one failed request, as before. No failure ever blocks Standard.

### Withdrawn entries

The new grant covers the stored one when every look the stored one still holds is in it with an equal or later `until`, and when a title or badge it still holds has any title or badge in its place that lasts as long. So a changed badge keeps the key; the older one can then show from an old copy on that one PC until it ends. An entry that ran out by itself is not missed. "Now" is the new grant's `issued_at`, so this computer's clock plays no part.

When the new grant does not cover the stored one, the launcher deletes the device key, drops every stored grant (all were for that key, whichever account they belong to), makes a new key and asks again. Copies of the old grant are then worth nothing on this device. If the second request fails there is no grant until the next answer.

- **Cut short**: the key is deleted before anything else changes. Stopped before that, the stored grant still shows the difference next time; stopped after, only grants for a deleted key are left, which count as absent. A key that cannot be deleted leaves the stored grant in place, so the next answer tries again.
- **One at a time**: one lock covers the key, the file and the request. A launch behind a running game's request takes what that one stored; a running game's request behind another is a failed call.
- **Device limit**: the service takes at most 5 new device keys per account in 30 days, and each replacement uses one. Its refusal (429) can last up to 30 days and is a failure like any other: the stored grant is used and nothing is retried until the next launch or the game's next request.
- **Limits**: a former owner who deliberately restores old local files keeps the last grant on that device; other players never see it. For example, removing `grants.json` before connecting leaves nothing to compare, so the key stays. A device that never connects again keeps its last grant too.

### Handoff

- `RESURRECTED_ACCOUNT_GRANT`: the grant text, or `null`: signed out, or no grant. No token or account id accompanies it, and the launcher logs neither.
- Standard spawns with the grant only while the same account is still signed in; a sign-out or switch during the request starts it with `null` instead. League keeps its usual signed-in, access and save checks.
- Inherited `RESURRECTED_ACCOUNT_GRANT`, `PD2R_PRESENTATION_PIPE` and `PD2R_CHAT_PIPE` values are stripped from every game, and so are `PD2R_ACCOUNT_APPEARANCE` and `PD2R_GENESIS_FOOTSTEPS`, which older games read and no launcher sets any more. Other products get none of these.
- A signed-in launch also gets its account companion (below) as `PD2R_PRESENTATION_PIPE`. Signed out, or when the pipe cannot be created, there is none and the game keeps its launch handoff only.

### Account companion (#400)

`account::companion::Companion` is the launcher end of the game's presentation pipe (version 1), one per signed-in PD2R launch, Standard or League:

- **Pipe**: `\\.\pipe\pd2r-presentation-<32 random hex>`, created as the first and only instance, message mode, local clients only, with a protected DACL for the current Windows user alone. One request (at most 256 bytes; a larger one gets no reply) and one reply (at most 2048 bytes) per connection; each read and write waits at most 2 s, and an answer not ready within 1.5 s is a failed call. A late grant is still stored, and a replacement it started still ends.
- **Lifetime**: started before the spawn, its name passed only to that game. It stops when that game's exit watch ends, when the spawn fails, and when an account change makes Standard start without the handoff.
- **Account binding**: it holds no credential. Every answer comes from `Account::send_as` for the account that started the game, with the existing project bearer, renewal and limits. The account is checked again when the reply arrives, outside any lock during the request: a reply that lands after a sign-out or switch becomes `null` for `grant` and a failed call otherwise. No token, account id or reply body goes into the environment or the log.
- **Requests**: exactly the contract's members, no escapes or repeats, version 1, tokens `[A-Za-z0-9_-]{16,64}`, character names `[A-Za-z][A-Za-z_-]{1,14}`. Anything else gets `{"error":"bad_request"}`.
  - `grant`: a new signed grant (above), stored and compared like a launch's. Signed out or another account signed in: `null`, so the game owns nothing. Any failure is `{"error":"unavailable"}`: the game keeps the grant it has.
  - `game_open`: `POST /v1/account/games` with `{}`; only `{game, expires_at}` with a valid token passes; other members are dropped.
  - `game_close`: `POST /v1/account/games/close` with `{game}`; `{}` on success.
  - `presentation`: `POST /v1/account/presentation` with `{game, character[, player]}`. Only a presentation with all the contract's members, bound to that game, character and (on renewal) join token, lasting at most 600 s, with at most 16 unique look ids and a well-formed proof passes, rebuilt from those members. The game verifies the proof itself.
  - On those three, signed out or another account is a failed call, never sent as anyone else.
- A late answer is dropped; the game retries after 30 s. Fixture tests drive this through a mock service and a real local pipe; they are not a game check.

### Account whispers (#405)

`account::whispers::Whispers` is the launcher end of the game's chat pipe, one per League launch. This section is version 1 and the whispers of both versions; [version 2](#global-chat-announcements-and-countdowns-430) adds the rest. Its name goes to that game only, as `PD2R_CHAT_PIPE`. Standard gets none.

- **Pipe**: `\\.\pipe\pd2r-chat-<32 random hex>`, with the same access rules and waits as the companion's pipe and one request and reply per connection. A request is at most 4 KB (a larger one gets no reply), a reply at most 16 KB. Ordinary JSON escapes, exactly the members below, no repeats; anything else gets `{"error":"bad_request"}`.
- **Requests**:
  - `{"op":"poll","version":1,"ack":<n>}`: every line up to `seq` n is on screen. The reply is `{"lines":[...]}` with the next lines, repeated until acknowledged: `{"seq","kind":"from"|"to","name","text"}` or `{"seq","kind":"note","text"}`. A `note` is one plain sentence for the player.
  - `{"op":"send","version":1,"id","to","text"}`: `id` is `[A-Za-z0-9_-]{16,64}` and is the service's request id too, so a repeat of either call never sends twice. `{"ok":true}` means queued; `{"error":"busy"}` means eight are already waiting.
- **Never waits**: the pipe only reads and writes the local queue (at most 64 lines and 8 sends). One worker does all network work through `Account::send_as`.
- **Sync**: only while the game's session marker of this run says in-game, when the service's `next_in` says (5 s today, never under 3 s) plus up to 1 s at random. That sync is also the presence heartbeat. 429, 503 and no answer back off from 10 s to 2 minutes, or longer when `Retry-After` says so. Messages that do not fit the queue stay at the service for the next sync.
- **Last message shown**: `whispers.json` in the League sync folder keeps the message store id and the last message the game acknowledged, per account. A worker left from the last launch never moves it back. With none stored, or another store id, the game gets at most the 10 newest messages of the last 24 hours. Messages the player sent are not shown again.
- **Names**: `to` and `name` are PD2R usernames, the name a player chooses once on the website. It is not a character, Discord or Battle.net name. An account has one, the same across characters, modes and seasons, and case is ignored. Every line a player reads says "PD2R username".
- **Sends**: an unanswered send is retried with its id for 30 s, also when a retry meets a 429, because the first try may have arrived. Each refusal is one line: no PD2R username yet, no player with that PD2R username, not in this season, suspended, too many whispers, sign in again, or not available right now.
- **Account binding**: bound to the account that started the game. A sign-out, a switch or a session the service ends clears the queue at once, is answered `{"error":"signed_out"}`, and then the pipe closes. It never comes back for that game. No token, account id or message goes into the environment or the log.
- **Lifetime**: as the companion's. A send still in flight when the game exits may finish; nothing new starts.

### Global chat, announcements and countdowns (#430)

Version 2 of the same pipe, served beside version 1. A version 1 poll never gets the new lines, and a launch whose game asks only with version 1 never sends the service anything new. A game that gets `bad_request` for a version 2 poll has an older launcher and stays with version 1.

| Request | Reply |
| --- | --- |
| `{"op":"poll","version":2,"ack":<n>,"mode":"softcore"\|"hardcore"}` | `{"lines":[...]}` |
| `{"op":"send","version":2,"id","to","text"}` | as version 1 |
| `{"op":"global","version":2,"id","mode","text"}` | `{"ok":true}` (queued) or `{"error":"busy"}` |
| `{"op":"set_global","version":2,"on":<bool>}` | the same |
| `{"op":"block","version":2,"name","blocked":<bool>}` | the same |
| `{"op":"countdown","version":2}` | the same; the answer comes as lines |

- **Lines**: `from`, `to` and `note` as in version 1, and `{"seq","kind":"global","name","mode","text"}` with an optional `title` and `badge` (display ids), and `{"seq","kind":"notice","priority":"info"|"important"|"urgent","text","banner":<bool>}`. `seq` is one counter and rises within a reply. Every result or refusal of a new request is one `note`.
- **Queues**: at most 32 global messages wait, the oldest dropped first. They fill only what whispers and notices leave of a reply and are numbered then. Notices and new requests (at most eight) have their own queues too, so none of this takes a whisper's place, and a global send that is waiting to be retried does not hold up a whisper. One worker sends both, so a request in flight can, for at most the 30 s request timeout.
- **Sync**: the whispers' sync carries `global` once a version 2 poll named the mode; there is no second loop. With no known run of the channel, or a new one, nothing missed is shown. The player's own message comes from the answer to its send. If the service answers `invalid_request` to a sync with `global`, the launch goes on without it.
- **Announcements** show once per account. `notices.json` beside `whispers.json` keeps the ids the game acknowledged until they end, so another launch does not repeat them. An id counts only until that end.
- **Countdowns** (`account::notices`) run on the service's clock, set from each answer halfway through its request, and on this PC's monotonic clock in between, so also while the service is away. The game's poll asks what is due: the remaining time at first sight in a launch and when the end moves, each reminder once, the end, or that it was canceled. A reminder or an end more than 10 s late is skipped, because without polls nothing syncs and the countdown may have moved or been canceled. A countdown first seen after its end says nothing.
- **Banner** is true for important and urgent announcements, and for such countdowns at first sight, from 60 s down and at the end.
- A sign-out clears all of it, as it does whispers.
