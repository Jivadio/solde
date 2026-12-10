# The sync engine

How Solde runs a bank sync: which job runs, on which connection, what it may
ask the user, how failures are retried, and how fetched transactions land in
the ledger without duplicates. Code: `crates/sync` (engine) and
`crates/storage` (the tables the engine drives). Issue: M3 step 3. The REST
routes that drive it (connections, syncs, 2FA, events) are described in
[../api/connections.md](../api/connections.md).

## Jobs

A **sync job** is one run of one bank connection. It never holds credentials:
it only records how it was started and where it stands.

| Field | Meaning |
|---|---|
| `trigger_kind` | `scheduled` (the scheduler), `mcp` (the MCP server), `user_interactive` (the connection owner clicked "sync now") |
| `status` | `queued`, `running`, `needs_user_action`, `succeeded`, `failed` |
| `attempts` | how many times a worker claimed it (the first run is attempt 1) |
| `next_attempt_at` | when a queued job becomes claimable (retry backoff) |
| `worker`, `fencing_token`, `lease_expires_at` | who holds the lease, and the fence that proves the claim is current |

**At most one active job per connection.** Active means `queued`, `running`
or `needs_user_action`. A partial unique index enforces it on both backends,
so two simultaneous triggers (a schedule tick and an MCP call, say) create
one job: the second call returns the job already there.

Only terminal jobs (`succeeded`, `failed`) free the connection for a new one.

## Leases and fencing

A worker claims a due job with
`Store::claim_due_sync_job(worker, now, lease_until)`. The claim flips the job
to `running`, records the worker, bumps `fencing_token` and sets
`lease_expires_at`.

While the job runs, a background task renews the lease every 10 seconds
(lease: 30 seconds), **including while a 2FA challenge waits**. That is what
keeps a four-minute challenge from losing its job to another worker.

Every renewal and every finish carries the fencing token
(`renew_sync_job_lease`, `finish_sync_job`). A worker whose token moved —
because its lease expired and another worker claimed the job — can no longer
write anything: it leaves the job alone. The moment the heartbeat loses the
lease, the run itself is cancelled (the sync future is dropped, rolling back
its open store transaction), so a stale worker stops writing instead of
racing the new one.

A job killed mid-run (process restart) is reclaimed once its lease expires:
`claim_due_sync_job` also picks `running` jobs whose lease ran out.

## Scheduler

`SyncEngine::poll_once(now)` does two things:

1. turns every due schedule into a `scheduled` job (and moves the schedule to
   its next run);
2. claims and runs at most one due job.

A schedule is one row per connection (`sync_schedules`): a fixed interval
(v1: no cron; the suggested default is one sync every six hours, so at most
four a day), `next_run_at` and an `enabled` flag. A disabled schedule never
runs. Creating a connection gives it that default schedule
(`services::default_schedule`, first run six hours later), and its owner
changes it with `services::set_connection_schedule` (one hour to one week,
the next run one interval from the change). A direct connection whose bank
the owner switched to Enable Banking gets no scheduled job.

Each due job runs in its own task (at most four at a time), so one connection
waiting on a 2FA challenge never delays the others. On shutdown the loop stops
claiming, aborts the running jobs, and their leases expire: the next start
reclaims them, and the challenges they parked are removed with them.

`spawn_scheduler` runs `poll_once` every 5 seconds. On shutdown the server
stops claiming new jobs; a running job finishes its atomic phase, and any
lease left behind expires on its own. Nothing else to clean up.

## Who may ask for what

- Any sync of a connection is reserved to its **owner** (`owner_user_id`),
  in their household. Another member gets `NotFound`, exactly like an unknown
  id: nothing about the connection leaks.
- `SyncTrigger` (what MCP holds) starts **unattended** syncs only.
  `InteractiveSync` is a separate trait, so a `SyncTrigger` holder has no
  method that could ask for a 2FA challenge, even when Cargo unifies the
  `intake` feature into the build (`tests/ui/mcp_cannot_request_interactive_sync.rs`).
- The engine checks ownership again when it runs the job: an interactive job
  it started for someone other than the connection owner runs unattended.

## Two-factor authentication

A connector gets a `LoginContext`:

