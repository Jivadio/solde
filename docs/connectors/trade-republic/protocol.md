# Trade Republic connector: protocol notes

Trade Republic publishes no API. This connector speaks the protocol of its web
app, as measured by the S1 spike
([`docs/spikes/S1-trade-republic.md`](../../spikes/S1-trade-republic.md)) and
pytr (MIT). Nothing here is a promise: the bank may change any of it at any
time, which is why the connector is `Experimental`.

Every example below is invented.

## Connection model

One Solde connection is one Trade Republic login. The connector asks the
`accountPairs` topic for its (securities account, cash account) pairs, each
with a `productType` (`DEFAULT`, `TAX_WRAPPER`, `CRYPTO`, `PRIVATE_EQUITY`, …),
and opens:

- one **cash account** (`cash:<cashAccountNumber>`, kind `Checking`, named
  "TR Cash"): the balance the `cash` topic reports, and the transaction
  timeline;
- one **securities account per pair** (its `securitiesAccountNumber`, kind
  `Investment`): its holdings and their quotes. `TAX_WRAPPER` is the French
  PEA, `DEFAULT` the ordinary securities account; the connector names them
  "TR PEA", "TR Titres", "TR Crypto"…

The remote ids are the bank's own, so two logins never share an account. When
the bank lists no pair, or no `cashAccountNumber`, the sync fails rather than
inventing an id that another login could adopt.

Trade Republic gives no IBAN for these accounts. The event log mixes cash and
securities movements, so it belongs to the cash account; a securities account
has no transactions of its own.

The cash balance comes from the `cash` topic, a list of
`{currencyId, amount, …}` objects: the connector takes the EUR entry. An
unrecognised shape leaves the balance unknown rather than wrong.

A portfolio answer with no array at all is a protocol change: the sync fails
rather than storing an empty snapshot. A timeline row whose status is
cancelled, failed or unrecognised is skipped; see the status rule below.

## HTTP

| Request | Purpose |
|---|---|
| `POST /api/v2/auth/web/login` | phone number + PIN; starts the login process (SCA trigger) |
| `GET /api/v2/auth/web/login/processes/{id}` | what the process needs next (`requiredAction`) |
| `POST /api/v2/auth/web/login/processes/{id}/authenticator-verification` | the authenticator code (SCA trigger) |
| `POST /api/v2/auth/web/session` | refresh with `{ "subjectId": … }` |
| `GET /api/v1/auth/web/session` | older refresh, the fallback |

Every login call carries `accept-language`, `x-tr-device-info` (base64 JSON),
`x-tr-app-version`, `x-tr-platform` and a browser `user-agent`. The device
descriptor's `stableDeviceId` is random, generated once per connection and kept
in its session so every refresh and re-login sends the same one: the web
frontend derives it from a canvas fingerprint, which a connector must not read.
`timezone` and `timezoneOffset` come from the SDK `Clock`, never the host's
environment.

`x-tr-app-version` moves with Trade Republic's deployments; a connector release
must update it when the bank starts refusing the old one.

### Session

The session is a bundle of cookies (`tr_refresh`, `tr_device`, `tr_claims`,
`tr_session`, `tr_subject`) and the random device id it announced. The SDK's
`HttpClient` has no cookie jar on purpose: the connector keeps one in its
`SessionBlob`, sends it as the `cookie` header, and absorbs every `set-cookie`
(a cookie emptied by `Max-Age=0` is forgotten). The sync engine seals the blob;
the connector never writes it to disk.

The refresh call cannot trigger a 2FA: it is safe in Unattended mode. Trade
Republic announces no lifetime, but the spike measured a session that stops
working after about a day.

The `subjectId` the refresh needs comes from the `tr_subject` cookie, else from
the `sub` claim of the `tr_claims` JWT (base64url payload, no signature
verification: it is only echoed back).

### Login

Interactive only, in this order:

1. `POST /api/v2/auth/web/login` with `{ "phoneNumber", "pin" }`, marked
   `triggers_sca()` and sent through `LoginContext::send`.
2. One read of the process, to learn whether the account uses an authenticator
   app (`requiredAction == "AUTHENTICATOR_VERIFICATION"`).
3. Either the authenticator code (`Challenge::Otp`, then
   `POST …/authenticator-verification`), or the in-app confirmation
   (`Challenge::AppValidation`): the connector watches the login process while
   the challenge waits, so the dialog closes by itself once the bank reports the
   confirmation; the user's "I approved" button still wins when they press it.
4. A refresh proves the session authenticates before it is saved.

