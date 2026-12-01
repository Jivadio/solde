# S2 — Banque Populaire: login with Sécur'Pass, accounts, transactions

*Spike S2, milestone M1. Status: **prepared, not run live yet** (2026-12-01).
The tooling is built and tested against a fake bank; the go/no-go needs one
real session by the maintainer (see [Results](#results)).*

## The question

Can Solde read a Banque Populaire (BPCE) account directly, without Enable
Banking? Go criteria (plan V1, M1 S2):

- accounts and transactions are read on a real account;
- an `Unattended` sync works for at least 24 h without an OTP;
- strong authentication (SCA) is needed at most once per 90 days.

No-go (AC3 not met): the direct connector is waived in
`docs/release/waivers.md`, Banque Populaire users go through Enable Banking,
and M5b is triggered.

## Provenance and licence

This document is written from protocol observations, in my own words
(clean-room). Two sources were *read*, never copied:

- the maintainer's earlier project (Picsou), whose Banque Populaire and
  Caisse d'Épargne flow was validated live on two regional banks (Rives de
  Paris, Val de France); its licence is Apache-2.0 with the Commons Clause;
- Woob's BPCE modules (LGPL), as a second reference, protocol reading only.

No code, selector table, regular expression or fixture was copied from either.
Solde is AGPL-3.0-or-later. Reusing real Picsou code would need an explicit
relicensing decision by its author; nothing here depends on it.

## What was built

- `spikes/s2-banque-populaire/`: a throwaway Rust binary (workspace member,
  `publish = false`, not part of the shipped artefacts). It uses the SDK
  `HttpClient` for every HTTP call.
- `spikes/s2-banque-populaire/driver/login.mjs`: a small Playwright driver that
  owns the browser for the login only. The Rust side talks to it with JSON
  lines over a pipe.
- Tests against a fake bank on loopback (`tests/fake_bank.rs`): no real
  network.

Sensitive-data rules the tool follows:

- the identifier and the keypad answer are typed at a hidden prompt: no
  argument, no environment variable, no file;
- the identifier travels to the driver on its stdin only;
- the keypad pictures go to a private (0700) temp directory removed on exit;
- cookies, the authorize query, tokens and every response body stay in
  memory, in zeroizing SDK types, and are never logged;
- the report holds counters, key names, `family/sub` product codes,
  durations and fixed error codes. A test asserts that the identifier,
  cookie, token, SAML values, contract ids, labels and amounts never appear
  in it.

## The protocol (as observed on the BPCE platform)

### Login (browser)

1. Open `https://www.icgauth.banquepopulaire.fr/se-connecter/sso?service=cyber`.
   `service=dei` ends on an error page.
2. Dismiss the optional consent banner (`#no_consent_btn`).
3. Pick the regional bank in the `neo-select-simple` combobox (12 banks:
   Alsace Lorraine Champagne, Aquitaine Centre Atlantique, Auvergne Rhône
   Alpes, Bourgogne Franche-Comté, BRED, Grand Ouest, Méditerranée, Nord,
   Occitane, Rives de Paris, Sud, Val de France).
4. Type the identifier (a letter, then up to 19 letters or digits; the field
   id is `neo-input-<n>`, and `n` varies between deployments: match the prefix).
5. A virtual keypad of ten shuffled `.keyboard-button` pictures appears. The
   shuffle changes at every login, so no lookup table is possible: the user
   looks at the pictures and says which button shows each digit of their code
   (6 to 12 positions); the driver clicks them.
6. The bank asks for a Sécur'Pass approval on the phone (`(modal:icg/cloudcard)`
   modal). Allow about 2 minutes.
7. A wrong identifier still shows a keypad; the failure only appears after
   it, as an "identifiant ou mot de passe erroné" modal.
8. Once in `/espace-client/`, the page calls `/api/oauth/v2/authorize`. That
   query (client id, redirect URI, scope...) is the part to capture: other
   authorize calls made from the login host use another client and are ignored.
   Reloading the client space makes it fire again.

