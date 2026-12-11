# Bank connections API

The REST routes behind the web's Connections page: connecting a bank, its
sync schedule and source, syncing by hand, answering 2FA challenges, and the
stream of sync events. Everything lives under `/api/v1`, is described in the
OpenAPI document (`apps/web/src/api/openapi.json`, tag `connections`), and
follows the rules of every other route (JSON errors with a stable `code`,
`Cache-Control: no-store`, the CSRF rule for cookie sessions; see
[security-model.md](../security-model.md)).

Code: `crates/api/src/routes/connections.rs` and
`crates/api/src/routes/applications.rs` (handlers),
`crates/api/src/sync_dto.rs` (wire types), `crates/services/src/connections.rs`
(read, schedule, delete, dismiss, applications) and the sync engine behind
`solde-sync-facade` (create, source choice, syncs, challenges, events). How a
sync runs is in [../sync/engine.md](../sync/engine.md).

## Who sees what

A connection belongs to the member who created it, and to nobody else. Every
route answers `404 not_found` for another member's connection, job or
challenge, exactly like an unknown or malformed id; the admin role grants
nothing here. The event stream only carries the caller's own connections.

No response, event or log carries a credential, a 2FA answer, a bank session
or a password: credentials go straight into the engine's zeroizing type and
are sealed at once, answers are handed to the bank's login and dropped.
Errors are a fixed `code` and `message`, never the rejected value.

Some routes need a **browser session** (`403 session_required` with an API
token): creating a connection, replacing its credential and answering a
challenge, because they hand over a secret. Syncing by hand works with both,
differently (see below).

Without the sync engine (an API built with `solde_api::router` alone), the
connector, connection and event routes answer `503 sync_unavailable`.

## Routes

| Route | What it does |
|---|---|
| `GET /connectors` | The connectors this server offers. Each one declares `setup_flow` (the setup form the app renders) and its credential `credential_fields`: `name`, `label`, `kind` (`text`, `secret`, `digits`, `signing_key`), `required`, and `constraints` (`exact_length`, `min_length`, `max_length`, `null` when unbounded). |
| `POST /connectors/{connector_id}/aspsps` | The banks an aggregator application can request consent from (session only). Body `{"credential", "country"?}`; `credential` is a JSON object **serialized into one string** holding the fields the lookup needs (the application id and its signing key). Used for this call only: never stored, never sent back. `country` narrows the list to one ISO 3166-1 alpha-2 code. `422 invalid_credential`, `502 bank_unavailable`. |
| `GET /bank-applications` | The caller's bank applications, oldest first (metadata only, never their credentials). |
| `POST /bank-applications` | Creates an application shared by several connections (session only). Body `{"connector_id", "name", "credential"}`; `credential` holds only the application fields (in Enable Banking: the application id and its signing key). Every connection reusing it keeps its own bank, consent and session. `422 unknown_connector`, `422 invalid_credential`. |
| `DELETE /bank-applications/{id}` | Deletes an application (session only). `409 application_in_use` while a connection still reuses it; `404` for another member's or an unknown id. |
| `PUT /bank-applications/{id}/credential` | Replaces the application's credentials (session only). Every linked connection is re-sealed with the new fields; nothing is synced and no consent is renewed. |
| `POST /bank-applications/{id}/aspsps` | The banks a stored application can request consent from (session only). Body `{"country"?}`. The application's key is used server-side and never leaves the vault. |
| `GET /connections` | The caller's connections, oldest first. |
| `POST /connections` | Connects a bank (session only). Body `{"connector_id", "credential", "application"?}`; `credential` is the connector's fields as a JSON object **serialized into one string** (`"{\"username\":\"...\",\"password\":\"...\"}"`): one flat object of strings, at most 64 KiB. Every required field must be filled; an optional field left blank may be omitted (a blank optional field is dropped before sealing); nothing else is accepted. Values are checked against the declared format and bounds (`digits`, `exact_length`, `min_length`, `max_length`) before anything is sealed. With `application`, `credential` holds only the per-connection fields (the bank choice) and the application supplies the rest. `422 unknown_connector`, `422 invalid_credential`, `404` for another member's application. The connection starts with an automatic schedule (every six hours). |
| `GET /connections/{id}` | One connection (see "Connection view"). |
| `DELETE /connections/{id}` | Disconnects: the credential, session, jobs and schedule go; the accounts it created and their transactions stay. |
| `PUT /connections/{id}/credential` | Replaces the credential (session only), checked like at creation: required fields filled, optional blanks omitted, values within their declared format and bounds. |
| `PUT /connections/{id}/schedule` | `{"interval_seconds", "enabled"}`: 3600 (hourly) to 604800 (weekly), else `422 invalid_interval`. The next run is one interval from now. Scheduled syncs run unattended. |
| `PUT /connections/{id}/source` | `{"source": "direct" \| "enable_banking"}`: the owner's choice of source (ADR-0001). `409 source_already_active`, `409 enable_banking_required` (no Enable Banking connection yet), `409 not_a_direct_connection` (an Enable Banking connection has no source to choose). |
| `POST /connections/{id}/proposal/accept` | Accepts the standing "switch to Enable Banking" proposal: the same switch as above. `409 no_proposal`, or `409 enable_banking_required` when the offer is `set_up`. |
| `POST /connections/{id}/proposal/dismiss` | Hides the proposal until the direct connector breaks again. `409 no_proposal`. |
| `POST /connections/{id}/sync` | Syncs now: `202` with the job. From a session the sync is **interactive** (the bank may ask for 2FA); with an API token it runs **unattended** and never asks (a bank that wants 2FA leaves the job `needs_user_action`). A connection that already has a job returns it, taken over for the owner when it was queued or waiting; a running job, or a bank switched to Enable Banking, answers `409 sync_conflict`. |
| `GET /connections/{id}/challenge` | The waiting 2FA challenge (`200`), or `204` when none waits. |
| `POST /challenges/{challenge_id}/answer` | `{"answer": "..."}` (session only): the code for `one_time_code`, the URL the bank redirected to for `redirect`, an empty string for `app_approval`, and for `keypad` the six **clicked positions** as a string of digits — each one an index into `challenge.keypad.keys`, never the code's digits. A challenge that expired or was answered already is `404`. |
| `GET /sync-jobs/{job_id}` | One job. |
| `GET /events` | The caller's sync events (`text/event-stream`, see below). |