- **Interactive** only for a `user_interactive` job requested by the
  connection owner. The context has the credentials and a `Challenge` sink;
  the engine's `ChallengeRegistry` parks each challenge under an id and waits
  for `ChallengeIntake::answer_challenge`, up to `SyncConfig::challenge_timeout`
  (the SDK's five minutes by default; the login context gets the same
  timeout). An unanswered challenge then fails the login with
  `ChallengeTimeout`, so the job goes to `needs_user_action`. Only codes and
  app approvals can be completed today (redirect challenges are parked and
  shown, but the engine sets no callback target yet).
- **Unattended** for everything else. No credentials, no interaction: a
  connector that would need strong authentication returns
  `ConnectorError::ScaRequired` before sending anything, and the job goes to
  `needs_user_action`.
- **Unattended re-login** (ADR-0005), a narrow exception for a `scheduled`
  job only, see [Unattended re-login](#unattended-re-login-adr-0005). Still no
  interaction; it adds the identifier and password, and lets one password
  submit through.

## Unattended re-login (ADR-0005)

A bank whose session cannot outlive a schedule, but that stops asking for a
second factor once a device is trusted, may log in again without the owner.
The engine builds the re-login context only when **all** of these hold:

1. the job's trigger is `scheduled` (never `mcp`, never an API token);
2. the connector's manifest declares `Capabilities::unattended_relogin`;
3. the owner opted in on that connection
   (`SyncEngine::set_unattended_relogin`), so its re-login secret exists;
4. the job holds no re-login marker yet.

Whether the bank trusts the device (a device identity in the saved session)
and what it announces as the next step are the connector's to check, at each
run. The connector reads the announcement with **unmarked** requests only;
if anything but the password alone is announced it returns `ScaRequired`
before the password (`needs_user_action`, nothing reaches the owner's phone,
and re-login stays on). Otherwise it records that fact on the context
(`record_password_only_step`), and the context lets **one** marked request
through: the password submit. Every other marked request, before or after,
is refused (`ScaRequired`).

The budget is one submit per job, retries and reclaims included, kept by a
**write-ahead marker** on the job (`sync_jobs.relogin_marker`, schema v19),
written by `Store::mark_sync_job_relogin` as its own write, fenced by the
job's token, outside the run:

- `sent` is committed before the submit leaves; if that write fails or the
  token moved, the submit is refused and nothing is sent (a store error is
  retried as usual: no attempt was spent);
- `accepted` is committed when the connector recognises the bank's answer as
  a success (`record_password_accepted`), before it uses the new session.

| End of the run | Job | Re-login |
|---|---|---|
| success, `accepted` committed | as usual (later errors follow the retry table; retries reuse the session, never a second password) | stays on |
| second factor announced before the password | `needs_user_action` | stays on |
| second factor after the password (`ScaRequired`) | `needs_user_action` | switched off, secret erased |
| password refused (`AuthFailed`) | failed | switched off, secret erased |
| anything else after the submit (`Network`, `RateLimited`, an unrecognised answer, `accepted` not committed) | failed, **no retry** | switched off, secret erased |
| job reclaimed or retried with `sent` but not `accepted` | failed, nothing sent | switched off, secret erased |
| job reclaimed or retried with `accepted` | plain unattended (reuses the saved session) | stays on |

The re-login secret is its own sealed blob (`bank_connections.sealed_relogin`,
the `relogin` AAD domain, see [Where the credentials live](#where-the-credentials-live)).
The opt-in is not exposed through the API, MCP or the web app yet: only the
engine method exists, and its caller must offer it to the owner in a browser
session only. No connector shipped to users declares the capability yet: a
connector may only once its study proved ADR-0005 § 5's three facts. Fake Bank
declares it to show and test the flow.

`needs_user_action` stays active: it blocks new jobs for the connection,
schedule ticks included. The next unattended trigger finds that job instead of
creating another. Only the owner resumes it, with
`Store::resume_sync_job`, which flips it back to `queued` with the
`user_interactive` trigger and a fresh retry budget; there is no way (and no
plan) to force a fresh job while one waits.

The same call takes over a job that is still `queued`, so an interactive
request never runs unattended because a scheduled one got there first. A
running job cannot change context mid-flight: the owner's request answers
`conflict` until it ends.

## Events

Every change a connection owner may want to see at once is published on the
engine's `EventBus`, for that owner only, and reaches the API through
`SyncEvents::subscribe`:

- a job queued (trigger, resume, schedule), claimed, retried or finished;
- `needs_user_action`, with the reason (strong authentication, expired
  session, refused code, cancelled or expired challenge, refused callback);
- a challenge raised (once it can be answered), answered, or expired: a
  challenge that stops waiting without an answer, because it timed out or its
  job was cut short, always says so;
- a source proposal when the direct connector breaks, and its withdrawal when
  it works again.

Events hold ids, kinds and statuses only. The bus is a bounded in-memory
broadcast (256 events): a subscriber that falls behind gets `lagged` and
reads the state again; nothing is stored or replayed. The server closes the
bus on shutdown, which ends every open stream.

## Source choice

The source rules of ADR-0001 (`sync::source::BankSource`) are persisted per
connection (`bank_connections.sync_source`, `direct_broken_since`,
`proposal_dismissed`, schema v4) and applied by the engine:

- After every run of a direct connection, its outcome goes through
  `BankSource::record_outcome`: `ConnectorError::Broken` marks the direct
  connector broken (one `source_proposal` event per breakage), a success marks
  it healthy again. Other failures (2FA, network, rate limits, store errors)
  say nothing about the connector. The source never changes here.
- The proposal stands while the direct connector is the active source, is
  broken, and the owner did not dismiss it. It offers `switch` when the owner
  has an Enable Banking connection (a connection to the `enable-banking`
  connector), `set_up` otherwise; nothing is created for them.
- `ConnectionDirectory::choose_source` is the only way the source changes: an
  explicit owner request (choosing a source, or accepting the proposal),
  checked by `BankSource::switch_on_user_request` (already active, no Enable
  Banking connection).
- While Enable Banking is the bank's source, its direct connection imports
  nothing: no scheduled job, triggers answer `conflict`, and a job queued
  before the switch ends without calling the connector.

Reconciling the two sources' transactions at the switch
(`dedup::plan_switch`) needs the Enable Banking connector's first fetch, so it
runs with that connector (issue #45); this step only records the choice.

## Failures and retries

`attempts` counts claims; retries follow `attempts - 1` delays: 1 s, 4 s,
16 s. One budget covers both transient kinds: a job gets **one run and at
most three retries**, then fails.

| `ConnectorError` | Outcome |
|---|---|
| `Network` | retry (backoff above), then failed |
| `RateLimited { retry_after }` | retry after that delay (capped at 6 h, or the backoff when absent), then failed: the delay says *when*, never whether |
| `ScaRequired`, `SessionExpired` (unattended) | `needs_user_action`, no OTP, no automatic retry |
| any error after an unattended re-login's password submit without a recorded success | see [Unattended re-login](#unattended-re-login-adr-0005): failed without retry, except `ScaRequired` (`needs_user_action`) |
| `OtpRejected`, `ChallengeCancelled`, `ChallengeTimeout`, `CallbackRejected` | `needs_user_action` (the owner must act again) |
| `AuthFailed`, `Broken`, `Unsupported` | failed, no retry |
| any future variant | failed (fail closed) |

A store failure (a busy lock, a hiccup) is treated as transient and retried.
Data the ledger cannot map (`InvalidIngestion`, an unmappable date or
currency) fails the job without retrying, and so does a vault error: a wrong
master key or a tampered blob never heals, so three retries would only add
noise. A run cancelled because another worker took the job over is never
finished by the old worker at all.

## Where the credentials live

The engine is the only user of `solde-secrets`. A connection row holds two
opaque ciphertexts, sealed with the instance vault (AES-256-GCM, key id in the
envelope, see `docs/adr/0002-crypto-rotation.md`):

- `sealed_credentials`: the credential blob the API/MCP delivered as one
  string (the fake bank's `{"username": ..., "password": ...}`), sealed under
  the `credentials` AAD domain;
- `sealed_session`: the connector's `SessionBlob` bytes, sealed under the
  `session` domain;
- `sealed_relogin` (schema v19, usually empty): the re-login secret of
  ADR-0005, only the identifier and password copied from the credential when
  the owner opted in, sealed under the `relogin` domain and bound to the
  connection id. A re-login blob cannot be swapped with, or opened as, any
  other sealed value. It is opened on its own path, for a scheduled re-login
  only: an unattended run never opens `credentials` to log in. Never
  returned by the facade, the API or MCP (only whether it is set:
  `SyncEngine::unattended_relogin_enabled`), never logged. It is erased (set
  back to empty) when the owner turns the option off, replaces the
  credential (`Store::set_connection_credentials` clears it in the same
  write), switches the bank to Enable Banking (`Store::set_connection_source`
  clears it in the same write, whatever route asked for the switch), when a
  re-login attempt fails (see above), and dropped with the connection. A key
  rotation re-seals it like every other row (`Vault::needs_reseal`, then
  `Vault::reseal` with the `relogin` domain).

A **shared bank application** (`bank_applications`) holds the fields common to
several connections (in Enable Banking the application id and its signing
key), sealed under the `application` domain and bound to the application id.
It belongs to one member and never replaces a connection's own secrets: when
a connection is created with an application, the engine opens the application,
merges its fields with the connection's own bank choice (the stored
application wins over a stale client copy), and seals the complete blob under
the new connection id as before. Each connection keeps its own bank, consent,
session and schedule; rotating the application's credentials re-seals the new
fields into each linked connection, without starting a sync or renewing a
consent. Rotation is not one transaction across connections: a connection
created with the application at the very same moment can keep the previous
fields until the next rotation. That narrow race touches only the owner's own
connections; existing connections are never attached by the migration.

The session is persisted as soon as a login succeeds, so the next unattended
run reuses it without any credential and without any 2FA. Credentials are
opened only for an interactive run (and, for a re-login, its own blob only).

A connector that authenticates its requests with a **key** rather than a login
(future Enable Banking) declares that field as `CredentialKind::SigningKey`.
The engine opens that one field from the sealed credentials for every run,
unattended ones included, and turns it into a `RequestSigner`: a capability
that only signs bytes, handed over in `ConnectorEnv`. It never becomes a
`CredentialSet`, so no connector can read it as text or start a login with it.
Signing starts no 2FA; the request-marking rules above are unchanged.

`LoginOutcome::valid_until`, when a connector sets it, is the instant the bank
announced its session (or consent) will stop working. The engine:

- records it in `bank_connections.consent_valid_until` (schema v5), even when
  it is already past: the renewal notices (D-14, D-3, D0) and the
  "re-authorise" state read that date without opening the sealed session. The
  API exposes it as `consent_valid_until` on the connection view and the web
  app computes the notices there; they are in-app only (no email or push);
- writes it **best-effort**, once the session is saved: the column only feeds
  notices, so a store hiccup must never undo a consent the owner just gave (a
  redirect state cannot be replayed). The next successful login re-announces
  it;
- leaves the last known date alone when a connector announces nothing, so a
  session revalidation cannot erase a consent that is still valid. The known
  date can then go stale (past) until the next announced expiry; the notices
  must read a past date on a healthy session as "unknown", not as "expired";
- fails an already expired instant with `SessionExpired` (`needs_user_action`)
  before any data call, after noting the date.

A connection is created through `ConnectionDirectory::create_connection`,
which checks the credential like below, inserts the row, seals the credential
under the new connection's id and stores it, then sets the default schedule;
if any step fails, the row is removed again. `CredentialIntake::submit_credential`
replaces it later. Both check the blob against the connector
manifest before sealing it: a JSON object of strings, every declared field
present and filled, nothing else. A malformed blob fails at submission, not
as a failed job later, and no value reaches a log or an error. The blob is
parsed by borrowing from the zeroizing buffer it came in, so no second copy
of a secret is allocated; only `CredentialSet` keeps the values, and it wipes
them on drop.

## Consent redirects

An aggregator (Enable Banking) authenticates the owner once, on the bank's own
page, then works from a saved session. The engine drives that round trip:

1. For an interactive job, the engine builds a `RedirectTarget` from
   `SOLDE_PUBLIC_URL`: `{public}/api/v1/connectors/{connector}/callback` plus a
   fresh single-use `state` (two UUIDv7s). Without a public URL it passes no
   target, and the connector must use another way (or answer `ScaRequired`).
2. The `state` is remembered in the in-memory challenge broker (its SHA-256
   only) for `redirect_timeout` (15 minutes by default: a bank page is not an
   SMS code).
3. The connector asks for a `Challenge::Redirect`; the broker links it to that
   state, and the facade exposes the consent URL to the connection owner.
4. The bank redirects the browser to the callback route, which forwards the raw
   query to the engine. The engine finds the challenge by the state's hash and
   hands the full callback URL back to the connector, which verifies scheme,
   host, path and state in constant time before using the code.
5. The state is consumed: a second callback answers 404, like an unknown one.
   An abandoned job drops it with the challenge, and a job killed outright
   (aborted, process stopped) leaves it to a guard that clears it when the run
   ends, or to the next registration once it expired.

The callback route is unauthenticated by design (the browser comes from another
origin): the single-use `state` is the capability. It returns nothing about the
connection, and an unknown, expired or already used state gets the same neutral
404.

## Account mapping

Each fetched bank account is looked up by `(connection_id,
remote_account_id)` in `account_sources`. On first sight the engine creates a
local account (kind, name, IBAN, currency as reported) owned by the
connection owner, and one authoritative source for it. Later syncs reuse the
same local account.

The bank's balance is **not** stored as the opening balance directly: the
ledger's `current_balance` is `opening balance + booked transactions`, while
the bank already includes those booked rows in its balance. So the engine
stores `bank balance − booked total` (in the account currency) after each
ingest. That is stable across syncs (both sides grow together) and correct on
the very first one, so the app shows exactly what the bank reports instead of
counting the synced rows twice.

## Account discovery and claims

A fetched account is matched to the household ledger in this order:

1. its source, keyed on `(connection_id, remote_account_id)`: an `Active`
   source feeds the account, a `pending_claim` one writes nothing;
2. a **refused** claim for the same normalized IBAN and member: while a
   private account with that IBAN remains, the claim stays refused and the
   IBAN is not requested again. If that account is deleted, nothing is left
   to protect and the next sync creates the claimant's own account;
3. exactly one account with that IBAN the connection owner can already see:
   this connection is linked as an `Active`, non-authoritative source, and
   the account's existing source keeps authority (a manual account with no
   source receives the first one as authoritative);
4. exactly one account with that IBAN the owner cannot see: that is another
   member's private account. The claim and the `pending_claim` source are
   recorded in **one serialized transaction**
   (`Store::record_account_claim`), so an acceptance racing with the sync can
   never be undone. An already accepted claim writes the source `Active` at
   once; a refused one writes nothing. No balance and no transaction is
   written until the owner shares the account;
5. no account carries the IBAN: a new account owned by the connection owner.
   Several carry it: ambiguous, so the remote account is skipped (the job
   goes on) and nothing is written; the log names the connection and the
   remote account, never the IBAN or an account id.

Accepting a claim (`services::accept_claim`) grants the requested permission
(never downgrading a stronger grant the claimant already holds), activates
the claimant's pending sources on that account (non-authoritative), and
settles the claim, all in one serialized transaction. A plain share does the
same and also settles the grantee's claims on that account: a pending or
refused claim becomes accepted, because an explicit share is an agreement.
Refusing keeps the source quarantined and blocks the same IBAN for that
member.

A claim is keyed on `(household, normalized IBAN, requester)`: a member with
several connections claims an IBAN once, and a refusal survives the deletion
of a source or of the target account (the target is cleared, the decision
stays). Deleting an account **cancels** its pending or accepted claims; if
an account with the same IBAN appears later, the cancelled claim reopens as
pending for the new target. The claimant's view (`services::PendingClaim`)
never carries the other member's account id, name, balance or transactions,
and masks the IBAN.

The engine checks access against a snapshot taken when the job starts: after
a revocation, a surviving source is skipped, and a revocation that commits
while a job is already running takes effect on the next sync. Setting the
opening balance edits the account, so it happens only when the owner's
permission allows it; a shared read-only account still receives its
transactions.

Deduplication after a share relies on the ingestion key
`(account_id, remote_id, occurrence_index)`: identical bank ids are never
stored twice. Transactions a bank reports **without** an id are replaced only
within the connection that imported them, so two sources can each keep a
pending row of the same payment until the bank books it under an id.

## Idempotent ingestion

`Store::ingest_transactions(account_id, rows, covered_from, covered_through, now)`
runs atomically, inside the store's serialized write transaction.

- **Key**: `(account_id, remote_id, occurrence_index)`, enforced by a partial
  unique index when both id fields are present. `remote_id` alone is not
  enough: identical twins share a synthetic `remote_id` and differ by
  `occurrence_index`.
- **Booked never regresses.** Importing a booked row whose key already exists
  is a no-op; a pending row becomes booked in place, keeping its local id.
- **Pending → booked under a new id.** The bank may book a pending row under
  a different id (or none). Booked rows whose key is new are paired one-to-one
  with pending rows of the same booking date, amount and currency, pending
  first by local id (creation order), booked by `(remote_id,
  occurrence_index)`. A paired row adopts the booked key and status, so its
  local id survives. If more than one candidate exists on a side, the pairing
  is deterministic but arbitrary — the honest outcome for genuinely identical
  twins.
- **Id-less pending rows** (`remote_id` and `occurrence_index` both empty)
  are one replaceable set — but only the set **this connection** imported:
  every ingested row records its `source_connection_id`, and a manual
  transaction (no source connection) is never touched by a sync.
- **Identified pending rows** inside the fetched window that a successful
  fetch no longer returns were cancelled or amended: deleted. The window is
  `covered_from ..= covered_through` (`covered_through` is the last complete
  booking day, `covered_from` is the start of the requested history), so a day
  the fetch did not ask about is never touched, and another source's rows are
  left alone. An incomplete fetch must not call ingestion at all.
- **Invalid input is refused**: a booked row without an id, an id without an
  occurrence index (or the reverse), a blank id, or the same key twice in one
  batch. Nothing is written.

The engine asks for `backfill_days` (14) of history from the connector's
clock, so the first sync of an account has some history; a longer outage is a
documented limitation (the window only moves forward with the clock).

## Positions and quotes

For an investment or life-insurance account, the same sync also asks the
connector for its holdings (`positions`) and their prices (`quotes`), when its
manifest declares those capabilities. Both are **snapshots, not history**:

- `Store::replace_positions` drops the account's rows and writes the fresh
  fetch, so a holding the bank no longer reports disappears, with its price;
- `Store::upsert_quotes` keeps one price per `(account, ISIN)`, the latest win.

Each holding also keeps its **average cost** (`unit_cost`), when the bank
gives one, and both prices are exact decimals: a bank prices to more decimals
than the currency has, so rounding happens once, after multiplying by the
quantity. The sync then values the account: each position is worth its market
value, else quantity × latest price, else quantity × average cost; the account's
balance is that total, so a securities account shows a value even before its
first quote. A holding that cannot be valued leaves the balance unknown rather
than understated, and an empty portfolio reports nothing (not zero). A later
sync that fetches the holdings and cannot value them clears the opening balance,
so a sale never leaves the previous valuation on screen.
`current_balance` stays opening balance plus booked transactions, and the
valuation is written through the same opening-balance alignment as a bank
balance.

## Re-running after an interruption

A job that failed halfway is retried from the start. Ingestion is idempotent,
so rows already stored are recognised by their key, missing ones are added,
and the id-less pending set is replaced atomically. Cleanup of identified
pending rows happens only after a successful, complete fetch.

## Reconnecting a bank

A connection's `account_sources` rows die with it (the foreign key cascades),
so the bank's own account ids would be lost. `account_identities` keeps, per
login (household, owner and connector), which local account a bank account id
stands for, independently of any connection. The owner is part of the key
because a bank account id is only unique within one login: two members each
connecting their own Trade Republic account must not share (or adopt) the same
accounts. Discovery order is:

1. this connection's source;
2. the IBAN (shared or private accounts, with the claim flow);
3. the account identity (a previous connection of this login already linked
   this bank account), used when there is no IBAN or it matches no account;
4. a new account.

So removing a bank and adding it again feeds the same accounts and
transactions; a member who can no longer see a linked account gets nothing
written, never a duplicate.

## Acceptance

`crates/sync/tests/acceptance.rs` replays the fake bank offline and checks the
issue's scenario:

- a connection with no reusable session, synced by the scheduler, ends in
  `needs_user_action` and never surfaces a 2FA challenge;
- an MCP trigger finds that same job, still without a challenge;
- the owner resumes it: exactly one OTP, then a successful sync;
- a second sync stores nothing twice;
- another member gets `not found` and creates nothing.

`crates/sync/tests/connections.rs` checks the connection facade: creating a
connection seals its credential and schedules it, a broken direct connector
gives one proposal and never switches, and once the owner switched to Enable
Banking the direct connection imports nothing.

`apps/server/tests/connections.rs` runs the whole API against the engine and
the demo Fake Bank, on SQLite and PostgreSQL: every route's ownership and
errors, an interactive sync whose 2FA challenge reaches the SSE stream in
under two seconds, and an unanswered challenge ending in `needs_user_action`.
The credential and the 2FA answer carry the test canary, which must appear in
no response, event, log line or database row. The demo bank replays fixtures
recorded on 2026-01-15, so `RegistryConnectors` reads its dates with that
day's clock (`solde_connector_registry::fixed_clock`), not today's.