### Replay chain (plain HTTP, no browser)

Cookies of the SSO session plus the captured authorize query are enough to
mint a bearer token repeatedly, with no user interaction:

1. `POST {authorize}?{captured query}&code_challenge=S256(..)&code_challenge_method=S256&nonce=..`
   with an empty form body. Answer: `{action, parameters: {SAMLRequest}}`.
2. `POST {action}` form `SAMLRequest=..`. It may answer `303` to a same-host
   `GET` (followed once, same host and scheme only). Answer:
   `response.status == "AUTHENTICATION_SUCCESS"` and
   `response.saml2_post: {action, samlResponse}`. **This status is the session
   validity signal**; `401`/`403` or any other status means the SSO session is
   no longer accepted.
3. `POST {saml2_post.action}` form `SAMLResponse=..`. Answer: `parameters.code`.
4. `POST {token}` form `grant_type=authorization_code`, `client_id`, `code`,
   `code_verifier`, `redirect_uri`. Answer: `access_token`, `token_type`
   `Bearer`, `expires_in` (about 267 s observed; refuse anything above 3600 s).

`/gsu/sessions/me/status` is not a usable validity check (it answers `202`
even for live sessions).

### Data calls (GET, `Authorization: Bearer`)

- Contracts: `/bapi/contract/v2/augmentedSynthesisViews?pfmCharacteristicsIndicator=true&productFamilyPFM=1,2,3,4,6,7,17,18,20,19`.
  Answer `items[]`; each has `identification.productFamilyPFM.code`,
  `identification.subProductFamilyPFM.code`, `identification.contractPfmId`
  (integer, or `null` for contracts without a PFM feed) and
  `identification.contractId.id`.
- Transactions: `/pfm/user/v1.1/transactions` with `accountIds=<contractPfmId>`,
  `take=50`, `orderBy=ByParsedData`, `parsedDataNameToOrderBy=accountingDate`,
  `businessType=UserProfile`, `include=Merchant`, `includeDisabledAccounts=true`,
  `includeSummary=true`, `useAndSearchForParsedData=false` and
  `parsedData=[{"key":"transactionGranularityCode","value":"IN"},{"key":"transactionGranularityCode","value":"ST"},{"key":"status","value":"AC"}]`.
  Answer `data[]` (rows carry `id`, `accountId`, `amount`,
  `parsedData.accountingDate`...) and `meta.nextPageToken`, passed back as
  `pageToken`. Rows come newest first by accounting date: stop at the first
  row older than the window. Cap the walk (60 pages per account observed as
  safe).

### Host allow-list

Everything the bank hands back (`action` URLs) must stay on
`https://*.banquepopulaire.fr` (no port, no user info, never the bare apex or a
look-alike). Observed hosts:

| Role | Host |
| --- | --- |
| Login | `www.icgauth.banquepopulaire.fr` |
| Authorization and token | `www.as-ext-bad-ib.banquepopulaire.fr` |
| Data | `www.rs-ext-bad-ib.banquepopulaire.fr` |
| Client space | `www.banquepopulaire.fr/espace-client/` |

Loans and the PER insurer app use other hosts (`*.bpce.fr`,
`espace-assurances-de-personnes.banquepopulaire.fr`) and their own token
chains; they are out of this spike. Redirects are never followed blindly: the
SDK client does not follow them, the single `303` of step 2 is handled by hand.

### Error codes

| Where | Signal | Meaning |
| --- | --- | --- |
| Replay step 2 | `401`/`403`, or status other than `AUTHENTICATION_SUCCESS` | `SESSION_EXPIRED`: a new login is needed |
| Data call | `401` | token no longer accepted; mint a new one, and if that fails `SESSION_EXPIRED` |
| Any step | other status, non-JSON, missing field | `UPSTREAM_UNAVAILABLE` / `UPSTREAM_FORMAT_CHANGED` |
| Login | modal "identifiant ou mot de passe erroné" | bad credentials |
| Login | no approval within the window | timeout |

