# ADR-0005: Unattended Password Re-Login on a Trusted Device

- Status: accepted (decided by the maintainer on 2026-12-08; partly
  implemented, see "Implementation", and not enabled in any release until the
  conditions in "Activation" hold)
- Date: 2026-12-08
- Amends: the `Unattended` rule of [ADR-0001](0001-architecture-v1.md)
- Builds on: [ADR-0002](0002-crypto-rotation.md) (vault and key rotation)

## Context

[ADR-0001](0001-architecture-v1.md) makes scheduled, background and
MCP-triggered syncs strictly `Unattended`: they never start an interactive
2FA/SCA challenge, and they **hold no credentials**. A session saved after a
user-initiated login is all they get
([writing-a-connector.md § 4](../connectors/writing-a-connector.md#4-2fa-the-one-rule-you-must-not-break)).

The Banque Populaire study ([S2](../spikes/S2-banque-populaire.md)) shows a
bank where that rule cannot carry an automatic sync:

- the bank's session dies after **10 minutes idle** and 4 hours at most, and
  its 269-second access token has **no refresh token** (S2 § 2.3, § 4.4), so a
  saved session is dead by the next scheduled run;
- after one approval in the bank's app, the device becomes **trusted**: the
  next logins from it ask for the identifier and **password only**, with no
  second factor (S2 § 2.4, § 4.5).

So the only thing that outlives a session is a trusted device, and it still
needs the password. Under the current rule, Banque Populaire's direct connector
can serve user-initiated syncs only, and AC3 (an `Unattended` sync for 24 hours
or more without an OTP) is not met. The study handed the choice to the
maintainer: keep the rule and record a waiver, or amend the rule by ADR for a
conditional go ([S2 § 0, § 6](../spikes/S2-banque-populaire.md#0-verdict),
[M1 synthesis § 3](../spikes/M1-synthesis.md#3-open-decisions), decision 1).

The maintainer chose to amend the rule. This ADR is that amendment.

## Decision

### 1. What is allowed, and only that

An unattended sync **may log in again with the stored password** when, and
only when, all of the following hold:

1. **The connector declares the capability.** Its manifest opts into
   trusted-device re-login. A connector that does not declare it keeps the
   ADR-0001 rule unchanged: its unattended context holds no credentials.
2. **The connection owner opted in explicitly, for that connection.** The
   option is off by default, set by the owner in a browser session (never
   through an API token or MCP), shown on the connection, and can be turned
   off at any time. Enabling it on one connection says nothing about the
   owner's other connections.
3. **The bank already trusts the device.** The saved session carries the
   device identity the bank bound to an earlier, user-approved second factor
   (for Banque Populaire, the `termId`, S2 § 2.4). No device identity, no
   re-login: the first trust is always created by an interactive sync of the
   owner, with the owner approving the second factor.
4. **The bank announces no second factor before the password is sent.** The
   connector reads the bank's announcement of the next step first, and only
   through requests **not** marked `triggers_sca()`, which cannot make the
   bank send a second factor. If it names anything other than the password
   alone, the connector stops there (see § 3). It never sends the password and
   then looks. The password submit is the only marked request the re-login
   context lets through (§ 2); if reading the announcement needs a marked
   request, the connector cannot re-login and returns `ScaRequired`.
5. **The trigger is the schedule.** Scheduled syncs may re-login. A retry
   of a scheduled job, or its reclaim after a lost lease, a restart or a
   shutdown, may re-login only while the job holds no "password sent" marker
   (§ 2, written before the submit leaves). Once a submit was accepted, a
   retry reuses the session it opened and sends no second password; a job
   marked "sent" but not "accepted" fails closed (§ 2, § 3). A sync
   triggered through MCP or with an API token stays as in
   ADR-0001: it reuses the saved session and nothing else, so neither path
   can make the server use the password.

Nothing else changes: an unattended sync still **never starts an interactive
challenge**, never answers one, never polls an app approval, and the request
marking of `triggers_sca()` still applies. A re-login is a password login with
no interaction, not a second kind of 2FA.

### 2. A third login context

Today the SDK has two `LoginContext` kinds, interactive and unattended. This
ADR adds a third, **unattended re-login**, built by the engine only under § 1:

- `ctx.credentials()` holds the fields the re-login needs (the identifier and
  the password), opened from the re-login secret of § 4, never from the
  connection's interactive credentials;
- `ctx.challenge(..)` always returns `ScaRequired`, as in unattended mode;
- `redirect_target()` is `None`;
- the connector reads the bank's announced next step with requests **not**
  marked `triggers_sca()` only. The one marked request the context lets
  through is the password submit, and it is the one the write-ahead
  "password sent" marker below covers: a marked request goes through
  `ctx.send` only after the connector has recorded, on the context, that the
  announced next step is the password alone; the context then lets **one**
  password submit through and refuses every other marked request, before or
  after it. A bank whose announcement can only be read with a marked request
  cannot re-login: the connector returns `ScaRequired`. The SDK cannot read
  the bank's protocol, so whether the connector records that fact honestly,
  and whether its unmarked requests really send nothing to the user, is
  checked in review and by the connector's tests, as request marking is
  today;
- the budget is **one password submit per job**, the engine's retries and a
  reclaim after a lost lease, a restart or a shutdown included, not one per
  run. The job's marker is therefore **written ahead**: an aborted run never
  returns (a lost lease drops the run and rolls back its open store
  transaction, a restart or a shutdown aborts it, and the job is reclaimed
  once its lease expires, see
  [engine.md, Leases and fencing](../sync/engine.md#leases-and-fencing)), so
  nothing may wait for the run's result:
  - before the password submit leaves, the engine commits "password sent" on
    the job as its own write, fenced by the job's token and outside the run's
    store transaction. If that write fails, or the token moved, the submit is
    refused and never sent;
  - when the connector recognises the bank's answer as a success, it records
    that on the context, and the engine commits "accepted" on the job the
    same way before the run goes on. If that write fails, the run stops, and
    the job counts as "sent" without "accepted";
  - a retried or reclaimed job that finds "sent" without "accepted" counts
    the attempt as spent and fails closed: no re-login context, and the
    connection's re-login is switched off and its secret erased (§ 3). One
    that finds "accepted" gets no re-login context either: it reuses the
    session the accepted submit opened (§ 1.5);
- `sca_requests_sent()` counts the password submit like any other dispatch, so
  tests assert at most one per job, across its retries.

The exact type and method names are left to the implementation; the
behaviour above is the contract.

### 3. When the bank asks for more

- **A second factor is announced** (before the password): the connector
  returns `ScaRequired` without sending the password. The job goes to
  `needs_user_action`, the state that already waits for the owner's
  interaction and blocks the schedule, with the reason "device trust expired".
  The owner gets the event on the sync stream and the in-app notice; nothing
  reaches their phone, because the password was never sent.
- **A second factor appears after the password anyway**: the connector stops
  at once, answers nothing, and returns `ScaRequired`. The connection's
  re-login is then **switched off** and the re-login secret erased (§ 4): the
  bank broke condition 1 of "Activation", and a repeat would push unwanted
  notifications on every scheduled run.
- **The bank refuses the password**: `AuthFailed`, no retry, and the re-login
  is switched off and its secret erased. Three wrong passwords lock online
  access at Banque Populaire (S2 § 5), so an unattended job must never spend a
  second attempt. The owner turns it on again after a successful interactive
  sync.
- **Any other answer to the password submit** (a transport error or a
  timeout on the submit itself, a rate limit, an answer the connector does
  not recognise as a success), **or a run aborted before "accepted" was
  recorded** (§ 2): the job ends **without retry**, whatever error the
  connector returns (`Network` and `RateLimited` included), and the re-login
  is switched off and its secret erased, as for a refusal. The password may
  have been wrong (a keypad mapping that drifted silently), so the outcome is
  treated as a spent attempt: the engine never sends the password again on
  its own, and the next scheduled jobs reuse the saved session only. Only a
  recognised success keeps re-login on.
- **After an accepted submit**, later errors (a `Network` error on an account
  or transaction page, say) follow the engine's normal retry table; those
  retries reuse the session the submit opened and send no second password.
- **The keypad cannot be mapped** (an image the connector does not recognise):
  the connector stops without sending the password and returns
  `ScaRequired`.

In every case the next step is the owner's: a user-initiated sync, which may
use the second factor, renews the device trust and the session.

### 4. Custody of the password

- **Its own sealed blob.** The re-login secret is a separate column on the
  connection, distinct from `sealed_credentials` and `sealed_session`. It holds
  only the identifier and the password. It is written when the owner opts in,
  in that browser-session request: the engine opens the connection's
  `credentials` blob, copies the two fields and seals them under the
  `relogin` domain. No sync runs at that moment; condition 3 of § 1 (a device
  the bank already trusts) is checked at each scheduled run, not at opt-in.
- **Sealed by `solde-secrets`.** AES-256-GCM with the instance vault, key id in
  the envelope, fresh nonce per seal, and the rotation flow of
  [ADR-0002](0002-crypto-rotation.md): `rotate`, re-seal every row where
  `needs_reseal` holds, then `drop_previous`. The re-login secret is one more
  kind of row in that flow.
- **Its own AAD domain.** It is sealed under a `relogin` domain, distinct from
  the `credentials`, `session` and `application` domains, and bound to the
  connection id. A re-login blob can therefore not be swapped with, or opened
  as, any other sealed value, and the engine opens it on a separate code path:
  an unattended run never opens `credentials` to log in, and the re-login
  password comes only from the `relogin` domain. (Unattended runs already
  open the `SigningKey` field of `credentials` to sign requests,
  [engine.md, Where the credentials live](../sync/engine.md#where-the-credentials-live);
  that path is unchanged and never yields a login secret.)
- **Never exposed.** Only `sync` opens it (the dependency rule already keeps
  `secrets` out of `api`, `mcp` and `services`). No API or MCP route returns
  it, no DTO or event carries it, no log prints it. The API shows only whether
  re-login is on. The value is held in a type without `Debug`, `Display`,
  `Serialize` or `Clone`, zeroized on drop, consumed by the connector and never
  cached between runs.
- **Erased** when the owner turns the option off; when the connection is
  deleted (`DELETE /connections/{id}`, which already drops its credential and
  session); when the owner replaces the connection's credential
  (`PUT /connections/{id}/credential`: the opt-in has to be given again with
  the new one); when the bank's source switches to Enable Banking, at the
  engine's single switch point, whichever route asked for it
  (`PUT /connections/{id}/source` or
  `POST /connections/{id}/proposal/accept`): direct scheduled syncs stop, so
  the custody would serve nothing, and switching back to the direct source
  needs a new opt-in; and after any § 3 outcome that switches re-login off.
  Erasing means the column is set back to empty, not that the row is kept
  unreadable.

### 5. Activation: the three conditions of the conditional go

The rule is amended now, but the capability is **not enabled in a release**
for a connector until its study proves three facts on a real account, recorded
in that study. For Banque Populaire they are the open items of
[S2 § 7](../spikes/S2-banque-populaire.md#7-still-to-confirm):

1. **A second factor is announced before the password.** On an untrusted
   device, the bank's first step must say that a second factor will follow,
   before the password is sent (`bp-spike relogin`). If the Sécur'Pass only
   shows up after the password, the conditional go fails: an unattended run
   could not stop without pushing a notification to the owner's phone. The
   same run must also show that, on an untrusted device, the first
   `authenticate` call (the one that carries the announcement, in its
   `MetadataCallback.factors`, S2 § 2.1 step 5) sends nothing to the owner's
   phone: only then may the connector send it **unmarked** in the re-login
   context (§ 1.4, § 2). Until that is proven, S2 § 3 marks it
   `triggers_sca()` as a precaution, and the re-login context refuses it.
2. **The keypad images are stable per digit.** The same digit must give the
   same image across sessions (`login` / `relogin` hashes); otherwise the
   password cannot be typed without the user.
3. **The device trust lasts long enough.** Measured at +1 day, +7 days,
   +30 days and +90 days (`relogin`). The maintainer records the measured
   duration, and whether it is long enough, in an amendment note to this ADR
   before activation; AC3's "SCA at most once per 90 days" is the target.

If condition 1 or 2 fails, this ADR does not apply to Banque Populaire: the
direct connector stays user-initiated only, AC3 is not met, a waiver is
written in [`docs/release/waivers.md`](../release/waivers.md), and Banque
Populaire users get automatic syncs through Enable Banking. If condition 3
gives a short trust, the maintainer decides whether the gain is worth the
password custody, and records it here; if it is not, the same waiver is
written.

Any later connector that wants the capability proves the same three facts in
its own `protocol.md` or study, and its review checks them. For such a
connector, condition 1 reads in its general form: **the connector can stop
before any request that makes the bank send a second factor**. A bank that
shows its second factor only after the password, but sends nothing to the
user until a further request can meet it, provided the connector stops
before that request and the password budget and outcomes of § 2 and § 3 still
hold. La Banque Postale is such a case: its second factor shows only after
the authentication POST, but the push goes out only on a further click
([protocol.md § 3 and § 4](../connectors/banque-postale/protocol.md#3-authentication-post));
whether its POST sends nothing on an untrusted device is still to confirm
there.

## Drivers

- Automatic syncs for banks whose sessions cannot outlive a schedule, without
  any unsolicited 2FA notification.
- The user's control: nothing is held for an unattended run unless the owner
  asked for it, on that connection.
- Keep the guarantees checkable: one more AAD domain, one more context kind,
  the same vault and the same dependency rules.

## Alternatives considered

- **Keep the rule** and record the waiver drafted in `waivers.md` (rejected by
  the maintainer: Banque Populaire would have no direct automatic sync).
- **Reuse `sealed_credentials`** for unattended logins (rejected: the
  interactive login fields, not just a signing key, would become openable by
  every scheduled run; a separate blob under its own domain keeps the
  unattended path narrow and lets the opt-in erase exactly what it created).
- **Keep the bank session alive** by pinging it every few minutes (rejected:
  it fights the bank's 10-minute idle limit and 4-hour cap, and still dies at
  4 hours).
- **Allow re-login from MCP or API-token syncs too** (rejected: a leaked token
  or a prompt-injected agent could then make the server use the password).
- **Ask for the password at each scheduled run** (rejected: that is not an
  unattended sync).

## Consequences

Positive:

- Banque Populaire can have a direct automatic source, once the three facts
  hold.
- The rule stays fail-closed: any announced factor, any refused password, any
  unknown keypad image stops the run before the bank is asked for more.

Negative:

- **The unattended path now handles the password.** The baseline does not
  change: `sealed_credentials` already holds the identifier and password of
  every direct connection, and the saved session already holds the device
  identity, both sealed by the same vault, so a stolen dump together with the
  key already yields them (and without the key, still nothing). What changes
  is their use: for an opted-in connection, the server opens and sends the
  password on a schedule, without the owner present, so a flaw in the
  scheduled code path can now reach it, and the automated logins keep the
  bank's device trust alive with no fresh user approval. This is the real
  cost of the conditional go, and the opt-in is per connection for that
  reason.
- Account lock: a wrong password or a silently changed keypad would burn an
  attempt at the bank. The budget is one submit per job, recorded before the
  submit leaves so a restart or a lost lease cannot reset it (§ 2), and any
  answer to it other than a recognised success switches re-login off, so an
  unattended path spends at most one attempt before the owner acts.
- One more secret kind in the rotation flow, one more context kind in the SDK
  and its testkit, and one more schema change (both backends).
- The bank's access token carries write scopes (S2 § 3). Read-only still holds
  only through the connector code and its host allow-list.

## Implementation

Built (schema v13):

- the third `LoginContext` kind, `LoginContext::unattended_relogin`, with
  `Capabilities::unattended_relogin`, `record_password_only_step`,
  `record_password_accepted` and the `ReloginLedger` the engine implements;
  the testkit's `login_relogin` and `RecordingLedger`
  ([writing-a-connector.md § 4](../connectors/writing-a-connector.md#4-2fa-the-one-rule-you-must-not-break));
- the per-job `sent` / `accepted` markers (`sync_jobs.relogin_marker`,
  `Store::mark_sync_job_relogin`, fenced by the job's token), the § 3
  outcomes and the fail-closed reclaim
  ([engine.md](../sync/engine.md#unattended-re-login-adr-0005));
- the `relogin` vault domain and its column (`bank_connections.sealed_relogin`,
  both migrations), erased as § 4 lists, and covered by the rotation flow;
- the owner's opt-in as engine methods (`SyncEngine::set_unattended_relogin`,
  `unattended_relogin_enabled`);
- Fake Bank declares the capability and shows the flow with its `relogin*`
  fixtures.

- the Banque Populaire connector's re-login
  ([protocol.md § 6](../connectors/banque-populaire/protocol.md#6-unattended-re-login-adr-0005)):
  the first step read before the password, a stop on anything but the
  password alone or on a keypad it cannot read, one marked submit, the
  acceptance recorded first. It is **switched off**
  (`RELOGIN_ACTIVATED = false`): its manifest does not declare the capability
  until the three facts of § 5 are recorded here, and turning it on is also
  what sends the first `authenticate` call unmarked.

Not built yet: the opt-in in the API (browser session only) and the web app,
and the "device trust expired" reason on `needs_user_action` (today such a job
reports the generic strong-authentication reason).

## Follow-ups

- Run S2 § 7 items 1 to 3 and record the results in the S2 report, then an
  amendment note here with the trust duration.
- Implementation, in order: the third `LoginContext` kind and its testkit
  checks; the per-job "password sent" and "accepted" markers, written before
  the submit and fenced by the job's token, that keep retries and reclaims
  from sending it again and fail the job closed (§ 2, § 3); the `relogin`
  vault domain and its column (both migrations, schema parity, rotation);
  the per-connection opt-in in the API and the web app; the
  "device trust expired" reason on `needs_user_action`; the Banque Populaire
  connector (built, switched off, see "Implementation").
- `docs/security-model.md` gains the custody rules once the column exists.
