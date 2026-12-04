# Enable Banking — aggregator protocol

*Status: implemented. Validated offline against Mock-ASPSP-shaped fixtures,
against the live sandbox API with Mock ASPSP, and against restricted-production
Trade Republic and La Banque Postale accounts (2026-12-03; Trade Republic
provides no labels, as that bank documents; no joint account was available).
See "Acceptance". Nothing here is a secret: application ids, keys and session
ids are placeholders.*

Enable Banking (Espoo, Finland) is a licensed AISP: Solde borrows its
regulatory standing instead of holding its own. One REST API fronts many
banks (ASPSPs); the application authenticates with an RS256 JWT, the owner with
one consent on the bank's page.

Related documents: `docs/spikes/enable-banking.md` (feasibility, vendor quotes,
open points), `crates/connectors/enable-banking/` (the connector and its
fixtures).

## 0. Environments and registration

- **Base URL:** `https://api.enablebanking.com/`. Sandbox is a separate
  environment with its own application id, key and redirect URLs; applications
  cannot be moved between them.
- **Redirect URL:** `{SOLDE_PUBLIC_URL}/api/v1/connectors/enable-banking/callback`,
  registered exactly as written. Production requires HTTPS.
- **Private key:** a PKCS#8 PEM generated when the application is created. It
  is a `SigningKey` credential field: the vault seals it, the engine opens it
  for every sync, and the connector only sees a `RequestSigner`.

## 1. Application JWT

Every request carries `Authorization: Bearer <JWT>`, RS256, one hour:

```json
{ "iss": "enablebanking.com", "aud": "api.enablebanking.com",
  "iat": 1762900000, "exp": 1762903600 }
```

`kid` is the application id. The maximum lifetime is 24 hours. The token
identifies the application, never the end user, and is minted per request
(`env.signer()` + `rs256_jwt`).

## 2. Consent