The connector polls the process while the challenge waits (every two seconds,
bounded by the challenge's timeout), and again after the user answers, until the
bank reports the confirmation. The user's answer is not required: the dialog
closes by itself once the bank confirms.

In Unattended mode a fresh login never starts: without a saved session, or when
the refresh is refused, `login` returns `ConnectorError::ScaRequired` before
sending anything that could ask for a code.

## WebSocket

`wss://api.traderepublic.com`, cookie-authenticated, `Origin:
https://app.traderepublic.com`.

- Handshake: `connect 31 {"locale":…,"platformId":"webtrading",…}`, answered
  with the text frame `connected`.
- Subscribe: `sub <id> <topic>`, unsubscribe: `unsub <id>`.
- Frames: `<subscription> <code> <payload>`, where `A` is a full answer, `D` a
  delta on the previous answer of that subscription, `C` the end of the
  subscription and `E` a refusal.
- A delta is tab-separated segments: `+<percent-encoded text>` appends,
  `-<n>` skips `n` characters of the previous payload, `=<n>` copies them.

### Topics

| Topic | Used for |
|---|---|
| `{"type":"accountPairs"}` | the (securities, cash) pairs and their `productType` |
| `{"type":"cash"}` | the cash balance, per currency |
| `{"type":"compactPortfolioByType","secAccNo":…}` | holdings of one securities account |
| `{"type":"timelineTransactions","after":…}` | transactions, newest first, cursor-paginated |
| `{"type":"instrument","id":"<ISIN>"}` | the venues (`exchangeIds`) of an instrument |
| `{"type":"ticker","id":"<ISIN>.<venue>"}` | quote: the last trade on that venue |

## Mapping

### Transactions

`timelineTransactions` items are events, not bank statements. Only the event
types in `CASH_EVENT_TYPES` (`src/data.rs`) are ingested: cash transfers
(`BANK_TRANSACTION_INCOMING`, `BANK_TRANSACTION_OUTGOING`), card payments
(`CARD_TRANSACTION`), savings-plan executions (`TRADING_SAVINGSPLAN_EXECUTED`,
`PEA_SAVINGS_PLAN_PAY_IN`, `SAVEBACK_AGGREGATE`), dividends
(`DIVIDEND`), interest (`INTEREST_PAYMENT`), taxes (`TAX`, `TAX_REFUND`) and
fees (`FEE`). An ordinary buy or sell order is not ingested yet: confirm its
event type in AC2 before adding it. A position change such as a split is
skipped. **The list is an observation to confirm on a real account**, as is
the exact set of fields per event type.

- Amount: an exact decimal string, or a JSON number (already an `f64` in
  `serde_json`), read as text and converted to integer minor units
  (`Currency::parse_minor`). Decimal strings never go through a float; JSON
  numbers are exact enough for the amounts seen so far. It may sit at the root
  or under `amount.value`.
- Date: `timestamp` (`date`, `createdAt` fallbacks): epoch seconds or
  milliseconds, RFC 3339, or the ISO-8601 variants the frontend emits,
  including an offset without a colon (`+0100`). Text without an offset is
  read as UTC. The booking date is the date in the bank's time zone
  (`clock.date_of`), not the UTC date.
- Id: `id` (string or number); an item without one gets a stable synthetic id
  from `synthesize_remote_ids` (`Clock::last_complete_day`).
- Status: `status: "pending"` or a missing status with `pending: true` gives a
  pending row; a recognised settled status (`executed`, `settled`, `booked`,
  `completed`, `confirmed`) or a missing status is booked; a cancelled, failed
  or unrecognised status is skipped.
- Label: `title` then `subtitle`, untrusted text, untouched.

Pagination follows `cursors.after`; an explicit `null` means the last page.
Without a `cursors` object the last item's id stands in. The walk stops after
`MAX_PAGES`, on a repeated cursor, or on a page that reaches before `since`.

### Positions

Holdings are found recursively in the portfolio answer (the measured shape is
`categories[].positions[]`): an object with an instrument and a size
(`quantity`, `netSize` or `shares`) is a holding; its `price`/`lastPrice`/
`unitPrice`, `averageBuyIn` and `value`/`marketValue` become the unit price,
the average cost and the market value. Unit prices and costs are kept as exact
decimals (they often have more than two), and rounding waits until the amount
is multiplied. Currencies default to EUR when the payload names none. The
instrument's ISIN is the `isin` field, or `instrumentId` when it is shaped like
one.

### Quotes

For each held ISIN, the connector first reads the `instrument` topic: its
`exchangeIds` name the venues, and the ticker is subscribed on LSX when listed,
else on the first venue (LSX when the answer names none). One ticker
subscription per instrument, at most `MAX_QUOTES`. A ticker stays silent
between two trades: the SDK's read timeout ends collection with whatever
arrived. The price is `last.price` (string or number, exact) or `price`; the
quote keeps the payload's currency (EUR when it names none); `last.timestamp`
gives the instant, when present.

## Known limits

- No official API: any release may break it. Failure is explicit (`Broken`),
  never a silent empty sync.
- The event-type list and the transaction field set are unconfirmed on a real
  account.
- The session lasts about a day: unattended syncs stop with `ScaRequired` once
  the refresh is refused, and the owner starts a sync and answers the 2FA,
  reusing the stored phone number and PIN.
- The phone number and PIN are the connection's sealed credentials
  (AES-256-GCM under the master key, `credentials` AAD domain): they are opened
  only for an interactive login the owner starts, and never enter the session
  blob, the logs or the fixtures. The session blob holds cookies and the device
  id only.
- `cargo xtask connector-smoke tr` cannot run unattended: every login needs a
  2FA, so the weekly check stays a manual run until a non-interactive probe
  exists (see `acceptance.md`).