## Connection view

```json
{
  "id": "…", "connector_id": "fake-bank", "application_id": null, "source": "direct",
  "schedule": { "interval_seconds": 21600, "enabled": true, "next_run_at": "…" },
  "active_job": { "id": "…", "connection_id": "…", "status": "needs_user_action",
                  "trigger": "scheduled", "attempts": 1, "created_at": "…", "finished_at": null },
  "latest_job": { "…": "the most recent job, whatever its status" },
  "challenge": { "id": "…", "connection_id": "…", "kind": "one_time_code", "url": null, "keypad": null },
  "needs_user_action": true,
  "proposal": { "offer": "switch", "broken_since": "…" },
  "consent_valid_until": "…"
}
```

- `needs_user_action`: the active job waits for its owner. The web shows an
  action-required banner; syncing by hand (from a session) resumes the same
  job interactively.
- `proposal`: the direct connector is broken, Enable Banking could take over,
  and the owner has not dismissed it. `offer` is `switch` when the owner has
  an Enable Banking connection, `set_up` otherwise (nothing is created on
  their behalf). The source never changes by itself.
- `challenge.url`: for `redirect` challenges only, the bank's consent page.
  Show it as a link; never open it for the member.
- `challenge.keypad`: for `keypad` challenges only (absent or `null` otherwise),
  `{"keys": ["2", "7", …], "columns": 5}` — the labels in the order the bank's
  page shows them, and how many columns to lay them out in. The answer is the
  six positions the member tapped, as indexes into `keys`: send `"501983"` for
  the sixth, first, second, tenth, ninth and fourth keys. It is `null` for
  every other kind. The bank re-shuffles the keypad on each load, so never
  reuse a previous one.
- `consent_valid_until`: when the bank announced its consent or session stops
  working, in RFC 3339 UTC, or `null` when it announced nothing. Only the
  connection's owner sees it. The web app derives its renewal notices from it
  (D-14, D-3, D0); a past instant on a healthy session means "unknown", not
  "expired".
- `application_id`: the bank application this connection reuses, or `null`.
  The web groups connections that share one application, but each keeps its
  own bank, consent, session, schedule and jobs: a failure on one never hides
  the others.

## Sync events

`GET /api/v1/events` keeps a server-sent event stream open. Each event's
`event` name equals the `type` field of its JSON `data`:

```text
event: challenge_raised
data: {"type":"challenge_raised","connection_id":"…","challenge":{"id":"…","connection_id":"…","kind":"one_time_code","url":null}}
```

| `type` | Fields | When |
|---|---|---|
| `ready` | | First event of every stream: the subscription is live. |
| `job` | `connection_id`, `job_id`, `status` | A job was queued, started, retried or finished. |
| `challenge_raised` | `connection_id`, `challenge` | A 2FA challenge waits: show the modal now. |
| `challenge_answered` | `connection_id`, `challenge_id` | The answer reached the bank's login. |
| `challenge_expired` | `connection_id`, `challenge_id` | The challenge stopped waiting without an answer: five minutes passed, or its job stopped. Close the modal. |
| `needs_user_action` | `connection_id`, `job_id`, `reason` | A job now waits for its owner. `reason`: `strong_auth_required`, `session_expired`, `challenge_rejected`, `challenge_cancelled`, `challenge_expired`, `callback_rejected`. |
| `source_proposal` | `connection_id`, `offer` | The direct connector broke: the proposal stands (once per breakage). |
| `source_recovered` | `connection_id` | The direct connector works again: the proposal is withdrawn. |
| `lagged` | | The client fell behind and events were dropped: read the state again. |

An idle stream gets a comment every 15 seconds, and the response carries
`X-Accel-Buffering: no` so nginx does not buffer it (see
[../reverse-proxy.md](../reverse-proxy.md)). Nothing is replayed: on
(re)connecting, wait for `ready`, then read the connections; from then on no
change is missed. When the server shuts down, the stream ends.

### Showing the 2FA modal

1. Keep `/events` open while the Connections page (or the whole app) is
   shown.
2. `POST /connections/{id}/sync` from the session. The job arrives as `job`
   events (`queued`, `running`).
3. `challenge_raised` arrives as soon as the bank asks (well under two
   seconds after the bank's request). Show the modal; post the answer to
   `/challenges/{challenge_id}/answer`.
4. `challenge_answered`, then a final `job` event (`succeeded`, `failed` or
   `needs_user_action`). After five minutes without an answer,
   `challenge_expired` and `needs_user_action` (reason `challenge_expired`)
   arrive instead.

Without the stream (it failed, or a proxy blocks it), poll
`GET /connections/{id}/challenge` every second or two while a job is
`running`, and `GET /sync-jobs/{job_id}` until the job is final.

The web app (`apps/web/src/sync/SyncEvents.tsx`) keeps the stream open on
every signed-in screen. When a sync the member started gets no event within
five seconds, or a job is found running while the stream is down, it reads
`GET /connections` (which carries each connection's challenge and active
job) every two seconds until that job stops running. The Playwright
scenarios in `apps/web/e2e/` check the dialog with the stream live, refused,
buffered by a proxy and blocked by the browser.
