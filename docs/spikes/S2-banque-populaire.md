# S2 — Banque Populaire feasibility study

*Task S2 of the V1 plan (issue #35). Status: **measured on a real account on
2026-12-01**, in a browser, on one account at one regional bank. The probe in
`spikes/banque-populaire/` turns each measurement into a repeatable command;
the rows marked **[to measure]** wait for its runs (§ 7).*

*Decision (2026-12-08): the maintainer amended the `Unattended` rule by
[ADR-0005](../adr/0005-unattended-trusted-device-relogin.md), which opens the
conditional go of § 0. Its three conditions (§ 7, items 1 to 3) still have to
be proven before a release enables the unattended re-login.*

Provenance: the protocol notes come from four sources, tagged where they are
used:

- **[live]** — what was measured on the maintainer's own account on
  2026-12-01, through a browser session (network traffic and the IAG session
  endpoint). Facts only, no values.
- **[bank-js]** — the bank's public login web app, served without a login under
  `https://www.icgauth.banquepopulaire.fr/se-connecter/` (read 2026-12-01).
- **[woob]** — [Woob](https://woob.tech/) `modules/banquepopulaire` (LGPL),
  read for the protocol only; the code in `spikes/` is a clean-room rewrite.
- **[picsou]** — [Cloeille/picsou-finance](https://github.com/Cloeille/picsou-finance)
  (`docs/features/banque-populaire.md`, `services/caisse-epargne-auth/README.md`),
  Apache-2.0 with the Commons Clause, which is not an OSI licence: **facts
  only, no code copied**.

Neither Woob nor picsou describes the login stack measured here (§ 2.1): both
document the previous one.

No real data appears here: counts, field names, protocol codes and durations
only, never an identifier, an account number, an IBAN, an amount, a name, a
label, a token or a cookie value.

## 0. Verdict

| Criterion (issue #35) | Verdict | Evidence |
|---|---|---|
| Accounts on the real account | **Yes** — current account, Livret A, Livret Jeune; a revolving credit is listed too, with no balance and no PFM id | § 4.2 |
| Transactions on the real account | **Yes** — PFM endpoint, pages of 50 rows paged by `skip`, 1316 rows announced on the current account, about 9 months reached by scrolling; full depth **[to measure]** (`probe --deep`) | § 4.3 |
| Auth + SCA | **Yes** — identifier, virtual keypad (10 `{id, image}` keys in JSON), Sécur'Pass validation in the app, on a **new** IAG (ForgeRock) stack that neither Woob nor picsou describes | § 2.1, § 2.2, § 4.1 |
| Placements | **Not measurable** — the account holds none. picsou documents PER and assurance vie on the BPCE platform; not observed here | § 4.2 |
| `Unattended` sync for 24 h or more without an OTP, with the saved session alone | **No** — the IAG session dies after **10 minutes idle** (confirmed) and 4 hours at most; the access token lives 269 s and comes with **no refresh token** | § 2.3, § 4.4 |
| SCA at most once per 90 days | **Partly** — after one Sécur'Pass the device is trusted and the next logins ask for the password only; how long that trust lasts is **[to measure]** | § 2.4, § 4.5 |

**Bottom line: no-go under the current rule, with a conditional go that only
the maintainer can open.**

The connector itself works: login, keypad, Sécur'Pass, accounts and
transactions all go through over plain HTTP. What fails is the `Unattended`
criterion. The saved session cannot carry a scheduled sync past a few minutes,
and the only thing that outlives it — a trusted device that skips the
Sécur'Pass — still needs the **password** to log in again. Today's rule
forbids exactly that: an unattended sync holds no credentials and may not log
in with a password
([writing-a-connector.md § 4](../connectors/writing-a-connector.md),
[ADR-0001](../adr/0001-architecture-v1.md)).

So there are two outcomes, and choosing between them is the maintainer's
decision, not this report's:

- **The rule stays.** AC3 is not met for the direct Banque Populaire connector.
  That is recorded as a waiver in `docs/release/waivers.md`, Banque Populaire
  users are pointed to Enable Banking (one ASPSP per regional bank,
  [enable-banking.md § 5](enable-banking.md)), and M5b (statement import) is
  triggered for them. A direct connector could still exist for user-initiated
  syncs only; it would never be an automatic source.
- **An ADR amends the rule** to allow an unattended *password* re-login on a
  device the bank already trusts. That is a **conditional go**, and the
  conditions are facts the probe must still prove (§ 6, § 7):
  1. the bank announces, **before** the password is sent, whether a second
     factor will follow, so an unattended run can stop without pushing a
     notification to the user's phone (`relogin`);
  2. the keypad images are **stable per digit** across sessions, otherwise the
     password cannot be typed without the user (`login` / `relogin` hashes);
  3. the device trust lasts long enough to matter — measured at +1 day,
     +7 days, +30 days and beyond.

Two protocol facts matter beyond the go/no-go:

- **The login moved to a new stack.** Banque Populaire now authenticates on a
  ForgeRock Access Management deployment ("IAG") per regional bank, driven by a
  JSON authentication tree. Every open-source client we read targets the
  previous SAML-based flow. The data endpoints did **not** change (§ 2.5).
- **The access token is short and cannot be refreshed.** 269 s, no
  `refresh_token`; a new one is minted silently from the IAG session cookie
  while that session lives. A sync has to finish inside one session, and a
  long paging run has to expect a `401` and mint again.

## 1. The question

Banque Populaire is one of the three banks Solde's V1 plans a direct connector
for. Enable Banking already covers it through PSD2, one ASPSP per regional bank
([enable-banking.md § 5](enable-banking.md)), so the direct connector only earns
its place if it does something better: reach data the PSD2 channel misses, or
sync without the user. The issue sets four questions:

1. can a client log in, including the strong customer authentication (SCA);
2. are the accounts and their transactions reachable on a real account;
3. are placements (savings and investment products) reachable;
4. can an `Unattended` sync run for 24 hours or more without an OTP, with an
   SCA at most once every 90 days.

The rule that shapes all of this, from
[ADR-0001](../adr/0001-architecture-v1.md) and
[writing-a-connector.md](../connectors/writing-a-connector.md): **scheduled,
background and MCP-triggered syncs never start an interactive challenge, and
they hold no credentials**. A session saved after a user-initiated login is
all they get.

## 2. Protocol, as observed

### 2.1 Login on the IAG stack

The login web app (`www.icgauth.banquepopulaire.fr`) now hands
authentication to a ForgeRock Access Management server per regional bank,
`https://{cdetab}-auth-iag.banquepopulaire.fr`, realm `/idp` **[live]**.
`{cdetab}` is the public code of the regional bank. Around it sit the hosts the
older flow already used: an anonymous authorization server (`as-ano-bad-ib`),
the authenticated one (`as-ext-bad-ib`) and the data hosts (`rs-ano-bad-ib`,
`rs-ext-bad-ib`) **[live]**, [woob] for the last three.

The interactive login, all inside one page of the login app **[live]**:

1. **Anonymous token**: `POST` to `as-ano` with `grant_type=client_credentials`
   and a public client id from the app's settings file `assets/xld-keys.json`
   **[live]**, **[bank-js]**. The probe reads that file at run time; the
   repository holds none of its values.
2. **Identification routing**: `POST rs-ano …/bapi/user/v1/users/identificationRouting`
   with the identifier and the regional bank; the answer carries the login the
   IAG tree expects **[live]**, body shape **[bank-js]**.
3. **IdP check**: `POST rs-ano …/bapi/authenticationSetting/v1/idps/userCheck`
   (`201`), whose answer says which identity provider serves the user — `IAG`
   here **[live]**, **[bank-js]**.
4. **Transaction**: `POST {iag}/authorize/generate/{uuid}` returns the request
   object, a **JWE** (RSA-OAEP-256 / A128CBC-HS256), and the client id to use
   **[live]**, body **[bank-js]**. Then
   `GET {iag}/am/oauth2/authorize?…&request=<JWE>` with PKCE (S256),
   `response_mode=form_post`, `prompt=login`: the URL is about 3.5k characters
   long **[live]**. It redirects to `{iag}/authorize/callback`.
5. **Authentication tree**:
   `POST {iag}/am/json/authenticate?authIndexType=service&authIndexValue=authent`.
   The first answer is a ForgeRock step: an `authId` (a JWT of about 58 kB) and
   three callbacks **[live]**:
   - `PasswordCallback` (`IDToken1`),
   - `ConfirmationCallback` (`IDToken2`),
   - `MetadataCallback`, which carries the real state: `phase`
     (`state`, `fallback`, `retry_counter`…), the **factors** to come
     (`factors[].type`, here `PASSWORD`, with `min_size`, `max_size` and the
     `keyboard`), and a `context` with the device description (`term_id`,
     `typ_tech`, `os`, `device_name`…) and the notification texts.
6. **Virtual keypad**: `keyboard` is **ten `{id, image}` objects in the JSON**
   **[live]**. No page has to be rendered to get them. `IDToken1` is the ids
   of the clicked keys joined by one space **[bank-js]**: eight UUIDs and seven
   spaces make 295 characters, the exact length seen on the wire **[live]**.
   The `ConfirmationCallback` keeps the server's default value; the app only
   changes it to cancel, fall back or ask for the audio keypad **[bank-js]**.
7. **Password submit**: `POST …/authenticate` with `{authId, callbacks}`. On a
   trusted device it answers `200 {tokenId, successUrl}` directly **[live]**;
   on a new device the Sécur'Pass step comes next (§ 2.2).
8. **Tokens**: `GET successUrl` returns a form_post page carrying a `code`; the
   app swaps it at `{iag}/am/oauth2/access_token`, then asks `as-ext` for its
   own code with `id_token_hint` and PKCE, and swaps that at `as-ext` for the
   access token **[live]**, details **[bank-js]**.
9. **Device and session bridge**: `PUT rs-ext …/bapi/user/v1/user/lastConnect`
   (`204`) with `X-Id-Terminal: <termId>`, then
   `POST icgauth /gsu/sessions` with the `id_token`, the `termId` and a few
   session ids **[live]**. `termId` is a random UUID the app creates once and
   keeps in `localStorage` **[bank-js]**; Woob already sent it as
   `X-Id-Terminal` on the older flow and notes that presenting it again
   "will avoid triggering another SCA" **[woob]**.

Before the login, the app also calls a device endpoint with a `deviceID`
parameter; that id changed between two page loads, so it is not the trust
carrier on its own **[live]**.

### 2.2 Sécur'Pass

On a device the bank does not know, the password submit is followed by a
Sécur'Pass step: the user approves the login in the Banque Populaire app
**[live]**. The factor carries `asynchronousWaitingTime` (ms) and
`requestTimeToLive` (s), and the app re-posts `{authId, callbacks:
[ConfirmationCallback]}` at that interval until the tree answers a session
**[bank-js]**. The `id_token` then says `amr: ["password", "securpass"]`
**[live]**.

The other factor types the login app knows are `PASSWORD_ENROLL`, `SMS`, `CAP`,
`CERTIFICATE` and `TLS_CLIENT_CERTIFICATE` **[bank-js]**; only `PASSWORD` and
Sécur'Pass were seen on this account.

### 2.3 Session and tokens

| Item | Lifetime | Source |
|---|---|---|
| `as-ext` access token (Bearer) | **269 s** (268 on the next login) | [live] |
| `refresh_token` | **none** | [live] |
| `id_token` | 4 h (`exp − iat` = 14 400 s) | [live] |
| IAG session, idle | **10 min** after the last access (`maxIdleExpirationTime`) | [live] |
| IAG session, absolute | 4 h after the login (`maxSessionExpirationTime`) | [live] |

- The IAG session lives in an httpOnly cookie on the IAG host.
  `POST {iag}/am/json/sessions?_action=getSessionInfo` (header
  `Accept-API-Version: resource=4.0`, cookie only) reports both expiries
  **[live]**.
- While the session lives, a new access token is minted **silently**: the
  same authorize call with `typ_act=sso`, then
  `POST …/authenticate?authIndexType=service&authIndexValue=sso` with an empty
  body answers `{tokenId, successUrl}` from the cookie alone **[live]**. No
  credential, no interaction: this is what an `Unattended` sync could use.
- **Idle expiry confirmed**: after about 13.5 minutes without activity,
  `getSessionInfo` answered `401` and the customer area sent the browser back
  to the login page **[live]**. The bank's web app keeps the session alive
  while it is open; nothing does when it is closed.
- Data calls on `rs-ext` carry the Bearer token only, no cookies **[live]**.

### 2.4 Device trust

**[live]** — after the first login with Sécur'Pass, two later logins from the
same browser profile asked for the **identifier and password only**:

- no Sécur'Pass prompt;
- the new `id_token` says `amr: ["urn:bpce:amr:password"]`;
- new session, same scopes, same 4 h `id_token`, same 269 s access token.

The first login had started from empty browser storage, so the device
identity was created during that login and bound to the Sécur'Pass approval.
The likeliest carrier is the `termId` sent on `lastConnect` and
`/gsu/sessions` (§ 2.1, item 9). That fits Woob's note, but it is not proven:
the `relogin` command checks it on a fresh process with only the saved
`termId` and cookies.

What is **not** known yet is the only number that matters for the
90-day criterion: **how long the trust lasts**.

### 2.5 Data endpoints

Unchanged from the older flow **[live]**, matching [woob] and [picsou]:

- **Synthesis**:
  `GET rs-ext …/bapi/contract/v2/augmentedSynthesisViews?pfmCharacteristicsIndicator=true&productFamilyPFM=1,2,3,4,6,7,17,18,20,19`
  (`application/hal+json`). One entry per contract, with a family/sub-type
  code, a `contractPfmId` when the contract has transactions, the balance as
  `{value, currencyCode}`, cards under `augmentedCards`, savings ceilings, and
  `_links` to per-contract views.
- **Transactions (PFM)**: `GET rs-ext …/pfm/user/v1.1/transactions` with
  `businessType=UserProfile`, `include=Merchant`, `take=50`, `skip=N`,
  `includeSummary=true`, a `parsedData` filter (granularity and status) and
  `accountIds={contractPfmId}`. The total comes back in an `X-Total-Count`
  header and in `meta {totalCount, totalAmount, nextPageToken}`. Pending rows:
  the same endpoint with `status=WD` **[live]**. picsou pages with
  `nextPageToken` **[picsou]**; the web app pages with `skip` **[live]**. Both
  exist.
- **Amounts** are JSON numbers with decimals (`N.00`), at contract and row
  level **[live]**. A JSON parser that goes through `f64` would round them, so
  a connector parses the **raw number text** into integer minor units — the
  probe enables `serde_json`'s `arbitrary_precision` and uses the SDK's
  `Currency::parse_minor`.

## 3. Mapping to the connector SDK

What the measurements settle:

- **`LoginContext` fits the interactive login unchanged.** The first
  `authenticate` call and the password submit can both lead to a push
  notification, so they are `triggers_sca()` requests sent through
  `ctx.send`; Sécur'Pass is `Challenge::AppValidation` plus a poll at the
  interval the bank announces. The probe already does exactly this with the
  real SDK. An unattended context refuses both requests before they leave the
  machine.
- **The keypad needs no browser.** The ten images arrive in JSON, and the
  password goes back as key ids. A connector maps each image to its digit
  (the probe asks the user for positions instead, which is fine for a spike and
  not for a sync). The browser-helper is therefore **not required** for the
  login as long as this plain-HTTP path holds; it stays the fallback if the bank
  starts requiring a rendered page or a browser signal.
- **`SessionBlob` is the IAG cookie jar plus the `termId`.** No token is worth
  saving: the access token is dead in under five minutes. The SDK's
  `HttpClient` has no cookie jar on purpose, so the connector keeps one (the
  probe's `src/session.rs`: domain and path matching, expiry, host-only
  cookies). No identifier, password or keypad mapping goes in the session
  (`check_session_holds_no_credentials`).
- **`Unattended` can mint a token from the session, but only for minutes.**
  The silent `sso` mint needs no credential and no interaction, so it is
  allowed today. It works for up to 10 minutes after the last activity: in
  practice, only a sync that starts right after a user-initiated one. After
  that the honest answer is `SessionExpired`, decided from the stored expiry
  without a request.
- **A password re-login on a trusted device does not fit the current rule.**
  It needs the password, and an `Unattended` context holds none by
  construction. Allowing it would mean a new kind of context — credentials
  without interaction, and a hard stop on any announced second factor — which
  is an ADR, not a connector change (§ 6).
- **`accounts()` maps from the synthesis.** Family `1` is the current account;
  `3/01` covers both Livret A and Livret Jeune and only the product label tells
  them apart **[picsou]**; a contract without a `contractPfmId` has no
  transactions; cards are not accounts. picsou lists more families seen on
  other accounts (`3/02`, `3/04`, `3/27`, `3/28`, `4/05`, `4/09`, `4/10`,
  `6/12`, `6/13`) **[picsou]**: a connector maps the ones it knows and reports
  the rest as unsupported, never as a failure.
- **`transactions()` maps from PFM.** Each row has `id`, `amount`,
  `currency`, `text`, `date`, `dueDate`, `originalDate`, `accountId`,
  `categoryId` and a `parsedData` object (`status`, `transactionTypeCode`,
  `accountingDate`, `originalText`, extra label lines) **[live]**. Paging is
  capped and must move forward (the SDK's pagination rule).
- **Read-only is the connector's job.** The token's scope list is huge and
  includes **write** scopes (transfers among them) **[live]**. Nothing in the
  connector may call a write endpoint; review and the host allow-list are the
  guard, not the token.

## 4. Measurements

From the browser session of 2026-12-01 on one account **[live]**. Counts,
names and codes only.

### 4.1 Login and SCA

| Question | Answer |
|---|---|
| Identity provider | `IAG` (ForgeRock AM, realm `/idp`) |
| First factor | password on a virtual keypad: 10 `{id, image}` keys in the JSON |
| `IDToken1` length | 295 characters (8 key ids + 7 separators) |
| Second factor on a new device | Sécur'Pass, approved in the app |
| `amr` after the first login | `password`, `securpass` |
| `amr` on the next logins (same browser) | `urn:bpce:amr:password` only |
| Captcha or anti-bot challenge | none seen |
| Browser required | no: every step is JSON or a redirect |

### 4.2 Accounts

The synthesis lists **4 contracts** on this account:

| Family / sub | Kind | `contractPfmId` | Balance |
|---|---|---|---|
| `1` | current account (1 card under `augmentedCards`, `cardCreditIndicator` true) | yes | yes |
| `3/01` | Livret A (ceiling, filling ratio, remaining capacity) | yes | yes |
| `3/01` | Livret Jeune (same fields) | yes | yes |
| `2/11` | revolving credit | `null` | `null` |

**Placements**: none on this account, so the criterion cannot be measured
here. picsou reads a PER (`4/05`) and an assurance vie on the BPCE platform
through a separate insurer portal and its own token **[picsou]**; that path is
unverified for Solde and stays out of scope until an account that holds one
can test it.

### 4.3 Transactions

- **50 rows per page**, paged with `skip` (in rows).
- `X-Total-Count`: **1316** on the current account.
- Scrolling the web app reached 9 pages (450 rows), about **9 months** back.
  The full depth — is it bounded by rows or by time? — is **[to measure]**
  with `probe --deep` (up to 200 pages per account).
- The Livret A paged past `skip=100` (more than 100 rows), with an
  accounting-date order **[live]**.
- Fields: as listed in § 3. Amounts are decimals in JSON, parsed from the raw
  text.

### 4.4 Session reuse

| Check | Result |
|---|---|
| Access token lifetime | 269 s, no refresh token |
| Silent mint from the IAG cookie (`sso` tree) | works while the session lives |
| Session idle limit announced by the bank | 10 min |
| Session idle limit observed | expired at ≤ 13.5 min without activity (`401`) |
| Session absolute limit announced | 4 h |
| Reusable without an OTP for 24 h | **no** |

### 4.5 Device trust

| Check | Result |
|---|---|
| Re-login after logout, same browser, 5 minutes later | password only, no Sécur'Pass |
| Third login, ~9 minutes later | password only |
| Trust after 1 day, 7 days, 30 days, 90 days | **[to measure]** (`relogin`) |
| Does the first step announce a second factor before the password? | **[to measure]** (`relogin`): on a trusted device the first step lists `PASSWORD` only, but the untrusted case was not recorded |
| Keypad images stable per digit across sessions | **[to measure]** (`login` / `relogin` hashes) |

## 5. Risks

- **Unofficial, freshly changed API.** The login stack changed recently enough
  that no open-source client describes it yet. More changes will come without
  notice. A direct connector starts at `Stability::Experimental`.
- **Account lock.** Three wrong passwords in a row lock online access. A
  connector that types the keypad has to stop at the first refusal and never
  retry on its own — and an unattended re-login, if ever allowed, raises the
  stakes: a silent keypad change would burn attempts without the user knowing.
- **Notification spam.** An unattended run that reaches a Sécur'Pass step
  sends a push to the user's phone that nobody asked for. That is precisely
  what the `Unattended` rule exists to prevent, and why condition 1 of the
  conditional go is "announced before the password", not "noticed after it".
- **Holding the password.** Any unattended re-login means the server keeps
  the password usable without the user, sealed in the vault but decryptable
  by the sync engine on a schedule. That changes the threat model of
  [ADR-0001](../adr/0001-architecture-v1.md) and is the real cost of the
  conditional go.
- **Write-capable tokens.** The access token carries write scopes. A bug, or a
  hostile change, could reach a transfer endpoint. Read-only has to hold by
  construction in the connector, and the host allow-list must stay narrow.
- **Egress proxies.** A deployment behind a filtering proxy has to allow
  `POST`, `PUT` and `DELETE` to `*.banquepopulaire.fr` and URLs longer than
  2048 characters (the JWE `request` parameter) **[live]**. A proxy that only
  allows `GET`, or truncates long URLs, breaks the login with an unhelpful
  error. Third-party trackers the web app loads can be blocked without any
  effect on the bank flow.
- **Regional banks.** Each regional bank has its own IAG host. The connector
  takes `cdetab` from the user (or the identification routing) and never
  hard-codes one region, the same rule as for Enable Banking
  ([enable-banking.md § 5.1](enable-banking.md)).

## 6. What it changes in the plan

1. **The direct connector is feasible for user-initiated syncs.** Login,
   keypad, Sécur'Pass, accounts and transactions work over plain HTTP, with no
   browser-helper.
2. **AC3 is not met under the current rule.** The decision goes to the
   maintainer:
   - **if the rule stays**: the waiver is recorded in
     `docs/release/waivers.md`, Banque Populaire users use Enable Banking for
     automatic syncs, and M5b (statement import) is triggered for them;
   - **if an ADR amends the rule** to allow an unattended password re-login on
     a trusted device: the go is conditional on the three facts in § 0, and the
     ADR also has to define the new context (credentials, no interaction, hard
     stop on any announced factor), how the password is held, and what the user
     sees when the trust expires.
3. **Whatever the decision, sync design assumes a short session.** One sync
   runs inside one IAG session (10 min idle, 4 h max) and re-mints the 269 s
   access token as it goes; no state carries over between syncs except the
   cookie jar and the `termId`.
4. **Self-hosting docs** need a note on egress proxies (§ 5) once a Banque
   Populaire connector ships.

## 7. Still to confirm

1. **Does the bank announce a second factor before the password?** —
   `bp-spike relogin` stops before sending the password if the first step lists
   anything but a single `PASSWORD` factor. If the Sécur'Pass only shows up
   *after* the password, condition 1 fails and so does the conditional go.
   The older flow did expose it up front (a security level read before the
   password) **[woob]**; the IAG tree has not been seen doing it yet.
2. **Are the keypad images stable per digit?** — `login` and `relogin` print
   the SHA-256 of each image; matching hashes for the same digits across
   sessions mean a connector can type the password from a stored mapping.
3. **How long does the device trust last?** — `relogin` at +1 day, +7 days,
   +30 days and +90 days. Is `termId` really the carrier, or do the IAG cookies
   matter too?
4. **How deep is the history?** — `probe --deep`; is the limit rows or time?
5. **Placements** — on an account that holds a PER or an assurance vie.
6. The values the probe reads from the bank's web app rather than from the
   wire: `typ_srv`, `enseigne`, the exact PFM path prefix, the `as-ext`
   `redirect_uri`, and whether the `sso` tree needs a login hint
   ([probe README](../../spikes/banque-populaire/README.md#provenance)).

## 8. Sources

Read on 2026-12-01:

- Issue #35, *S2 – Banque Populaire spike* —
  <https://github.com/Jivadio/solde/issues/35>
- The probe: [`spikes/banque-populaire/`](../../spikes/banque-populaire/README.md),
  its commands and its [bank-js] facts.
- The bank's public login web app,
  `https://www.icgauth.banquepopulaire.fr/se-connecter/`, and its settings file
  `assets/xld-keys.json` (served without a login).
- Woob, `modules/banquepopulaire/browser.py` (LGPL) — the older SAML flow, the
  virtual keypad, the `termId` / `X-Id-Terminal` device id and its link to SCA.
  Protocol reading only, no code copied.
- Cloeille/picsou-finance, `docs/features/banque-populaire.md` and
  `services/caisse-epargne-auth/README.md` — Apache-2.0 with the Commons Clause,
  so **facts only**: contract families, the PFM paging by `nextPageToken`, the
  PER and assurance vie path, the shared BPCE platform. No code copied.
- [enable-banking.md](enable-banking.md) — Banque Populaire over PSD2, one ASPSP
  per regional bank.
- [writing-a-connector.md](../connectors/writing-a-connector.md) and
  [ADR-0001](../adr/0001-architecture-v1.md) — the `Unattended` rule.
- [S1-trade-republic.md](S1-trade-republic.md) — the sibling study.
