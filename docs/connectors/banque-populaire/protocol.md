# Banque Populaire — direct connector protocol

*Status: implemented (`crates/connectors/banque-populaire/`, registered,
`Experimental`). Tested offline only, against fictional fixtures shaped after
the S2 study's measurements; **no run against the bank yet**. Two things keep
it from working on a real account today: the keypad table is empty until S2
§ 7 fact 2 is measured (§ 3), and the field names of the synthesis and PFM
answers are modelled on the study's field lists, to be confirmed by a first
recorded run (§ 9). The unattended re-login of ADR-0005 is implemented and
switched off (§ 6). Nothing here is a secret: every value is a placeholder.*

Banque Populaire (BPCE group) has no public API for customers. This connector
speaks the private API of the bank's web app, as measured by the S2 study:
[`docs/spikes/S2-banque-populaire.md`](../../spikes/S2-banque-populaire.md)
(the facts and their provenance) and its probe in
[`spikes/banque-populaire/`](../../../spikes/banque-populaire/README.md). The
code is a clean-room rewrite: nothing is copied from Woob or picsou, which
were read for the protocol only.

## 0. Credentials and hosts

| Field | Kind | Holds |
|---|---|---|
| `identifier` | text | the customer identifier |
| `password` | secret | the 8-digit password, as digits; the connector types it on the virtual keypad |
| `region` | text | the 5-digit public code of the regional bank (`cdetab`), checked before it becomes part of a host name |

Every request goes to `https://*.banquepopulaire.fr`, checked on every
request, every redirect target and every URL the bank's answers name. The
hosts come from the login web app's public configuration
(`https://www.icgauth.banquepopulaire.fr/se-connecter/assets/xld-keys.json`),
read at each login, so the repository holds none of its client ids or keys:

| Host | Role |
|---|---|
| `as-ano` (`ANO_TOKEN_URL`) | anonymous token for the pre-login calls |
| `rs-ano` (`ANO_RS_URL`) | identification routing, IdP check |
| `{cdetab}-auth-iag` (`IAG_BASE_URL`) | the ForgeRock Access Management stack ("IAG") of the regional bank |
| `as-ext` (`AUTH_AS_URL`) | authenticated authorization server: the access token |
| `rs-ext` (`AUTH_RS_URL`) | data: synthesis, PFM transactions, `lastConnect` |

