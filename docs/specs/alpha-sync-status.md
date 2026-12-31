# Alpha League status

Part of the [League save sync spec](alpha-sync.md).

## Status (`get_alpha_league_status`, local)

Local only: it reads the in-memory cache and the launcher's sync files, never the network. Everything but `season` and `public_standings` is about the **signed-in account**; signed out, those fields are empty.

| Field | Value |
|---|---|
| `state` | `unavailable` (no pinned season or no account service: shipped builds) or `available` |
| `season` | this build's pinned season (`PROJECT_ALPHA_SEASON`), in every `available` answer. The service's confirmed season stays internal: it scopes uploads, and Play refuses (`game_build_unsupported`) when it differs. |
| `account_id` | the signed-in account, or `null`. Never the account whose files the save folder holds. |
| `eligible_until` | unix s until the last `eligible` answer for the signed-in account counts (300 s), or `null` |
| `sync` | the signed-in account's own progress: `kept_local` (conflict, refusal, lost role, a local problem, or an upload of another season or build kept here) over `pending` (`retry_after`) over `committed` (time of the last matching receipt) over `none`. `kept_local` carries the refusal's `reason` ([alpha-sync-refusals.md](alpha-sync-refusals.md#refusal-messages-425)). |
| `public_standings` | `{season, fetched_at, softcore, hardcore}`: the public board (top five each; rank, character, class, level, fallen), the same for every viewer, or `null` |

**Public standings** are account-free: `Account::public_standings` sends `GET /v1/projects/{project}/standings` to the same build-time service and trust roots with no bearer, cookie, renewal or session state, so they show signed out, denied, before any play and whatever Play mode is selected. Selecting a mode makes no account call. The answer is kept only when it names this build's season, `frozen: false` and `provisional`; rows carry no ownership (a character name never implies an account) and no `mine`. The board is separate from the eligibility cache: sign-out, a switch, expiry or a refusal never touch it, and it never reveals anyone's progress.

**Public board dropped** (emits `product-state-changed`): any failure (transport, non-200, 429 or 503, malformed), a freeze, a board of another season (an old one, or a rollover past this build's pin) or one not provisional sets it to `null`; the getter also hides one older than 600 s. A `Retry-After` only lengthens the next wait, up to 300 s.

**Eligibility cleared** (each emits `product-state-changed`): sign-out, an account switch or expiry (within 5 s); a refusal (`eligible: false` or 403), an outage (transport error, 5xx, unreadable answer) or a lost session. The UI rereads the status on the event. `get_alpha_access` clears the cache on every answer but `eligible`, an outage included.