1. `POST /auth` with:

   ```json
   { "access": { "valid_until": "2026-05-31T10:00:00Z" },
     "aspsp": { "name": "Mock ASPSP", "country": "FR" },
     "state": "<single-use>",
     "redirect_url": "https://solde.example/api/v1/connectors/enable-banking/callback",
     "psu_type": "personal" }
   ```

   The response carries `url` (the bank's consent page) and
   `authorization_id`. The request is the consent's SCA trigger: it is marked
   `triggers_sca()` and sent through `ctx.send`, so an unattended sync can
   never start one. The session exchange below is marked too, as a guard
   against a future refactor.

2. The connector asks for `Challenge::Redirect { url }`. The owner opens it,
   passes Enable Banking's and the bank's own authentication, and comes back to
   the registered redirect URL with `?code=...&state=...`, or
   `?error=access_denied...` when they refuse.

3. `POST /sessions` with `{ "code": "..." }` returns `session_id`, the shared
   `accounts`, and `access.valid_until`. That instant is what
   `LoginOutcome::valid_until` reports and what the engine stores for the
   renewal notices.

**Consent lifetime.** The connector reads the bank's
`maximum_consent_validity` from `GET /aspsps` (country and `psu_type` filters)
and asks for that value, capped at 180 days and with a minute of clock-skew
margin. The bank refuses a longer `valid_until` (`422
WRONG_REQUEST_PARAMETERS`) instead of shortening it; the `/sessions` response
remains authoritative for what was granted. Trade Republic caps it at 90 days.

**ASPSP choice.** The bank is identified by its exact `GET /aspsps` name and
country. Regional brands (`Banque Populaire Rives de Paris`, …) are distinct
ASPSPs. The connector lists the ASPSPs an application can use
(`BankConnector::aspsps`): the API exposes that as
`POST /api/v1/connectors/{connector_id}/aspsps`, and the "add a bank" form
offers the countries and banks from it, with manual entry as a fallback. There
is still no embedded list: it changes too often, and the application's key is
needed to sign the lookup. A wrong name is answered `400` by `/auth` and
surfaces as `AuthFailed`.

## 3. Session

The `SessionBlob` holds no secret:

```json
{ "session_id": "...", "valid_until": "2026-05-31T10:00:00Z",
  "application_id": "..." }
```

- **Unattended:** an existing session is reused while `valid_until` is in the
  future; no request is sent. No session means `ScaRequired`; a past
  `valid_until` means `SessionExpired`, both without network. A `valid_until`
  that is a whole day (some banks announce one) is read as the end of that
  day.
- **`EXPIRED_SESSION` despite a future date:** a `401` on any data call is
  `SessionExpired`; the stored date is only an optimisation.
- **Renewal:** a new consent is a new interactive login, and the engine turns
  the failure into `needs_user_action`.

## 4. Data

All calls are signed GETs; `uid` is session-scoped and **never** used as an
identifier.

### 4.1 Accounts and balances

- `GET /sessions/{session_id}`: the session state. `accounts_data` carries each
  account's session-scoped `uid` and stable `identification_hash`;
  `accounts` is only the list of uids. The session carries no name, currency or
  IBAN.
- `GET /accounts/{uid}/details`: one call per account for its metadata
  (`name`, `product`, `currency`, `cash_account_type`, `account_id.iban`). The
  stable key is `identification_hash`; `account_id.iban` may be absent.
- `GET /accounts/{uid}/balances`: one call per account, because the session
  does not inline balances. The connector picks `EXPECTED` first, then `CLBD`,
  then `ITBD`, then the first entry; no balance means `balance_minor: None`,
  and so does a balance in another currency than the account (the SDK's field
  is in the account's currency, so it is never relabelled).
  The account keeps `cash_account_type`: `CACC` → checking, `SVGS` → savings,
  `LOAN` → loan, `CARD` → card, everything else → checking with the product in
  the name.

### 4.2 Transactions

- `GET /accounts/{uid}/transactions?date_from=YYYY-MM-DD&transaction_status=BOOK`
  for booked rows, then the same with `transaction_status=PDNG` for pending
  ones. `date_from` is the SDK's `since` (start of a complete booking day).
- Pagination: while `continuation_key` is present and moves forward, repeat the
  request with it, keeping every other parameter identical. An empty key ends
  the loop; a repeated key, or more than 50 pages, is `Broken`.
- Mapping: `entry_reference` → `remote_id`, `booking_date`, else `value_date`,
  else `transaction_date` → the booking date (no date at all: the row is
  dropped, never invented), `transaction_amount.amount` parsed as a decimal
  string of the currency's minor units, sign from `credit_debit_indicator`
  (`CRDT` positive, `DBIT` negative), `status` `BOOK` → booked and `PDNG` →
  pending (other statuses are dropped), label = `remittance_information` lines
  then the creditor or debtor name, joined by `" / "`. A date that does not
  parse, an amount that does not fit the currency or an unknown
  credit/debit indicator fails the whole sync: that is a bank change to look
  at, not a row to lose quietly.
- Two rows of the same status that repeat one `entry_reference` (the vendor's
  own FAQ says some banks do) have their ids cleared before
  `ids::synthesize_remote_ids`, so the twins survive under synthetic ids and
  occurrence indexes. A pending row and its booked version may legitimately
  share the id — the engine pairs them on it — so duplicates are counted per
  status.

## 5. Errors

| Response | Connector |
|---|---|
| `401` on any data call (`EXPIRED_SESSION` or a bad JWT) | `SessionExpired` |
| `404` on a session-scoped call | `SessionExpired` |
| `429` (any) | `RateLimited` with the SDK's `Retry-After`, or none |
| `5xx` on a data call, or on `POST /auth` / `POST /sessions` | `Network` (retried by the engine) |
| `400`/`401`/`403` on `POST /auth` or `POST /sessions` | `AuthFailed` |
| anything else | `Broken` |

`ASPSP_RATE_LIMIT_EXCEEDED` arrives as a `429`; the SDK turns it into
`RateLimited` before the body is readable, so the connector does not force the
vendor's six-hour delay. The engine's retry budget and `Retry-After` apply.

## 6. Limits and out of scope

- **Rate limits:** many ASPSPs allow four background fetches a day. One sync
  costs one session read, one details and one balance call per account, and one
  or more transaction pages per account.
- **No PSU headers:** sending them marks a fetch as user-present and lifts the
  background cap; they are per ASPSP and must be all-or-none, so this waits for
  a follow-up.
- **No positions:** Enable Banking exposes no securities positions;
  `positions()` stays `Unsupported`. Trade Republic returns only amount,
  currency and booking date, so its labels are empty.
- **One application per adult:** the vendor's terms cover the accounts of the
  person who linked them. A household needs one connection per adult.
- **Sandbox:** Mock ASPSP covers the logic; real banks are only reachable in
  restricted production.

## 7. Fixtures and tests

`crates/connectors/enable-banking/fixtures/`: `day1/` (consent, session, two
accounts with balances, two transaction pages and one pending row),
`cancelled/` (refused consent), `expired/` (a `401` with a future expiry),
`duplicates/` (a repeated `entry_reference`), `no-date/` (a row that must be
dropped), `server-error/` (a `500` on the consent), `no-expiry/` (a session
without `valid_until`), and `pending/` + `booked/` (a transaction that becomes
booked). All values are synthetic; the scrub check runs on them.

Tests (`tests/connector.rs`) cover the full replay, the unattended paths
without a request, an unreadable session, the consent refusal, the error
mapping (including a transient `500` as `Network`), duplicate ids, undated
rows, pending becoming booked, id stability, the session canary (with canary
credentials) and the logs canary.

## 8. Acceptance

**Sandbox (done, 2026-12-03):** the application JWT, consent page and callback,
session exchange, session read (`accounts_data`), per-account details and
balances, and transactions ran against the live sandbox API with Mock ASPSP.
The announced consent expiry was stored, so the renewal notices derive from a
real value. No response data was recorded.

**Restricted production (done, 2026-12-03, Trade Republic):** one real account
linked through the vendor, consent granted for the bank's 90-day maximum and
stored, accounts and transactions imported. Labels are empty, as the vendor
documents for Trade Republic (amount, currency and booking date only). No
response data was recorded.

**Restricted production (done, 2026-12-03, La Banque Postale):** consent
granted for the bank's 180-day maximum and stored, one account and its
transactions imported, no account quarantined. No response data was recorded.

**Not tested:** a joint account. The maintainer has no access to one, so the
household question in `docs/spikes/enable-banking.md` stays open; do not
describe joint accounts as supported.

Still to do, on the maintainer's own accounts:

1. Confirm the `identification_hash` survives a re-consent.
2. Confirm which balance type each bank marks as its booked balance.
3. Confirm two identical same-day transactions carry distinct
   `entry_reference` values, or fall back to synthetic ids.
