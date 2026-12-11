# Writing a bank connector

Thank you for helping Solde talk to more banks! This guide gets you from zero
to a tested connector. The short version: copy `fake-bank` (or generate the
skeleton from `templates/connector`), keep every network call inside the SDK,
test against anonymized fixtures, and never trigger a 2FA code during an
unattended sync.

## 1. Start from Fake Bank (or the template)

`crates/connectors/fake-bank` is the reference connector. It is small, fully
commented, and its tests use the shared testkit.

1. Copy `crates/connectors/fake-bank` to `crates/connectors/<bank>` and rename
   the package to `solde-connector-<bank>` (`publish = false`, SPDX headers,
   `[lints] workspace = true`).
2. Declare the crate in the workspace `Cargo.toml` and in `ALLOWED_EDGES` in
   `xtask/src/check_deps.rs` (it may depend on `solde-connector-sdk` only).
   Once it works, register it in `crates/connectors/registry` behind its
   `bank-<bank>` feature. Maintainers own those files: a small separate PR is
   welcome.
3. Replace the fake API calls with your bank's protocol. Document that
   protocol first in `docs/connectors/<bank>/protocol.md`.
4. Keep `stability: Stability::Experimental`: every new direct connector
   starts there, because banks change their private APIs without notice.

If you prefer a smaller starting point, generate the skeleton instead of
copying Fake Bank:

```sh
cargo generate --path templates/connector --name <bank> --destination crates/connectors
```

It writes `crates/connectors/<bank>` with the package `solde-connector-<bank>`,
the connector id `<bank>`, and the 2FA rule already in `login`. It holds no
tests and no fixtures: once it compiles, copy the checks from
`crates/connectors/fake-bank/tests/connector.rs` (section 7). `templates/` is
excluded from the workspace, so the template does not compile in place; the
steps above (workspace `members`, `ALLOWED_EDGES`) still apply before your
first `cargo check`. See `templates/connector/README.md`.

## 2. Dependencies and guardrails

A connector crate may declare as direct dependencies only
`solde-connector-sdk` and the crates listed in
`crates/connectors/allowed-deps.toml` (today `serde`, `serde_json`, `base64`
and `tracing`). The SDK re-exports what you need: `async_trait`,
`NaiveDate`, `http::Url`. In tests, use `testkit::block_on` instead of an async
runtime. Need another crate? Open an issue first.

`tracing` is allowed for structural diagnostics only: log field names and JSON
types, never a value. Bank payloads can be keyed by an account id or a label, so
a log line must never print a key set of an object you did not recognise.

`cargo xtask check-deps` and clippy (`crates/connectors/clippy.toml`) also
reject, in bank connector crates:

- direct sockets and HTTP clients (`std::net`, `reqwest`, `hyper`,
  `tungstenite`), `std::process`, `std::env`, `std::os::`, and `std::fs`
  (outside `tests/`);