### Account families (`productFamilyPFM` / `subProductFamilyPFM`)

Observed live: current account `1`, Livret A and Livret Jeune `3/01`, LDDS
`3/28`, CSL `3/02`, PEL `3/04`, LEP `3/27`, PER `4/05`, term deposit `4/09`,
cooperative shares `4/10` (the last two and the PER have a `null`
`contractPfmId`). A revolving credit `2/11` exists but is not an account to
import; loan families `6/12` and `6/13` were not observed. Cards were left
out. `3/01` covers several regulated books, told apart by `productLabel`.

### Observed limits

- On-demand sync only; the source project limited itself to 10 requests per
  minute per IP.
- Bearer token about 267 s; cache until `expires_in - 30 s`.
- Response bodies are small (the SDK caps them at 16 MiB anyway); keep a
  25 s per-request timeout and a 10 s connect timeout.
- **Not measured anywhere**: the lifetime of the SSO cookie session, and how
  often the bank asks for Sécur'Pass again. That is exactly what this spike
  has to answer.

## What can be decided already

Every login needs the user: keypad plus Sécur'Pass. So the connector must
mark the login `triggers_sca()`, an `Unattended` sync can only replay the
chain, and the whole go/no-go reduces to one number: **how long the SSO
cookies keep answering `AUTHENTICATION_SUCCESS`**.

- If the answer is at least 24 h, and re-login is then asked at most every 90
  days, Unattended sync is possible: go (AC3 met).
- If it is minutes or hours, scheduled syncs would stall on the next
  Sécur'Pass: no-go, waiver and Enable Banking.

The 90-day part cannot be proven in one session; the spike measures the
cookie lifetime and any renewal, and the full 90-day claim stays a
hypothesis until used for weeks.

## Running it (maintainer only, needs a real account)

On your own machine, from a checkout of this branch, with Node 22 and
Rust 1.97:

```sh
npm --prefix spikes/s2-banque-populaire/driver install --no-audit --no-fund
npx --prefix spikes/s2-banque-populaire/driver playwright install chromium
cargo run --release -p solde-spike-s2-banque-populaire -- \
  --region RIVES_DE_PARIS --probe-minutes 5,30,120,480,1440 \
  --out /tmp/s2-report.json
```

Use your own `--region` code (one of the twelve above). The program asks for
the identifier (hidden), shows where the keypad pictures are, asks which
button shows each digit of your code (hidden), then waits for your Sécur'Pass
approval. It reads accounts and 90 days of transactions, then replays the
chain at each `--probe-minutes` delay and stops at the first expiry. Keep the
terminal open for the whole run (24 h for the full AC3 probe; a shorter
`--probe-minutes 5,30,120` already tells whether the window is minutes or
hours). Post `/tmp/s2-report.json` (scrubbed) in issue #35.

Read the report before posting it: it should hold only counts, `family/sub`
codes, key names, durations and codes. If anything looks personal, do not post
it.

## Results

*To be filled from the scrubbed report of the live run.*

| Criterion | Result |
| --- | --- |
| Accounts listed on a real account | not run |
| Transactions read (90 days) | not run |
| SSO session lifetime / Unattended ≥ 24 h | not run |
| SCA at most once per 90 days | not run (needs weeks of use) |

### Verified without a real account

- Allow-list, PKCE S256 (RFC 7636 test vector), cookie-domain matching.
- The whole chain against a fake bank: authorize, `303` on the AuthnRequest,
  consume, token (the fake checks the PKCE verifier against the challenge),
  synthesis, paginated transactions with the window cut-off, session
  probes, an expired session, a hostile `action` URL (never called), driver
  failures and malformed keypad answers.
- The report never contains the identifier, cookie, token, SAML values, ids,
  labels or amounts.

### Not verified

- The browser driver (`login.mjs`) against the live login page: selectors come
  from observations of the source project and may have moved.
- Every real response shape, until the live run. The report records key names
  so a drift is visible.
