# Alpha League upload refusals, retries and log

Part of the [League save sync spec](alpha-sync.md). Nothing is ever deleted; kept copies: [profile isolation](alpha-sync-play.md#profile-isolation).

- **Retry**: 503 and 429 honour `Retry-After` (30 s without, at most 300 s); transport failures retry in 30 s; 403 keeps the upload pending (`kept_local` shown) and retries; 401 after one renewal stops until sign-in. During an earlier-build drain, 400, 409, 413 and 422 retain the request and block replacement until a later Play or Update gets it through. For the active build, 409 (conflict, frozen), 422 and 400 keep the local copy in `alpha/kept/`, leave the server copy alone and never resend it.
- **Play and Update (#433)** try each pending upload once, at once, whatever its retry time (a `Retry-After` or an earlier-build refusal included): the identical request, so a request the service already committed only returns its receipt. If it fails, they are refused and the retry time is renewed. The background waits for the retry time; one more than 300 s ahead (the PC clock was set back) counts as due.
- **404** (the service no longer serves that season) drops the confirmation and keeps the upload; nothing goes there again until an answer confirms that season.
- **Log (#420)**: `launcher.log` gets a line starting `alpha sync:` for an upload that was refused, set aside or is retried (HTTP status, the service's error code and reason, mode, action), for uploads waiting because access is not confirmed, for a recovery or capture that failed, for saves that cannot be queued, and for an outbox entry that cannot be read. Only a change is logged, never each retry. A line never holds an account id, a character name, a token, save content or a path: the service's reason loses the name it starts with and passes the diagnostics redactor.

## Refusal messages (#425)

The service's `error` code decides what the player reads, never what is kept or retried. The page's texts are in `keptText` (`src/product/AlphaPlay.tsx`).

| Code of a refused upload | `reason` of `kept_local` |
|---|---|
| `not_eligible` | `access_lost` |
| `rejected`, `invalid_snapshot`, `digest_mismatch`, `too_large` | `rejected` |
| `season_frozen`, `season_ended` | `season_closed` |
| `conflict` | `conflict` |
| any other code, a local problem, or lines with different reasons | `null`: a neutral text that holds for each of them |

A local problem replaces an earlier refusal's reason, a later refusal replaces both, and a receipt clears it. Newer progress can wait behind a refused save, so no text calls the refused one the last.

Play and Update answer `alpha_season_closed`, not `game_build_unsupported` or `account_unavailable`, when this build's season is frozen on access, when the launch, or an earlier build's upload sent by this same Play or Update, is refused with a season code, or when a tracked Play's track is frozen or past its `end`. A refusal stored earlier never decides it: without a current answer it stays `account_unavailable`.