- building your own `HttpClient`, `BrowserClient`, `WsClient` or
  `LoginContext`: they come from the app (`ConnectorEnv`, `login`'s `ctx`).
  Tests use `testkit::replay_env`, `live_env`, `record_env`, `interactive`,
  `ScriptedBrowser::client`, `replay_ws`, `live_ws`, `record_ws` and
  `ScriptedWs::client`;
- build scripts, proc-macros, `links`, a crate-local `clippy.toml`,
  `include!`, `#[path]`, `extern crate`, aliases of `std` or of its
  process/env/os/fs modules, and the SDK `testkit` feature outside
  `[dev-dependencies]`;
- attributes that lower `warnings`, `clippy::all`, `clippy::style`,
  `clippy::disallowed_*` or `unsafe_code` (`allow`, `expect`, `warn`,
  `cfg_attr`). The source is checked after removing comments, strings and
  whitespace, and `cargo xtask clippy-connectors` (run in CI) runs clippy
  with the `disallowed_*` lints *forbidden*, which no attribute can lower.

These are guardrails against mistakes and casual misuse, not a sandbox:
code review is the real boundary.

## 3. The contract

Implement `BankConnector` (see `crates/connectors/connector-sdk/src/connector.rs`)
and expose a `manifest()` function plus a constructor taking a `ConnectorEnv`.
The app builds one instance per bank connection, with that connection's own
`HttpClient`, an optional `BrowserClient` and a `Clock`.

- `manifest()`: id, display name, capabilities
  (`Capabilities::none().with_accounts()...`), credential fields, stability.
  Build each credential field with a constructor: `CredentialField::text`
  (a login the bank shows back), `CredentialField::secret` (a password, a code:
  masked), `CredentialField::digits(name, label, length)` (a masked numeric
  code of an exact length, typed on a keypad) or
  `CredentialField::signing_key` (a private key the app turns into a signer,
  see section 5). Chain `.optional()` for a field the member may leave blank
  (a blank optional field is dropped before the credential is sealed) and
  `.constraints(FieldConstraints::between(min, max))` when the bank fixes a
  length. The server checks every declaration — required fields, digits and
  bounds — before it seals anything, and refuses a malformed submission with
  `invalid_credential`. Nothing the form shows is trusted: the declaration is
  the contract.

  The app's "add a bank" dialog has two steps: it lists the connectors the
  server offers, then hands the chosen one to its setup flow. A connector
  never ships code: it names a flow in `setup_flow`, which the web app maps to
  a React component in `apps/web/src/connectors/`. Declare `GENERIC_FLOW` when
  the declared fields are the whole sign-in; add a component of your own (and
  name it here) when a bank needs a step of its own. A flow the app does not
  know is reported plainly, never guessed. Keep the declaration the source of
  truth: the flow must send exactly the declared fields, nothing else.

  A post-submit interaction (an OTP, an in-app validation, a redirect) is not
  a credential field: send it as a `Challenge` from `login`. Never ask the
  member to type a code the bank generated in a form field.
- `login(ctx, prev)`: returns a `LoginOutcome` — your `SessionBlob` (your own
  format, JSON is fine) plus `valid_until`, the instant the bank announced the
  session will stop working. The credentials are in the `LoginContext` (see
  section 4): `ctx.credentials_required()?` in Interactive mode; there are
  none when unattended. When you reuse `prev`, state its expiry again: the app
  never decodes your session. State it at every login, even when nothing
  changed: the engine cannot read it back from your session. In replay,
  `Clock::now()` is midnight UTC of the fixture day, so an expiry earlier that
  day looks already past: when the bank only announces a date, use the end of
  that day (as `fake-bank` does).
- `accounts`, `transactions(since)`, and `positions` and `quotes` if the bank
  has them (the default returns `Unsupported`). A quote is a snapshot per
  instrument: the engine keeps the latest one.

Build DTOs with their constructors, since more optional fields may be added
later: `RemoteAccount::new(id, kind, name, currency).with_iban(..)`,
`RemoteTransaction::new(date, amount_minor, currency, label, status).with_remote_id(..)`,
`RemotePosition::new(name, quantity, currency).with_isin(..)`.
`Challenge`, `ChallengeResponse` and `ConnectorError` may get new variants:
match them with a wildcard arm.

Data rules:

- Amounts are `i64` minor units (`-4290` is -42.90 EUR). Never use floats.
  `Currency` knows how many decimals each ISO 4217 currency has (0 for JPY,
  3 for KWD), and parses amounts for you. A code missing from its table is
  rejected with an error naming it; add it to `ISO_4217` in
  `connector-sdk/src/money.rs`:

  ```rust
  let currency = Currency::new(&wire.currency)
      .map_err(|_| ConnectorError::broken("invalid currency"))?;
  let amount_minor = currency
      .parse_minor(&wire.amount) // "-42.90" -> Some(-4290)
      .ok_or_else(|| ConnectorError::broken("invalid amount"))?;
  ```

- Labels and names are untrusted text. Pass them through unchanged.
- If the bank gives no stable transaction id, leave `remote_id: None` and call
  `ids::synthesize_remote_ids(transactions, last_complete_day)`, once per
  account: synthetic ids are unique per account, not across accounts (the
  engine keys transactions on `(account, remote_id, occurrence_index)`). Read
  `let last_complete_day = clock.last_complete_day();` once, at the start of
  `transactions`, before the first request, so a sync that runs across
  midnight stays consistent. It keeps
  identical twins (two coffees on the same day) by giving them the same
  synthetic `remote_id` and `occurrence_index` 0, 1, ..., and only indexes
  complete booking days: today's id-less transactions are dropped and come
  back on the next sync. Use the `Clock` from the `ConnectorEnv`, never the
  system time. A bank id is unique within the account, so it gets occurrence
  index 0; `with_remote_id(..)` does that for you.
  Id-less pending transactions keep `remote_id: None` (and no occurrence
  index); the sync engine replaces them as a set.
- Build URLs with `Url::path_segments_mut()` and `query_pairs_mut()`, never by
  concatenating bank values.
- Guard pagination: cap the number of pages and treat a `next` page that does
  not move forward as `Broken`.
- **Never store credentials in the session.** The `SessionBlob` is reused by
  unattended syncs, which must not be able to log in with a password. Keep
  only tokens and cookies there. `testkit::check_session_holds_no_credentials`
  fails if the canary password shows up in the session, raw or encoded.
- `CredentialSet`, `SessionBlob` and `SecretString` cannot be printed, cloned
  or serialized. Read them with `expose*()` only where you need the value, and
  never put a secret, a name or an IBAN in a `ConnectorError`.
- Return `ConnectorError::Broken` only when the bank changed something the
  connector cannot handle (an unknown response shape, a status it never
  sends). The sync engine treats it as "this connector is broken": the user
  is notified once and offered to switch the bank to Enable Banking (never
  switched automatically). An expired session, a needed 2FA, a network error
  or a rate limit have their own variants and do not count.

## 4. 2FA: the one rule you must not break

`login` receives a `LoginContext`, built by the app (never by the connector):

- Interactive: the connection owner clicked "sync now". The context holds the
  credentials (`ctx.credentials()`) and a way to ask the user:
  `ctx.challenge(Challenge::Otp { .. })` (or `AppValidation`, `Choice`,
  `Redirect` for a consent page, `Keypad` for a code tapped on the bank's own
  shuffled keypad: the answer is `ChallengeResponse::Positions`, the clicked
  indexes, never the digits).
- Unattended: scheduled, background or MCP sync. The context holds **no
  credentials and no interaction**: `ctx.credentials()` is `None` and
  `ctx.challenge` always returns `ScaRequired`. A connector therefore cannot
  start a password login, the usual OTP trigger, by construction.

**Trusted-device re-login (implemented in the SDK and the engine; no bank
connector declares it yet: Banque Populaire implements it behind a switch that
stays off until its study proves the activation facts).**
[ADR-0005](../adr/0005-unattended-trusted-device-relogin.md) amends the
Unattended rule for banks whose session cannot outlive a schedule (Banque
Populaire, [S2](../spikes/S2-banque-populaire.md)). It adds a third context,
**unattended re-login**: credentials (identifier and password, from their own
sealed blob) but still no interaction. The engine builds it only for a
scheduled sync, of a connector whose manifest declares the capability, on a
connection whose owner opted in, when the saved session carries a device
identity the bank already trusts. Never for MCP or API-token syncs.

You declare it with `Capabilities::none()....with_unattended_relogin()`, and
recognise the context with `ctx.is_relogin()` (it is also
`ctx.is_unattended()`, and `ctx.credentials()` is `Some` with the identifier
and password only). Fake Bank's `relogin` is the reference. In that context
your connector:

- reads the bank's announced next step, with requests **not** marked
  `triggers_sca()`, **before** sending the password, and returns
  `ScaRequired` without sending the password if it names more than the
  password alone (or if reading it needs a marked request);
- sends the password submit as the **only** marked request the context lets
  through: recording on the context that the next step is the password alone
  (`ctx.record_password_only_step()`) lets exactly **one** password submit
  through `ctx.send` per job, the engine's
  retries and a reclaim after a restart included (the engine records
  "password sent" on the job before the submit leaves, and refuses the submit
  if it cannot);
- records on the context that the bank accepted the password, as soon as it
  recognises the answer as a success (`ctx.record_password_accepted().await?`),
  and stops if that fails;
- stops at once with `ScaRequired` if a second factor shows up after the
  password, and with `AuthFailed` if the password is refused: a wrong attempt
  can lock the user's online access;
- knows that any other answer to the password submit (`Network`,
  `RateLimited`, an answer it does not recognise), or a run aborted before
  the success was recorded, ends the job without retry and switches re-login
  off, as a refusal does: the engine never sends the password a second time
  on its own. Once the submit is accepted, later errors follow the normal
  retry table, and those retries reuse the opened session with no second
  submit;
- proves, in its `protocol.md`, the three facts of
  [ADR-0005 § 5](../adr/0005-unattended-trusted-device-relogin.md#5-activation-the-three-conditions-of-the-conditional-go)
  before the capability is enabled in a release.

A connector that does not declare the capability never gets this context:
its unattended context holds no credentials, as described above.

**Redirect consent** (Enable Banking style) is available in the SDK: the
app gives an interactive context a `RedirectTarget` (its callback URL and a
single-use `state`). Build the consent URL from `ctx.redirect_target()`, ask
with `Challenge::Redirect { label, url }`, and check the answer with
`ctx.verify_callback(&callback_url)`: it verifies the callback URL and the
`state` (constant-time) and returns the query parameters (e.g. `code`), or
`ConnectorError::CallbackRejected`. `redirect_target()` is always `None` in
Unattended mode. The sync engine wires the app side: for an interactive job it
builds a `RedirectTarget` from the server's `SOLDE_PUBLIC_URL` and surfaces the
consent URL to the connection owner; the bank then redirects the browser to
`{SOLDE_PUBLIC_URL}/api/v1/connectors/{connector}/callback`, which hands the
answer back to your `login`. Register that callback URL with the bank exactly
as written. `crates/connectors/connector-sdk/tests/redirect.rs` shows the round
trip.

In Unattended mode, reuse `prev` only. If strong authentication would be
needed, return `ConnectorError::ScaRequired` **before sending anything that
could make the bank send an SMS or a push notification**. If you can tell the
session expired (the `valid_until` you returned, or an expiry inside your own
session), return without any request.

Also mark every request that can trigger an OTP with
`HttpRequest::triggers_sca()` and send it with `ctx.send(&http, req)`: the
context refuses it in Unattended mode before it leaves the machine, and
`HttpClient::send` refuses marked requests outright, so they cannot bypass
the context. The testkit fails your tests if an Unattended login even tries.
Marking is **mandatory and checked in review** (the SDK cannot know which
bank request sends an SMS). Forgetting it is not harmless: no credentials are
available in Unattended mode, but an unmarked request that can be sent with
only a session token (for example "send me a new code" or a step-up
endpoint) WILL reach the bank and can make it send an OTP to the user
without anyone asking.

Errors: a challenge the user cancels is `ChallengeCancelled`, one left
unanswered is `ChallengeTimeout` (the context enforces a 5-minute deadline),
a code the bank refuses is `OtpRejected`, wrong credentials are `AuthFailed`.

`LoginContext::sca_requests_sent()` tells how many SCA-triggering requests
the context let through so far, across every `login` attempt made with it:
typically one per fresh password login, none when a saved session is reused.
A retry that asks for a new code without a new password login dispatches
nothing more; one that logs in again (Fake Bank's `otp-retry` scenario) adds
one per attempt. It counts dispatches, not confirmations: a request counted
may still fail in transport. Tests assert it so a connector cannot quietly
trigger the usual OTP twice.

List every OTP trigger of your bank in its `protocol.md`.

## 5. Network access

- **`http::HttpClient`** is the only HTTP path, and it comes from the
  `ConnectorEnv`. It logs method, host and a redacted path (segments with 5+
  digits, or shaped like an IBAN, an e-mail or an opaque token, become
  `{id}`), never query strings, bodies or header values. It refuses plain
  `http://`, caps responses at 16 MiB, does not follow redirects (you see the
  `3xx`), turns `429` into `RateLimited`, and calls the connection's
  `RateLimiter`. Modes: `Live`, `Replay(FixtureSet)` and `Record`.
- **Cookies**: there is no cookie jar in the SDK. Read `set-cookie` with
  `response.header_all("set-cookie")`, keep the `name=value` pairs you need in
  your `SessionBlob`, and send them with `.header("cookie", ..)`. After a
  browser login, `BrowserState::cookie_header(host)` builds that header. A
  login that bounces across several hosts (Banque Populaire's) keeps a small
  jar of its own with domain, path and expiry matching
  (`banque-populaire/src/session.rs`).
- **Crypto and waiting**: `solde_connector_sdk::crypto` gives SHA-256, random
  values (`random_token`, `uuid_v4`), base64 and an OAuth PKCE pair (`Pkce`),
  so a connector needs no crypto crate of its own; `solde_connector_sdk::sleep`
  waits between two polls (an app approval) at the interval the bank
  announces.
- **Request signing**: a bank that authenticates each call with a key (an
  aggregator's application key, say) declares that field as
  `CredentialKind::SigningKey`. The app opens it for every sync, unattended
  ones included (signing triggers no 2FA), and the connector reads it from
  `env.signer()`. It is a `RequestSigner`: it signs bytes and nothing else, and
  the key itself never reaches your code. Keep it and the clock on your
  struct, then mint a JWT with the SDK helper:

  ```rust
  // In `new(env)`: keep what the app opened for this connection.
  let signer = env.signer().cloned();
  // ...

  // In `login`, with the credentials of an interactive run:
  let signer = self
      .signer
      .as_ref()
      .ok_or_else(|| ConnectorError::broken("no signing key"))?;
  let now = self.clock.now().timestamp();
  let token = rs256_jwt(
      signer.as_ref(),
      creds.expose_required("application_id")?,
      &JwtClaims {
          issuer: "issuer.example".to_owned(),
          audience: "api.example".to_owned(),
          issued_at: now,
          expires_at: now + 3600,
      },
  )
  .map_err(|_| ConnectorError::broken("cannot sign"))?;
  // `token` is a `SecretString`: send it, never log it.
  ```

  An unattended `login` has no credentials, so read the application id from
  your saved session instead. `RsaSigner` reads an unencrypted PKCS#8 PEM. The
  key is not a credential: never put it in a `SessionBlob`, and never try to
  read it as text with `ctx.credentials()`.
- **`browser::BrowserClient`** drives the browser-helper service
  (`services/browser-helper/`, see its README) for the login steps that need a
  real browser. Use `with_session`, which always closes the
  session, even on error:

  ```rust
  let cookie = browser
      .with_session(&SessionOptions::default(), |s| Box::pin(async move {
          s.run(&[
              Action::goto("https://bank.example/login"),
              // A username is personal data: keep it out of helper logs too.
              Action::fill_secret("#user", creds.expose_required("username")?),
              Action::fill_secret("#password", creds.expose_required("password")?),
              Action::click("button[type=submit]"),
              Action::wait_for("#dashboard", Duration::from_secs(15)),
          ]).await?;
          Ok(s.state().await?.cookie_header("bank.example"))
      }))
      .await?;
  ```

  Then continue with `HttpClient`. The helper URL must be HTTPS, or plain
  HTTP on loopback only.

  A bank that fills its pages with script can be read through the same browser:
  keep the session's handle (seal it in the session blob), `attach` to it from
  the data reads, `goto_committed` the page and read it with the `html` action
  (`BrowserClient` and `Action`). The helper closes that browser after ten idle
  minutes, and a scheduled sync does this too — it is a render, not a login, so
  it must send no OTP trigger.

  Declare the hosts your flow expects, so a page the bank serves cannot carry
  the session elsewhere: `documents` for the pages that may become the session's
  own, `resources` for what they load, and `auto_admit` for a CDN whose
  hostnames rotate.

  ```rust
  let options = SessionOptions {
      network: Some(NetworkPolicy {
          documents: vec!["bank.example".to_owned()],
          resources: vec!["bank.example".to_owned(), "assets.bank.example".to_owned()],
          auto_admit: vec![],
          auto_admit_max: 0,
      }),
      ..SessionOptions::default()
  };
  ```

  A malformed suffix fails at `create_session`, before any request. A session
  without a policy keeps the transport rule alone; a session with one opens no
  WebSocket.
- **`ws::WsClient`** is the only WebSocket path (first user: Trade
  Republic), and it comes from `env.ws`. It accepts `wss://` only, logs host
  and a redacted path (never the query, headers or frames), caps frames at
  1 MiB, times out the handshake and each `send` or `recv` (30 s by default),
  turns a `429` handshake into `RateLimited`, and does not follow redirects.
  Ping, pong and close frames are handled for you: `recv` returns text and
  binary frames, then `None` once the bank closed the connection. Modes, like
  `HttpClient`: `Live`, `Replay(WsFixtureSet)` and `Record`. WebSocket
  frames cannot be marked `triggers_sca()`: a step that can make the bank
  send an OTP must be an HTTP request sent with `ctx.send` (open an issue if
  your bank only offers it over a WebSocket).

## 6. Fixtures

Tests replay JSON fixtures (format in the `solde_connector_sdk::http` docs):
one file per request, matched on method, path and query, served once each in
file-name order (strict: running out is an error). Group them by scenario
(`day1/`, `expired/`...) and overlay scenarios with `testkit::replay_env`.
`FixtureSet::ignore_query_params` drops cache-busters from the match
(`testkit::replay_env_ignoring` builds the environment with it, for the random
`state`, `nonce` or PKCE challenge a login puts in a URL), and a
hand-written `body_sha256` tells apart two POSTs to the same URL.

To capture real responses, run your connector locally in Record mode
(`testkit::record_env(dir, scrubber, zone)` in an `#[ignore]` test, with your
bank's keys added via `Scrubber::with_key`). Recording never stores request bodies or
request headers, keeps only a few response headers (cookie names only), and
passes everything through `scrub::Scrubber`:

- values under sensitive JSON keys (exact names or parts such as `*name`,
  `*iban*`, `*token*`), numbers included, and sensitive JSON keys themselves;
- IBANs, JWTs, card numbers, e-mails, French and international (E.164) phone
  numbers, and long opaque tokens anywhere in text;
- URL paths, query strings and `Location` headers: values already replaced in
  an earlier body are replaced there too, and secret-looking query parameters
  (`code`, `token`, `sid`...) become `SCRUBBED`.

WebSocket fixtures (format in the `solde_connector_sdk::ws` docs) hold one
connection per file: its path and query, then the frames the bank sent,
served by `recv` in order. Replay them with `env.with_ws(testkit::replay_ws(dir))`
(strict: one file per connection), or script a connection step by step with
`testkit::ScriptedWs`. Record them with `testkit::record_ws(dir, scrubber)`
in its own directory: frames the connector sends (they carry tokens) and
request headers are never recorded, received frames go through the same
scrubber (JSON frames as JSON, `1 A {...}`-style frames as a prefix plus
JSON, anything else as text), and binary frames that are not UTF-8 are
refused.

Fakes are stable within a recording, so twins stay identical and ids stay
consistent. Amounts and dates are not changed. **Then review every file by
hand**: the scrubber is a helper, not a guarantee. `cargo xtask
fixtures-scrub-check` (run in CI) fails on committed fixtures that still
look like real IBANs, cards, JWTs, e-mails or tokens, or that hold any value
(string or number, at any depth) under a secret key such as `pin`, `otp`,
`authorization` or `set-cookie` other than `SCRUBBED`, `0` or the canary.

No real data, ever: no credentials, names, IBANs, account numbers or real
labels in code, fixtures, logs, screenshots, PRs or AI prompts. Use
`Jane Doe`, `FR7600000000000000000000000` and generic labels such as
`CARD PAYMENT SUPERMARKET`. gitleaks runs in CI.

## 7. Required tests

Copy `crates/connectors/fake-bank/tests/connector.rs` and keep each check:

- a full replay (`testkit::full_sync`) with the expected accounts and amounts;
- zero challenge and no OTP-triggering request in Unattended mode
  (`testkit::login_unattended`, which also requires zero requests without a
  session and a zero `LoginContext::sca_requests_sent`; `assert_sends_nothing`
  for a session you know is expired);
- cancelled, timed-out and rejected codes (`ChallengeCancelled`,
  `ChallengeTimeout`, `OtpRejected`), and a retry that asks for a new code
  after a rejection;
- no credentials in the session (`check_session_holds_no_credentials`);
- no secret in logs or errors (`capture_logs`, `canary_credentials`,
  `assert_no_canary`), with the canary (`CANARY-7f3a9c`, allowlisted in
  `.gitleaks.toml`) also in your fixtures' tokens and cookies;
- identical twins kept (`assert_twins_preserved`) and ids stable across runs
  (`assert_ids_stable`);
- a pending transaction becoming booked (`assert_pending_became_booked`);
- if you declare `unattended_relogin`: `testkit::login_relogin` with a
  `RecordingLedger` (it checks no challenge, no refused marked request, at
  most one password submit and its marker first) for an expired session (one
  submit, accepted), a second factor announced (no submit), one after the
  password (`ScaRequired`), a refused password (`AuthFailed`), a ledger that
  cannot commit a marker (`RecordingLedger::refusing_sent` /
  `refusing_accepted`), no trusted device (nothing sent), and the canary in
  the logs;
- edge cases: an empty page, broken pagination, an unknown currency, a
  rejected code.

Build interactive contexts with `testkit::interactive(&io, credentials)`.
Browser logins are tested offline with `testkit::ScriptedBrowser`
(`ConnectorEnv::with_browser(script.client())`). Tests must pass offline.

## 8. Run against your own account

Before opening the PR, try your connector against your own account, on your
machine only. Fake Bank's tests end with an `#[ignore]` test to copy: it reads
credentials from environment variables with `testkit::live_credentials`
(`SOLDE_LIVE_USERNAME`, `SOLDE_LIVE_PASSWORD`...), builds its environment with
`testkit::live_env(Tz::Europe__Paris)` (or `record_env`; IANA zones via
`chrono-tz`), and prints only the outcome:

```sh
SOLDE_LIVE_USERNAME=... SOLDE_LIVE_PASSWORD=... \
  cargo test -p solde-connector-<bank> -- --ignored live
```

Never commit credentials or raw recordings: record outside the repository,
scrub, review, and only then copy fixtures in. Describe the result in the PR
without any data.

## 9. Licensing

Solde is AGPL-3.0-or-later. Do not copy code from projects with an
incompatible licence (for example Apache 2.0 + Commons Clause). Reading them
to understand a bank is fine; write your own code from the documented
protocol.

## 10. Before you open the PR

A checklist to go through before asking for review:

- [ ] The crate is declared in the workspace `Cargo.toml` and in
      `ALLOWED_EDGES`, and the package is `solde-connector-<bank>`
      (`publish = false`, SPDX headers, `[lints] workspace = true`).
- [ ] `docs/connectors/<bank>/protocol.md` lists the endpoints, the amount and
      date formats, the pagination and **every** OTP trigger.
- [ ] `manifest()` keeps `stability: Stability::Experimental` and only declares
      the capabilities you implement.
- [ ] The tests of section 7 are copied and pass offline.
- [ ] `cargo fmt --all --check` and
      `cargo clippy --workspace --all-targets -- -D warnings` pass.
- [ ] `cargo nextest run --workspace`, `cargo xtask check-deps`,
      `cargo xtask clippy-connectors` and `cargo xtask fixtures-scrub-check`
      pass.
- [ ] No real credentials, names, IBANs, account numbers, labels or
      screenshots: code, fixtures, logs and the PR text are clean.
- [ ] The connector was tried against your own account (section 8), and the PR
      only says whether it worked, without any data.