A deployment behind a filtering egress proxy must allow `POST`, `PUT` and
`GET` to `*.banquepopulaire.fr` and URLs longer than 2048 characters (the JWE
`request` parameter is about 3.5k): see
[self-hosting](../../self-hosting.md#egress-to-the-banks).

## 1. Login (interactive)

1. **Anonymous token**: `POST as-ano …/token`, `client_credentials`, the
   public client id of the configuration.
2. **Identification routing**: `POST rs-ano /bapi/user/v1/users/identificationRouting`
   with the identifier and the region; the answer's `userCode` is the login
   the IAG tree expects. `400`/`404`: unknown identifier, `AuthFailed`.
3. **IdP check**: `POST rs-ano /bapi/authenticationSetting/v1/idps/userCheck`;
   anything but `IAG` stops with `Broken` (the previous SAML stack is not
   spoken).
4. **IAG transaction**: `POST {iag}/authorize/generate/{key}` (PKCE S256
   challenge, `typ_act=auth`, `typ_srv=part`, `enseigne=BP`) returns the
   authorize URL with its JWE `request` and the client id;
   `GET {iag}/am/oauth2/authorize?request=…` sets the transaction cookies, its
   redirects followed one by one until the login web app (not loaded).
5. **Authentication tree**: `POST {iag}/am/json/authenticate?authIndexType=service&authIndexValue=authent`
   with `{}`. The answer is a ForgeRock step: an `authId` and its callbacks
   (`PasswordCallback`, `ConfirmationCallback`, `MetadataCallback`). The
   `MetadataCallback` announces the `factors` (`PASSWORD` with its
   `min_size`/`max_size` and the `keyboard`, or `SECURPASS` with
   `asynchronousWaitingTime` ms and `requestTimeToLive` s). **OTP trigger**
   (§ 4).
6. **Password**: the same `POST` with the callbacks as received, the
   `PasswordCallback` holding the key ids (§ 3); the `ConfirmationCallback`
   keeps its default. **OTP trigger** (§ 4). On a trusted device it answers
   `{tokenId, successUrl}`; on a new one, a `SECURPASS` step. The keypad
   coming back means a wrong password: `AuthFailed`, and no second attempt
   (three wrong passwords lock online access).
7. **Sécur'Pass**: `Challenge::AppValidation` (the owner approves in the
   bank's app, then taps "done"), then the confirmation callback alone is
   re-posted at the announced interval (bounded to 1–10 s, within the
   announced time to live, 30–600 s) until the tree answers a session. A `401`
   while polling: refused in the app, `ChallengeCancelled`; past the time to
   live: `ChallengeTimeout`.
8. **Tokens**: `GET successUrl` gives a `form_post` page (or a redirect)
   carrying a `code`; `POST {iag}/am/oauth2/access_token` swaps it (PKCE) for
   the IAG `id_token`; `GET as-ext {AUTHORIZE_AS_PATH}?id_token_hint=…` (a new
   PKCE pair, the customer area as `redirect_uri`, never loaded) answers a
   redirect carrying a code; `POST as-ext /api/oauth/v2/token` gives the
   access token: about **269 s**, **no refresh token**.
9. **Device**: `PUT rs-ext /bapi/user/v1/user/lastConnect` with
   `X-Id-Terminal: {termId}`. `termId` is a random UUID created at the first
   login and kept in the session ever after, so the device the bank trusted
   after the Sécur'Pass is presented again at every login. Best-effort: its
   answer is ignored, so a hiccup there never throws away the session just
   opened.

## 2. Session

- **What is saved** (`SessionBlob`, sealed by the engine): the IAG cookie jar
  (domain, path and expiry matching, only from allow-listed hosts), the
  `termId`, the region, the login and last-activity times, and the current
  access token. Never the identifier, the password, a key id or a keypad
  mapping (`tests/connector.rs` checks it with canary credentials).
- **Lifetime**: the bank ends its session 10 minutes after the last request
  and 4 hours after the login (S2 § 2.3). The connector decides from the
  stored times alone (with a one-minute margin) whether it may still live.
  `LoginOutcome::valid_until` is not set: the engine reads that date as a
  consent the owner renews, and this one lasts minutes.
- **Silent token** (`sso` tree): while the session lives, the same transaction
  with `typ_act=sso` and **no login hint**, then `authenticate?…=sso` with an
  empty body, answers `{tokenId, successUrl}` from the cookie alone, and § 1
  step 8 gives a new access token. No credential, no interaction, nothing
  marked. If the tree asks for anything instead, nothing is answered and the
  session counts as expired.
- **Unattended sync** (no re-login): a living session gets a silent token; a
  dead one (by the stored times) answers `SessionExpired` without any request;
  no session answers `ScaRequired` without any request.
- **During a sync**: the token is renewed silently when it is 30 s from
  expiry, or once when a data call answers `401`.

## 3. The virtual keypad

The `PASSWORD` factor carries ten `{id, image}` keys, in an order that changes
at every login. The bank never gets the password: `IDToken1` is the ids of the
keys showing its digits, joined by one space.

The connector recognises each image by the SHA-256 of its decoded bytes,
against a table of known images (`keypad::KNOWN_KEYS`). All ten keys must be
recognised and show the ten digits exactly once, or nothing is typed. The
table is **empty** until S2 § 7 fact 2 (are the images stable per digit?) is
measured on a real account: until then, every password login stops at the
keypad with `Broken`, **before** the password is sent, so it can never cost an
attempt. If the images turn out not to be stable, typing needs digit
recognition, which this connector does not do.

## 4. OTP triggers

| Request | Can make the bank push | Sent as |
|---|---|---|
| first `POST authenticate` of the `authent` tree | possibly, on a device the bank does not trust (S2 § 7 item 1, not measured) | marked `triggers_sca()`, through `ctx.send` |
| password `POST authenticate` | yes: a Sécur'Pass on a new device | marked `triggers_sca()`, through `ctx.send` |
| Sécur'Pass polls | no: the push was already sent; they only ask whether it was approved | unmarked, interactive only (after the challenge) |
| `sso` tree | no: cookie only, nothing is answered if it asks for more | unmarked |
| everything else (configuration, routing, IdP check, tokens, `lastConnect`, data) | no | unmarked |

An unattended context refuses both marked requests before they leave, and the
connector does not even try: it stops before the first one.

## 5. Data

### 5.1 Accounts

`GET rs-ext /bapi/contract/v2/augmentedSynthesisViews?pfmCharacteristicsIndicator=true&productFamilyPFM=1,2,3,4,6,7,17,18,20,19`
(`application/hal+json`). A contract is any object carrying a
`contractPfmId` key (`null` included), wherever it sits in the HAL document;
cards (`augmentedCards`) are not accounts.

| Family | Kind | Notes |
|---|---|---|
| `1` | `Checking` | the current account |
| `2` | `Loan` | `2/11` revolving credit: no PFM id, no balance; listed, no transactions |
| `3` | `Savings` | `3/01` is both Livret A and Livret Jeune: only the label tells them apart |
| other (`4/05` PER, `6/…`) | left out | not an error; placements are out of scope (S2 § 4.2) |

The remote id is the `contractPfmId`, or `contract:{contractId}` for a
contract without one. The balance is `{value, currencyCode}`; the IBAN is
read when present.

### 5.2 Transactions

`GET rs-ext /bapi/pfm/user/v1.1/transactions?businessType=UserProfile&include=Merchant&take=50&skip={n}&orderBy=ByParsedData&parsedDataNameToOrderBy=accountingDate&includeSummary=true&useAndSearchForParsedData=false&accountIds={contractPfmId}`,
newest first.

- **Paging**: 50 rows a page, `skip` in rows, always moving forward; it ends
  at a short or empty page, at the total (`X-Total-Count`, else
  `meta.totalCount`), or at the first page reaching before the requested day.
  The depth is capped at 100 pages (5 000 rows): reaching it is `Broken`.
- **Pending**: the same query with `status=WD`, at most 4 pages; those rows
  are `Pending`, and a row listed there is not repeated as booked.
- **Row**: `id` (the bank's id; a row without one gets a synthetic id),
  `amount`, `currency`, `text` (else `parsedData.originalText`; untrusted
  text), the booking date from `parsedData.accountingDate` (else `date`).
- **Amounts** are JSON numbers with decimals. They are parsed from their
  decimal text into integer minor units, never through float arithmetic: a
  number of at most 15 significant digits comes back exactly from its `f64`,
  and a longer one, or one written with an exponent, is refused (`Broken`)
  rather than rounded.

## 6. Unattended re-login (ADR-0005)

Implemented in `login.rs`, tested in `src/relogin_tests.rs`, and **switched
off**: `RELOGIN_ACTIVATED` is `false`, so the manifest does not declare
`Capabilities::unattended_relogin`, the engine never builds a re-login context
for this connector, and one it got anyway stops with `ScaRequired` before any
request. It may only be turned on once the three facts of
[ADR-0005 § 5](../../adr/0005-unattended-trusted-device-relogin.md#5-activation-the-three-conditions-of-the-conditional-go)
are recorded (S2 § 7 items 1 to 3); turning it on also sends the first
`authenticate` call of a re-login **unmarked**, which condition 1 must have
proven harmless.

Once on, a scheduled sync whose session is dead, on a connection whose owner
opted in and whose session still carries a `termId`:

1. runs § 1 steps 1 to 5, reading the first step unmarked;
2. stops with `ScaRequired`, before the password, if that step announces
   anything but the password alone (another factor, a polling validation, an
   SCA-like phase, a filled notification context, an unknown callback), or if
   the keypad cannot be read or the stored password cannot be typed;
3. records the password-only step, sends the one marked password submit
   (behind the engine's write-ahead marker);
4. on `{tokenId, successUrl}`, records the acceptance before anything else,
   then § 1 steps 8 and 9;
5. on the keypad again or a `401`: `AuthFailed`; on any other step:
   `ScaRequired`, answering nothing; on anything else: `Broken`. The engine
   then switches re-login off (ADR-0005 § 3).

No device (`termId`), no re-login: the first trust always comes from an
interactive sync with the owner approving the Sécur'Pass.

## 7. Errors

| Situation | Error |
|---|---|
| unknown identifier, wrong password, password not typeable | `AuthFailed` |
| Sécur'Pass refused / dismissed / not approved in time | `ChallengeCancelled` / `ChallengeTimeout` |
| unattended, no session | `ScaRequired` |
| unattended, dead session or the `sso` tree asks for a login | `SessionExpired` |
| keypad not recognised (interactive), another IdP, an unknown factor, an unknown currency, an unexpected answer | `Broken` |
| `5xx` | `Network` (retried by the engine) |
| `429` | `RateLimited` (from the SDK client) |

Error texts carry protocol codes only (`code_or_redacted`), never a value
from the bank or the user.

## 8. Read-only

The access token carries write scopes, transfers among them (S2 § 3).
Read-only holds because the connector calls no write endpoint (its only `PUT`
is `lastConnect`, which the login web app sends after every login) and every
request is checked against the host allow-list. Review is the guard.

## 9. Fixtures, tests and what is still assumed

The fixtures in `crates/connectors/banque-populaire/fixtures/` are written by
hand from the study's field lists and are entirely fictional (canary tokens,
`FR76…0` IBAN, generic labels, keypad images that are the text `fake-key-N`):

| Scenario | Shows |
|---|---|
| `day1` | a new device: password, Sécur'Pass, accounts, 55 booked rows over two pages (twins, a row without id, one older than the requested day) and one pending |
| `day2` | the pending row booked under its own id |
| `trusted` | a trusted device: the password alone |
| `sso`, `sso-refused`, `token-expired` | the silent token, a session the bank no longer takes, a `401` mid-sync |
| `wrong-password`, `securpass-refused`, `not-iag`, `bad-currency`, `empty-page` | the failures |
| `relogin-*` | ADR-0005: a factor announced, a factor after the password, a refused password, an unknown answer |

What the fixtures **assume** and a first recorded run must confirm (S2 § 7
item 6): the shape of the synthesis (the family under `productFamilyPFM` as a
code or `{code}`, the balance under `balance`, the label under `label`), the
array holding the PFM rows (`data`; `transactions`, `items`, `content` and
`results` are accepted too), the pending query `status=WD`, and the login
values read from the bank's web app (`typ_srv`, `enseigne`, the `as-ext`
`redirect_uri`, the PFM path, whether `sso` needs a login hint).

`tests/connector.rs` ends with an `#[ignore]` live test
(`SOLDE_LIVE_IDENTIFIER`, `SOLDE_LIVE_PASSWORD`, `SOLDE_LIVE_REGION`); it needs
the keypad table first, and may push a Sécur'Pass to the phone.
