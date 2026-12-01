# S1 — Trade Republic feasibility study

*Task S1 of the V1 plan (issue #34). Status: **measured on a real account on
2026-12-01**; one account, one run, and the session lifetime confirmed the next
day through another client on the same account (§ 4.5).*

Provenance: the protocol notes come from two independent open-source clients —
[pytr](https://github.com/pytr-org/pytr) (MIT) and
[Cloeille/picsou-finance](https://github.com/Cloeille/picsou-finance)
(`services/tr-auth`, no recognised licence, so **facts only, no code copied**) —
and from the probe in `spikes/trade-republic/` run against the maintainer's own
account. Where the two disagree, § 2 says which one the live run confirmed.

No real data appears here: counts, field names, event-type names and date spans
only, never an amount, a label, an ISIN, a price, a cookie or a phone number.

## 0. Verdict

| Criterion (issue #34) | Verdict | Evidence |
|---|---|---|
| Phone + PIN login works | **Yes** | § 4.1 |
| 2FA completes | **Yes**, in-app confirmation | § 4.1 |
| Positions are reachable | **Yes** | § 4.2 |
| 90 days of transactions are reachable | **Yes** — 30 items spanning 206 days; depth beyond that unmeasured | § 4.3 |
| Quotes arrive over the WebSocket | **Yes**, push-based | § 4.4 |
| No captcha or anti-bot bypass needed | **Yes**, the v2 login sends no WAF token and no browser | § 4.1 |
| A session is reusable without an OTP for an `Unattended` sync | **Yes, for about 24 h** — then a new login | § 4.5 |

**Bottom line: go, with a daily re-authentication.** The direct connector is
feasible for login, 2FA, positions, history and quotes, with no anti-bot
bypass, and its session survives about 24 hours. That makes it an automatic
source *within a day*, not a set-and-forget one: a scheduled sync inside the
window works unattended, and the first sync after it needs the connection owner
(`SessionExpired` → action required). The plan's M6 must say so (§ 6).

Two protocol facts matter beyond the go/no-go:

- **`portfolio` no longer exists on protocol 31.** The live run answers
  `BAD_SUBSCRIPTION_TYPE`, "Unknown topic type: portfolio.31"; positions come
  from `compactPortfolioByType` instead (§ 2.5, § 4.2). Any client that only
  knows `portfolio` — pytr included — silently loses positions.
- **The handshake is not the validation point.** `connected` comes back before
  any topic is checked, so a wrong topic only surfaces on the first `sub` — and
  a `C` frame for one subscription arrives interleaved with another's answer
  (§ 2.4). Both cost the probe a debugging round.

## 1. The question

Solde's plan makes Trade Republic the only automatic source of securities
positions in V1, and the Enable Banking study already showed that the PSD2
channel does **not** provide them
([enable-banking.md § 5.1](enable-banking.md)). Everything therefore rests on
the direct connector being possible. The spike answers four questions the plan
cannot answer from the outside:

1. can a client log in at all (phone + PIN), and how does 2FA behave;
2. does the account expose positions;
3. how far back does the transaction history go;
4. do quotes arrive over a WebSocket, and can a session outlive the login
   without a new OTP (the `Unattended` rule of
   [ADR-0001](../adr/0001-architecture-v1.md)).

The rule from the issue that shapes all of this: **scheduled, background and
MCP-triggered syncs must never start an interactive challenge**.

## 2. Protocol, as observed

Sources are marked: **[pytr]**, **[picsou]** for the two clients, **[live]** for
what the probe measured on 2026-12-01.

### 2.1 Login (v2, no WAF token)

- `POST https://api.traderepublic.com/api/v2/auth/web/login` with
  `{"phoneNumber": "...", "pin": "...."}` and four headers. `pin` is the
  4-digit PIN **or** the account password — Trade Republic takes both in the same
  field [picsou]; a password is what a security-conscious account uses.
  - `X-TR-Device-Info`: base64 of a JSON device descriptor (`stableDeviceId`,
    `browser`, `browserVersion`, `os`, `osVersion`, `timezone`,
    `timezoneOffset`, `screen`, `preferredLanguages`, `numberOfCores`). Without
    it the endpoint answers `400 MISSING_REQUIRED_HEADER` [pytr];
  - `X-TR-App-Version`: the frontend build string [pytr, picsou] — pytr ships
    `2.2631.13` with platform `web-pro`, picsou ships `13.40.5` with platform
    `web`; **[live]** accepted `2.2631.13` + `web-pro`;
  - `X-Tr-Platform`;
  - `Accept-Language`.
- The answer carries a `processId` and, usually, `countdownInSeconds`; a refusal
  carries `errors: [{errorCode}]` instead [pytr].
- The **older** v1 flow (`/api/v1/auth/web/login`, then `/{processId}/{code}`,
  plus `/resend`) needs an `aws-waf-token` cookie obtained through a real
  browser [pytr, picsou]. The v2 flow does not, and **[live]** the login
  answered without any WAF token and without a browser.

That is the whole "no captcha needing an anti-bot bypass" criterion: the path
Solde would implement sends no WAF token.

### 2.2 Second factor

The second factor lives on the login *process*, not in the login response
[pytr, picsou]:

1. `GET /api/v2/auth/web/login/processes/{processId}` returns
   `{status, requiredAction, expiresAt}`; `status` stays `PENDING` until the
   user acts.
2. If `requiredAction == "AUTHENTICATOR_VERIFICATION"`, the account uses an
   authenticator app: `POST .../processes/{processId}/authenticator-verification`
   with `{"code": "..."}`.
3. Otherwise the user confirms in the Trade Republic mobile app and the client
   polls until `CONFIRMED` or `COMPLETED`.

Refusals come back as `errorCode`s: `PROCESS_GONE` (expired), `ALREADY_PROCESSED`,
`NOT_FOUND`, `TOO_MANY_REQUESTS`, `VALIDATION_CODE_INVALID`,
`VALIDATION_CODE_ALREADY_USED` [pytr].

**[live]** this account uses case 3. The probe shows the challenge, waits for
the user to press Enter, then polls the process to completion — the app
confirmation is not something the client can observe, so a connector needs a
`Challenge::AppValidation` and a poll loop, not a code.

### 2.3 Session

- The session is a **cookie bundle**, and it is the only credential afterwards:
  `tr_refresh` (refresh token), `tr_device`, `tr_claims` (JWT with `sub`),
  `tr_subject`, `tr_session`, plus load-balancer cookies. Trade Republic sets
  them with `Path=/api` [picsou].
- `POST /api/v2/auth/web/session` with `{"subjectId": <sub>}` refreshes the
  session and issues `tr_session` [picsou]. `GET /api/v1/auth/web/session` is
  the older refresh [pytr] and still answers.
- **[live]** after login the jar holds seven cookies (`JSESSIONID`, `tr_claims`,
  `tr_device`, `tr_external_id`, `tr_refresh`, `tr_session`, `tr_subject`) and
  both refresh calls answer `200`. The cookie names are stable; the values are
  credentials.

Consequences for the plan: `SessionBlob` is the cookie bundle plus the locale,
and the connector has to replay it on every call — the SDK's `HttpClient` has no
cookie jar on purpose, so the connector keeps the jar itself (the probe does
exactly that).

### 2.4 WebSocket

- `wss://api.traderepublic.com`, authenticated by the `Cookie` header; a browser
  also sends `Origin: https://app.traderepublic.com` [picsou].
- Handshake: a text frame
  `connect 31 {"locale":"fr","platformId":"webtrading","platformVersion":"chrome - 94.0.4606","clientId":"app.traderepublic.com","clientVersion":"5582"}`,
  answered by the literal text frame `connected` [pytr]. The `31` is the
  protocol version and appears in error messages as a suffix (`portfolio.31`).
- Subscriptions are text frames `sub <id> <json>` and `unsub <id>`.
- Frames come back as `<id> <code> <payload>` with `A` (full answer), `D`
  (delta), `C` (complete) and `E` (error).
- A `D` payload is a tab-separated delta against the previous answer of the same
  subscription: `+<percent-encoded text>` appends, `-<n>` skips `n` characters,
  `=<n>` copies `n` of them [pytr]. Quotes use it.
- **[live]** the handshake answers `connected` before any topic is validated: a
  rejected subscription surfaces as an `E` frame naming the topic and the
  protocol version, and a `C` frame of one subscription can arrive between two
  frames of another, so a client must match on the subscription id before
  treating `C`/`E` as its own.
- Sending `Origin` and refreshing through `POST /api/v2/auth/web/session` were
  both added while chasing the topic failure; the failure turned out to be the
  topic itself, so neither is proven necessary **[live]**. They cost nothing and
  match what a browser sends.

### 2.5 Topics

| Topic | Status | Notes |
|---|---|---|
| `compactPortfolioByType` | **[live]** works | needs `secAccNo` from `GET /api/v2/auth/account`; answer `{"categories":[{"categoryType":…,"positions":[…]}]}` |
| `portfolio` | **[live]** refused | `BAD_SUBSCRIPTION_TYPE`, "Unknown topic type: portfolio.31" |
| `timelineTransactions` | **[live]** works | `{"items":[…],"cursors":…}`, paginated by `after` |
| `ticker` | **[live]** works | `{"type":"ticker","id":"<ISIN>.LSX"}`; Lang & Schwarz is pytr's default exchange |
| `cash` | **[live]** answers | returns no object fields (a scalar or a list) |
| `timeline`, `timelineDetail`, `instrument`, `orders`, `savingsPlans`, … | [pytr] | **out of scope**: Solde is read-only and never places an order |

Pagination: the timeline is a **cursor-based infinite scroll**, not numbered pages
— the web app loads a batch, then another when the list reaches its end. Each
batch is 30 items; the answer carries `cursors.after`, and the last item's `id`
also worked as a cursor on a later batch **[live]**. How deep it goes is
unmeasured (§ 7.5).

## 3. Mapping to the connector SDK

What the measurements settle:

- **`LoginContext` fits unchanged.** The login POST is the SCA trigger
  (`triggers_sca()` + `LoginContext::send`), the second factor is
  `Challenge::AppValidation` on this account and `Challenge::Otp` on an
  authenticator account, and both are refused in `Unattended` mode before
  anything leaves the machine. No new SDK type is needed.
- **`SessionBlob` is the cookie bundle** (§ 2.3) plus the locale; the connector
  replays it on every HTTP call and on the WebSocket handshake. The jar matters:
  the probe's first run absorbed cookies without replaying them, and the session
  endpoint answered `401` after a successful login.
- **`WsClient` has no live backend yet.** `crates/connectors/connector-sdk/src/ws.rs`
  ships the contract and the scripted fake; the tokio-tungstenite backend is
  still a separate change. The spike carries one (`spikes/trade-republic/src/ws_live.rs`)
  and it is a prerequisite for M5, not an optional extra. The probe also had to
  turn TLS on explicitly: a `wss://` connection needs the `rustls-tls-*`
  feature, which `tokio-tungstenite` does not enable by default.
- **`positions()` is the reason for the whole spike, and it maps.** A
  `compactPortfolioByType` position carries `isin`, `netSize` (quantity),
  `averageBuyIn` (cost), `instrumentType`, `status`, `virtualSize`, plus
  `bondInfo`/`derivativeInfo` for those instruments. `RemotePosition` gets the
  instrument id from `isin`, the quantity from `netSize` and the cost from
  `averageBuyIn`.
- **The current price is a second call.** The position has no market value: it
  comes from `ticker` (§ 4.4), whose `last`/`bid`/`ask` are **objects**, not
  numbers. The price is nested, and Trade Republic sends decimal **strings**
  elsewhere, so the connector parses exactly and never through `f64`
  (the `Money` rule).
- **`transactions()` needs an event filter.** `timelineTransactions` is an event
  log, not a bank statement: the measured account mixes card payments, incoming
  transfers, savings-plan pay-ins and savings-plan executions, and the item
  carries `eventType`, `amount`, `subAmount`, `title`, `subtitle`, `status`,
  `timestamp`, `id`. A connector has to decide which `eventType`s are money
  movements (all four measured ones are) and build `RemoteTransaction::label`
  from `title`/`subtitle`.
- **`accounts()` is still a design question.** Trade Republic has a cash account,
  a securities account and this event log, not a list of bank accounts. One
  `RemoteAccount` of `AccountKind::Checking` plus positions, or two accounts, is
  a decision for M5; the probe gives the inputs.
- **`Unattended`** answers `ScaRequired` when there is no session and
  `SessionExpired` when the refresh is refused — no network call is needed to
  decide, the stored expiry is enough (same rule as
  [enable-banking.md § 7.3](enable-banking.md)).

## 4. Measurements

`cargo run -- probe` on 2026-12-01, one account. Counts and field names only.

### 4.1 Login and 2FA

| Question | Answer |
|---|---|
| Secret sent as `pin` | the account **password**, not a 4-digit PIN (same field) |
| Second factor | in-app confirmation (`Challenge::AppValidation`); no authenticator |
| Login POST without a WAF token, without a browser | `200` |
| Cookies after login | 7 (`JSESSIONID`, `tr_claims`, `tr_device`, `tr_external_id`, `tr_refresh`, `tr_session`, `tr_subject`) |
| Session refresh | `POST /api/v2/auth/web/session` → `200` |
| Captcha or anti-bot challenge | none |

### 4.2 Portfolio

- `portfolio` → `BAD_SUBSCRIPTION_TYPE`, "Unknown topic type: portfolio.31".
- `compactPortfolioByType` → `{"categories":[…]}` with one category and **1
  position**.
- Fields per position: `averageBuyIn`, `bondInfo`, `derivativeInfo`, `imageId`,
  `instrumentType`, `isin`, `name`, `netSize`, `status`, `virtualSize`.
- No market value in the position: it needs `ticker` (§ 4.4).

### 4.3 Timeline

- **30 items per batch**, and the interface is an infinite scroll rather than
  numbered pages: the cursor is the only pagination mechanism. One run reached a
  second batch (41 items in total) using the last item's `id`; another stopped
  after the first because the 90-day goal was already met.
- The **206 days** therefore measure this account's activity, not the API's
  depth: a sparse account covers a long period in one batch. The depth is
  **[to measure]** — `probe --deep` pages until the cursor runs out, and its
  `stopped because:` line says whether the limit is rows (`cursor exhausted`) or
  something the server enforces (a failed batch). Not run yet: the account's
  volume is too low to tell anything, so this waits until it has more history.
- Fields per item: `action`, `actor`, `amount`, `avatar`, `badge`,
  `cashAccountNumber`, `deleted`, `eventType`, `hidden`, `icon`, `id`,
  `presentation`, `status`, `subAmount`, `subtitle`, `timestamp`, `title`.
- Event types on the first page: `BANK_TRANSACTION_INCOMING` (11),
  `CARD_TRANSACTION` (10), `PEA_SAVINGS_PLAN_PAY_IN` (4),
  `TRADING_SAVINGSPLAN_EXECUTED` (4), `SAVEBACK_AGGREGATE` (1).
- `timestamp` is an ISO-8601 **variant** (offset without a colon, or no offset),
  not RFC 3339: the probe's parser had to accept more than
  `DateTime::parse_from_rfc3339`.
- Pagination: `cursors.after` on the first page; the last item's `id` worked as
  a cursor on a later page.

### 4.4 Quotes

- `ticker` on `<ISIN>.LSX`: **2 frames in 10 s**, push-based and quiet between
  trades.
- Fields: `ask`, `bid`, `delta`, `last`, `leverage`, `open`, `pre`, `qualityId`.
- `last`, `bid`, `ask`, `open`, `pre` are **objects** (the price is nested, and
  numeric); `delta` and `leverage` were `null`; `qualityId` is a string.

### 4.5 Unattended reuse

| Check | Result |
|---|---|
| Age of the session when `reuse` ran | 0 h (same hour as the login) |
| `POST /api/v2/auth/web/session` | `200` |
| WebSocket + a topic | `compactPortfolioByType` answered (1 position) |
| Reusable without an OTP | **yes, within the hour** |
| Reusable the next day | **no** — a new login was required |

That proves the saved cookie jar is enough on its own: no phone number, no PIN,
no OTP. The **lifetime** was measured through another client
(picsou-finance) on the same account: a sync from the previous day required a
fresh login the next day, so the session lasts **about 24 hours**, not more.
The expiry is imposed by Trade Republic for the account, not by the client, so
it applies to this connector too.

Product consequence, which is the real answer to the issue's seventh criterion:
the connector is **automatic within a day**. A scheduled sync every few hours
runs unattended inside the window; the first sync after it ends answers
`SessionExpired` and needs the connection owner to redo the 2FA. That is a
"needs user action" state to design, not a silent failure.

## 5. Risks

- **Unofficial API.** No contract, no notice: endpoints, headers, the app
  version string and even topics change. `portfolio` disappeared between pytr's
  documentation and this run — that is the normal rate of change here. Every new
  direct connector starts at `Stability::Experimental`.
- **Account risk.** Trade Republic may throttle or block a client it reads as
  abusive. The spike is one manual run per session, not a scheduled job.
- **Bot detection.** The v2 flow needs no WAF token *today*. If Trade Republic
  starts requiring one, the answer is **not** an anti-bot bypass: the direct
  connector stops being viable and the plan falls back to M5b, which is the
  issue's own no-go.
- **Device descriptor.** The probe derives `stableDeviceId` from the machine
  name. It is invented, not the browser's fingerprint; a server deployment needs
  a per-installation value stored next to the connection.
- **Read-only by construction.** Nothing in the connector may call an order,
  payout or savings-plan endpoint. The probe subscribes to read topics only.

## 6. What it changes in the plan

1. **M5 is viable.** Positions, history and quotes all come from the direct
   connector; Enable Banking still cannot replace it for positions.
2. **The SDK needs the live `WsBackend`** before M5 can be written, with TLS on
   (`tokio-tungstenite`'s default features do not enable it). The spike's
   `src/ws_live.rs` is the reference implementation to move into
   `connector-sdk`.
3. **`accounts()` and `transactions()` need a mapping decision** (§ 3): the
   timeline is an event log with an `eventType` filter, not a bank statement.
4. **`positions()` needs a second call per instrument** (`ticker`) to value what
   the portfolio lists; that is one more rate-limit unit per sync.
5. **The `Unattended` answer is "a day"** (§ 4.5): scheduled syncs run inside a
   ~24 h window and need a re-authentication after it. M6 must plan a
   "needs user action" state and a notification, not a silent `SessionExpired`.

## 7. Still to confirm

1. **The exact boundary of the 24 h** — is it 24 h after the login, or 24 h
   after the last refresh? The window itself is established (§ 4.5); this only
   tunes the scheduler, and `tr-spike reuse` at 12 h, 24 h and 36 h answers it.
2. Which `eventType`s are money movements and which are not? — the measured five
   are, but the enum is longer; decide in M5 against real data.
3. What are the amounts' units — integer cents, or a decimal string? — read a
   real payload during M5; the rule is integer minor units either way.
4. Does `compactPortfolioByType` list every instrument type (derivatives, bonds,
   cash) in `categories[]`? — one position was measured, not the whole enum.
5. **How deep does the history really go, and is it bounded by rows or by time?**
   — the timeline is a cursor-based infinite scroll, 30 items per batch, and one
   run did reach a second batch, so pagination works. Its **ceiling** is
   unmeasured: this account's volume is too low for a batch to say anything.
   Revisit with `tr-spike probe --deep --pages 200` once the account has more
   history: `cursor exhausted` means the limit is rows, a failed batch means the
   server enforces something else.
6. Is the CSV export (`/api/v1/portfolio-analytics/transactions/export`, used by
   picsou) a better history source than `timelineTransactions`? — untested; it
   returns real transaction rows and would be the fallback if the timeline
   changes.

## 8. Sources

Read on 2026-12-01:

- Issue #34, *S1 – Trade Republic spike (login, 2FA, portfolio, quotes)* —
  <https://github.com/Jivadio/solde/issues/34>
- PR #27, *feat(connector-sdk): add WsClient* — the contract the spike
  implements a live backend for.
- pytr (MIT) — <https://github.com/pytr-org/pytr>, `pytr/api.py`: login v1/v2,
  device header, process polling, session refresh, WebSocket framing, delta
  encoding, topics. No code copied.
- Cloeille/picsou-finance, `services/tr-auth` — no recognised licence
  (`NOASSERTION`), so **facts only**: the `tr_refresh`/`tr_device`/`tr_claims`
  cookie model, the `POST /api/v2/auth/web/session` refresh, the `tr_session`
  requirement, the CSV export endpoint. No code copied.
- pytr issue #410 — the `BAD_SUBSCRIPTION_TYPE` …`.31` error shape, and the
  confirmation that `.31` is the connection's protocol version.
- [enable-banking.md § 5.1](enable-banking.md) — why the PSD2 channel cannot
  replace this connector for positions.
- [ADR-0001](../adr/0001-architecture-v1.md) — the `Unattended` rule and the
  secrets boundary.
