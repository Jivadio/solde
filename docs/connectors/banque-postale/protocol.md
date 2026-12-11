# La Banque Postale — bank protocol

*Status: implemented; live validation pending. Provenance: derived from the
author's reference implementation (`lbp-auth` sidecar) live runs and its
captured markup, rewritten here in our own words — no code copied. The
browser-driven login path is live-validated by the author; the maintainer's
live run is still pending, and the HTTP-polling approval variant (§ 4, variant B)
is not live-validated. The connector drives the login in the browser helper,
shows the keypad the bank currently sends, submits the clicked positions through
the page itself, and then reads the data pages over HTTP. No real credentials,
identifiers, or account data appear in this document; all values are
placeholders or structural descriptions.*

This document is the T1 deliverable: it must be sufficient for someone else to
implement the `solde-connector-banque-postale` crate without any other source.
It describes authentication step by step, which steps require a real browser,
the one-time-password (OTP) triggers, session handling, data endpoints, the
mapping to the connector SDK data-transfer objects (DTOs), and the known
limits.

Related tasks: T2 (anonymized fixtures) illustrates the payloads described
here; T5 (the connector crate) implements them. Points the implementer must
still confirm against live pages or T2 fixtures are marked **[to confirm]**.

## 0. Overview

- **Base origin (documents):** `https://voscomptesenligne.labanquepostale.fr`.
- **Technology:** server-rendered XHTML pages (`*.ea` endpoints). There is no
  account or transaction JSON API.
- **Sign-in:** customer identifier + a six-position virtual keypad, then —
  on an untrusted device — approval of a push notification in the bank's
  mobile app. There is no observed SMS second-factor path.
- **Coverage advantage:** the web client exposes regulated savings products
  (Livret A, LDDS, LEP, …) that the PSD2 aggregation interfaces do not.
- **Money:** euro only. Amount cells are French-formatted (narrow no-break
  spaces as thousand separators, comma decimals, `€` or `EUR` marker).

## 1. Session bootstrap (entry point)

1. `GET /voscomptes/canalXHTML/identif.ea?origin=particuliers`.
   - This entry point sets the WAF/SSO cookies and redirects to the login
     form. It is the **only** supported entry: requesting the login form
     directly on a fresh client answers `403` and redirects to a generic
     message page. That entry-point `403` is an **upstream/WAF condition**,
     never an `AuthFailed` (see § 11).
   - Follow redirects. Expect `200` with a page containing the login form
     (marker: `formAccesCompte`). Anything else is an upstream outage or a
     format change (see § 11).
   - Redirect-following here describes the **browser** path. The SDK
     `HttpClient` never follows redirects: for any step done over plain HTTP
     the connector handles each `Location` hop itself and caps the chain
     (see § 13).

## 2. Login form

The form carries:

- **Hidden fields** (forward them unchanged with the auth POST): `urlbackend`,
  `origin`, `cv`, `cvvs`, `iscdName`, `cltName`.
- **Identifier field** (`username`): the customer number. The form markup
  declares `maxlength="10"` (client-side only); the server-side limit was not
  probed — forward the identifier as given, do not truncate or validate its
  length **[to confirm]**.
- **Virtual keypad**: ten `<button type="button">` digit labels (`0`–`9`) inside a container marked
  `data-tb-cvd-id="password"`, in a **per-page-load shuffled order**. The
  container is mounted **hidden** with the login form and only becomes visible
  once the identifier step is submitted (`#btnContinuer button`, measured live
  11 Dec 2026); a hidden button's `innerText` is empty, so only a visible keypad
  can be read or clicked. The grid leaves empty cells (a placeholder sits
  between the ninth digit and `0`) and may carry a control button, so a
  position is the n-th *digit among the buttons*, never the n-th DOM child. The
  bank's own script writes the **clicked DOM positions**
  (not the digits) into the `password` field; the server maps positions back
  to digits with the per-load keypad.
- **Anti-fraud fingerprint**: page scripts set a device fingerprint field
  (`iscdName`). A plain HTTP client cannot reproduce it (see § 5).

The keypad model: the six-digit code is **not stored**. The connector shows the
owner the keypad the page currently sends (a typed `Keypad` challenge: the ten
labels and the column count) and receives the **clicked positions** back. The
connector then clicks those positions in the browser page, whose own script
writes them into `password` and submits the form. A control button among the
keys (the live page has one, 11 Dec 2026) is skipped, and each digit is clicked
where it sits. Neither the digits nor the
positions are logged, echoed or persisted; only the cookie session is kept.
Labels and positions together reveal the code, so both are sensitive.

## 3. Authentication POST

- **Target:** the form's `action` attribute (observed:
  `/wsost/OstBrokerWeb/auth`). Never hard-code it; parse it from the form.
- **Method:** `POST`, form-encoded, with `Origin` = bank origin, `Referer` =
  the login form URL, and `Sec-Fetch-*` navigation headers.
- **Fields:** all hidden fields from § 2, plus `username` = customer
  identifier, `password` = the clicked positions concatenated as decimal
  digits (e.g. positions `[4, 0, 9, 2, 7, 1]` → `"409271"`), and
  `cltName = "1"` (the anti-fraud script sets it on a browser session; the
  form's initial `0` is not accepted).
- **Response classification** (do not follow redirects automatically —
  classify on the `Location` first):
  - `301/302/303/307/308` with `Location` containing `loginform` **and**
    (`cu=` or `TAM_OP=`) → **challenge path** (§ 4).
  - `301/302/303/307/308` with `Location` containing `identif.ea` →
    **session ready** (trusted device, no second factor).
  - `401/403`, or `200` re-rendering the login form → **invalid credentials**.
  - `message.html` with `param=AuthentInfoAF` → **challenge path** (§ 4).
  - `message.html` with `param=0x132120c8` → **invalid credentials**.
  - `message.html` with any other `param` → upstream error (§ 11).
  - Anything else → upstream error or format change (§ 11).
- **No login step is ever retried**: a wrong password can lock the bank
  account. Surface the failure, never replay the POST.
- **Push guarantee.** In the observed flow the auth POST itself **never**
  sends a push notification or SMS, on any device: the push goes out only on
  the Continuer click (§ 4). A re-login therefore sends exactly: one entry
  `GET`, the login-form `GET`(s), and one auth `POST` — none of which is a
  trigger. On a trusted device that POST returns a session with no second
  factor, which makes an OTP-free unattended re-login technically possible;
  the SDK currently forbids credentials in `Unattended` mode, so enabling it
  is a **maintainer decision** (opt-in capability). The absolute form of this
  guarantee (no push from the POST on an untrusted device either) is
  **[to confirm]** by a live measurement in T2: re-login on a trusted device
  and watch for any push; re-login on an untrusted device, stop before
  Continuer, and verify nothing arrives.

## 4. Strong customer authentication (mobile approval)

On an untrusted device the bank shows a *« Pour plus de sécurité »* notice page
(`message.html`, parameter `AuthentInfoAF`):

1. Click its **Continuer** control (a script-rendered button, observed with
   id `back-link`; fall back to the page's `url_retour` value, resolved
   against the bank origin only).
   **This click is what sends the push notification to the phone.** Without
   it the bank waits forever and no push arrives.
2. The bank navigates to the waiting page (`cu=attenteAF`), which carries two
   script variables: a base (`PPH`) and a polling path (`URL_AF_POLLING`).
3. Wait for approval, up to ~150 s, using one of two variants:
   - **Variant A — browser URL watch (live-validated).** Poll the page URL
     every ~2 s: a synthesis URL means **approved**; a `message.html` URL
     means **refused/failed**; anything else keeps waiting until the
     deadline, then **timeout**.
   - **Variant B — HTTP polling of the polling URL (not live-validated,
     [to confirm]).** `GET` the `PPH + URL_AF_POLLING` URL every ~3 s:
     `301/302/303/307/308` → follow once; a session home page means
     **approved**. `401/403` → the wait expired or the user declined
     (**timeout** — the bank gives no explicit decline signal); `404` → format
     change. Other `4xx` → fail. `200/204/429`
     and `5xx` → keep waiting until the deadline, then **timeout**.
4. A **timeout** ends the attempt; the user starts a new login. The bank
   exposes no explicit "user declined" signal: an approval that never comes
   and an explicit refusal look identical, so both map to `ChallengeTimeout`
   (a `ChallengeCancelled` is only produced by the app itself, e.g. the user
   closing the modal). A trusted device skips this entire section and lands
   on the session home page directly.

## 5. What requires a real browser, and why

| Step | Browser needed | Why |
|---|---|---|
| Entry (`identif.ea`) → login form | Yes, in practice | Anti-fraud scripts and cookie/SSO chain; fragile over plain HTTP |
| Keypad: read labels, click positions, submit | **Yes** | The bank's script writes positions into `password` and the fingerprint (`iscdName`) is set by scripts a plain client cannot run |
| Notice → Continuer → waiting page | **Yes** | Script-rendered control; the click triggers the push server-side |
| Waiting for mobile approval | Variant A (§ 4): yes (URL watch). Variant B: no | Variant B is pure polling of a URL; replayable over HTTP |
| Account/statement reads | Usually no | Read over HTTP first; a page the bank fills with script is rendered in the session's kept browser |

Rule for the connector (see also `writing-a-connector.md`): open a browser
session for the login, keep the cookie jar, and read data pages over HTTP
first. When the bank serves a script-filled shell instead of the page, the
connector renders that page in the **same logged-in browser**, whose helper
handle travels sealed in the session blob; the helper closes the browser after
ten idle minutes. No data page is ever fetched through a browser that is not
the logged-in session.

**What the connector implements.** The login runs in the browser helper: it
opens the entry point, fills the identifier, asks the owner to tap the code on
the keypad the page currently shows (only the clicked positions travel back),
lets the page's own script build the submit, clicks the security notice when the
bank shows one, and waits for the mobile approval. The cookie jar leaves the
browser, and so does the helper's handle on it, sealed in the session blob: the
data reads use plain HTTP first (§ 8) and render the page in that browser only
when it carries no account card or no operations table. There is no plain-HTTP
login path in the connector.

## 6. OTP / push triggers

- The **only** trigger is the Continuer click in § 4, which sends **one**
  mobile-app push notification. No SMS path was observed.
- No data endpoint sends any notification.
- Consequences for the connector: in `Unattended` mode the connector must
  never reach § 3's POST with fresh credentials nor § 4's click; it reuses a
  saved session or returns `ScaRequired` without sending anything. Login and
  challenge flows run exclusively in `Interactive` mode, started by the
  connection owner.

## 7. Session

- **Form:** the cookie jar of the login (name/value/domain/path per cookie).
  No bearer token was observed.
- **Lifetime:** short and idle-based (observed: an immediate reuse works; a
  reuse minutes later is refused). Implementations must probe, not assume:
  report a conservative validity window (~600 s) and treat any data read that
  lands back on the login form as `SessionExpired`.
- **Reuse check:** `GET` a synthesis page (§ 8) without following redirects;
  a redirect to the login form or to `/auth/`, a page containing the login
  form, or the login app's own shell means the session is dead.
- **Reads are idempotent:** one transient failure (`502`-class or transport
  error) on a data read may be retried **once** with the same cookie jar. A
  login step is never retried (§ 3).
- **Consequence for scheduled syncs:** sessions die after a few idle minutes,
  so a scheduled sync will in practice always find an expired session. LBP
  automatic sync therefore depends on the re-login question (§ 3, maintainer
  decision). T2 should measure the actual lifetime: reuse the same session
  after 5, 15 and 60 minutes and record when the probe starts failing.
- **Device trust is not isolated.** The reference implementation replays the
  whole cookie jar and never identified which cookies (or storage entries)
  carry the "trusted device" state, nor how long it lasts. Trust appears to
  be server-side, keyed off the jar plus the anti-fraud fingerprint — but
  that is **[to confirm]** by diffing the jars of a trusted vs. untrusted
  login in T2. Consequence: the browser-helper contract (fresh, disposable
  profile per session, no cookie injection) would never be trusted and every
  login would push; extending the helper protocol (e.g. initial cookies at
  session creation, persisted encrypted in the Solde session) is a
  **maintainer-side** change.

## 8. Data endpoints

All `GET` on the bank origin, plain HTTP with the session cookies:

| Page | Path | Parameters |
|---|---|---|
| Checking synthesis | `/voscomptes/canalXHTML/comptesCommun/synthese_ccp/afficheSyntheseCCP-synthese_ccp.ea` | none |
| Savings synthesis | `/voscomptes/canalXHTML/comptesCommun/synthese_ep/afficheSyntheseEP-synthese_ep.ea` | none |
| Checking statement | `/voscomptes/canalXHTML/CCP/releves_ccp/init-releve_ccp.ea` | `compte.numero`, `typeRecherche` |
| Savings statement | `/voscomptes/canalXHTML/CNE/releveCNE/init-releve_cne.ea` | `compte.numero`, `typeRecherche` |
| Savings statement (fallback) | `/voscomptes/canalXHTML/CNE/releveCNE/frame-releve_cne.ea` | same; used when the previous answers `404` |

- `compte.numero` is a **per-session UUID** taken from the account card link
  (§ 9); it changes at every login and must never be used as an account
  identity.
- The card link is **not** the operations page: a checking card links to the
  account menu (`…/CCP/releves_ccp/menuReleve-releve_ccp.ea`) and a savings
  card to the `frame` fallback (`…/CNE/releveCNE/frame-releve_cne.ea`)
  (measured live, 11 Dec 2026). The checking menu carries no
  `#mouvementsTable`; the savings `frame` is the § 8 `404` retry, not the
  first read. Only `compte.numero` and `typeRecherche` are reused, to rebuild
  the `init` page of the right family.
- `typeRecherche` is the search type the account's statement link carries
  (`"5"` on the checking card, `"15"` on the savings cards, observed live on
  11 Dec 2026). It is forwarded unchanged to the rebuilt `init` page; the
  product family comes from the link's path, never from this value.
- History depth: the reference implementation's captures report roughly 90
  days of operations on a checking statement page **[to confirm per product
  in T2]**.

## 9. Accounts

- **Card marker:** each account renders as
  `<div class="account-resume2020 …">` containing an `<h3 class="title">`
  with a link, a `<span class="pseudo-h3">` product label, the displayed
  account number (`N° …`), a `<p class="amount-euro">` balance cell (French
  format with `€`; strip any screen-reader-only prefix first), and a
  statement link carrying `compte.numero` (36-character UUID) +
  `typeRecherche`.
- **Product mapping** (label, case/accent-insensitive → SDK `AccountKind`;
  the SDK has no product sub-kinds, so the subtype lives in `name`):

  | Label | `kind` | `name` keeps |
  |---|---|---|
  | Compte Bancaire | `Checking` | product label |
  | Livret A | `Savings` | `Livret A` |
  | LDDS / Livret de Développement Durable | `Savings` | label as shown |
  | Livret d'Épargne Populaire / LEP | `Savings` | label as shown |
  | Compte sur Livret | `Savings` | label as shown |
  | Livret Jeune | `Savings` | label as shown |
  | PEL / Plan d'Épargne Logement | `Savings` | label as shown |
  | CEL / Compte Épargne Logement | `Savings` | label as shown |

- **Stable identity:** the bank's **displayed account number**, normalized
  (whitespace removed), is used as-is as `remote_id` (e.g. `N° 000 00000001`
  → `00000000001`; the live page writes `N° 1234567Z890`, with a letter key,
  → `1234567Z890`). The number is **alphanumeric**: a digits-only rule refuses
  the live value. No hash: a hash of an ~11-digit number is trivially
  reversible, so it would add a second hash scheme (the SDK uses SHA-256)
  for no privacy benefit. The number is stored in Solde's encrypted-at-rest
  database and must never appear in logs or in `Broken { detail }`. A
  truncated or over-long value is `Broken`, never shortened. The session UUID
  is kept only, with `typeRecherche`, to rebuild the statement request of the
  current session (§ 8); both are validated before they are put in a URL, the
  UUID as letters, digits and dashes up to 64 characters (the live one is 36)
  and `typeRecherche` as one to four digits.
- **Coverage:** this protocol covers checking accounts and the regulated
  savings products in § 9's table. Life insurance (assurance-vie), loans and
  cards are **explicitly out of scope for V1**: none were observed on the
  synthesis or statement pages described here.
- **No IBAN field was identified** on the parsed synthesis cards; the
  connector reports no IBAN rather than a guessed one **[to confirm: if a
  live page ever shows one, map it to `iban`]**.
- **Fail-closed parsing:** a page with zero recognizable cards is **not** an
  empty account list (it may be a maintenance or error page) — including when
  both synthesis pages are cardless. A profile with genuinely no accounts is
  therefore not representable today and fails as a format change; flag it in
  T2 if such a profile exists. An unrecognized product label on an otherwise
  valid card is a format change, never a skipped account. A snapshot missing
  an account must never read as « that account is closed at zero ».

## 10. Transactions

- **Table marker:** `<table id="mouvementsTable">`; each row is
  `<tr class="row btn-full-lightbox">` with: a date cell
  (`<span class="sorted-value">`, `DD/MM/YYYY`, booking date), a label cell
  (`td.col-libelle`), a machine-formatted amount cell
  (`td.col-montant-brut`, dot decimals, no currency), and a visible amount
  cell (`td.col-montant`, French format with the currency marker). All four
  cells are required; a row missing one is a format change.
- **Currency:** the visible cell must carry one explicit euro marker (`€` or
  the word `EUR`, immediately before or after the number); a second marker, a
  marker inside the digits, or any other letter or currency symbol fails closed
  — never default to EUR, never stitch an amount back together. The bank may
  write a negative amount with a typographic minus (`&minus;`, U+2212): it is
  the sign of the amount, not an unreadable cell, exactly as the reference
  implementation treats it. Only one sign, at the start of the number, is
  accepted.
- **Identity:** rows carry no bank id, and the label is **not** an identity: the
  bank rewrites one in place (`VIREMENT POUR M. …` becomes `VIREMENT DEBIT`),
  which booked the same operation twice. The connector therefore keys each row
  on the booking date, the signed amount and the currency only
  (`lbp1:` + SHA-256, 32 hex characters), with an occurrence index for rows
  that share that key (genuinely identical operations on one day), numbered in
  the order the bank returned them over **complete booking days**. Keep that
  order stable: a newly arrived identical row returned before older twins
  shifts their indices. Legitimate twins keep distinct ids and must both be
  preserved. A date or amount change is a new operation, not a relabelled one;
  without a bank id there is no way to tell. The flip side is accepted: two
  different operations of the same amount on one day are twins by construction,
  so a row the bank inserts later into an already-complete day can take
  another's rank — never duplicating a relabelled row is worth that.
- **No pending/booked distinction** was observed on the statement pages: every
  listed row is treated as booked. If the bank ever introduces a pending
  marker, it must be mapped to the SDK `Pending`/`Booked` status then — not
  guessed now. T5 therefore does **not** read `data-status="pending"`; the
  `pending-day1`/`pending-day2` overlays stay unused until the marker is
  observed live.
- **Empty history:** only an explicit « no operations » message (e.g.
  *aucune opération / aucun mouvement / pas d'opération*) reads as an empty
  list; a missing table without that message is a format change.

## 11. Error taxonomy (connector mapping)

| Bank behavior | Connector error |
|---|---|
| `403` on the entry point (§ 1), or any WAF/SSO block before credentials are sent | `Network` (upstream blocked; never `AuthFailed` — the credentials were not judged) |
| Wrong identifier or keypad positions: auth POST answers `401/403`, or `200` re-rendering the login form, or `message.html?param=0x132120c8` | `AuthFailed` |
| `message.html` with any `param` other than `AuthentInfoAF` and `0x132120c8` | `ChallengeTimeout` (the attempt is over; a retry would submit the code again) |
| Session probe redirected to login | `SessionExpired` |
| Challenge required but mode is `Unattended` | `ScaRequired` (send nothing) |
| Approval wait expires, or the bank reports a refusal (`message.html`) | `ChallengeTimeout` (the bank gives no explicit decline signal; see § 4) |
| User dismisses the challenge UI in the app | `ChallengeCancelled` (app-side only) |
| Unrecognized markup, unknown product label, cardless synthesis page | `Broken { detail }` (no personal data in `detail`) |
| Upstream `5xx`, transport failure, transient read failure after retry | `Network` |
| Rate-limit response, if ever observed with a delay hint | `RateLimited { retry_after }` |

## 12. Mapping to the SDK DTOs

- `RemoteAccount`: `remote_id` = normalized displayed number (§ 9); `kind`
  from § 9 table (subtype in `name`); `iban` = none; `currency` = `EUR`;
  `balance_minor` = parsed balance converted to minor units.
- `RemoteTransaction`: `remote_id` = the connector's own `lbp1:` key over the
  booking date, amount and currency, with its occurrence index (§ 10; the label
  is not part of it); `booking_date` = row date; `value_date`
  = none observed; `amount_minor` + `currency`; `label` = raw row text
  (untrusted); `status` = `Booked` (§ 10).
- `positions()`: unsupported — the bank exposes no investment positions on
  these pages (return `Unsupported`).
- Login challenges: the shuffled keypad maps to `Challenge::Keypad` (the keys
  and column count; the answer is the six clicked positions), and the mobile
  approval to `Challenge::AppValidation`. In `Unattended` mode every challenge
  resolves to « not allowed ».

## 13. Known limits

- **Rate limiting:** no documented quota; aggressive polling was never
  tested — keep the § 4 cadence and one read retry only.
- **Maintenance:** the bank serves generic pages outside the card/table
  markers during maintenance windows; parsers must fail closed (§ 9, § 10).
- **Redirects:** cap redirect chains (a handful of hops); a longer chain is
  a loop or a hijack, never a login.
- **Navigation safety:** document navigations stay on bank-owned origins;
  page subresources (scripts, styles, images) — and anti-fraud subframe
  documents — may come from a small set of pinned CDN hosts that the bank
  rotates without notice: pin exact hosts, learn further hosts only from
  pages the bank itself served (attempt-scoped, capped), never wildcard.
  Note the trade-off learned live: the bank's anti-fraud posts its
  fingerprint to the live distribution (observed as XHR to a numeric path),
  so blocking egress to unknown hosts breaks the login itself — the guards
  prevent the worse channels (top-level navigations off-origin, cookie-jar
  replay, websockets, off-suffix or malformed hosts) instead. Reject
  anything else before sending.
- **Terms of use:** automated access may conflict with the bank's terms; the
  user runs the connector on their own machine at their own risk, as stated
  in the project README.

## 14. Implementation notes (T5)

What `crates/connectors/banque-postale` actually does, where it had to choose:

- **Login transport.** The login runs in the browser helper, which the sync
  engine hands to the connector through `ConnectorEnv`. Without a helper the
  login fails with a clear error; it never falls back to a plain-HTTP login.
  Data pages keep using the SDK `HttpClient` with the browser's cookie jar.
- **Host policy.** The session declares `labanquepostale.fr` as its only
  document host, the bank plus `advanced-web-analytics.com` (the analytics
  frame its anti-fraud ships, where the mobile approval was observed) as
  resource hosts, and `*.cloudfront.net` as a rotating CDN capped at three
  first-sight admissions per session. Any other page, resource or redirect hop
  is stopped before it leaves the helper (§ 5).
- **Identifier and keypad.** The browser opens `identif.ea` and fills the
  customer identifier. The live page (11 Dec 2026) mounts the keypad **hidden**
  behind that step: a hidden button has no readable label (`innerText` is
  empty) and cannot be clicked, so the connector clicks the identifier step's
  `#btnContinuer button` when it is visible and then waits for a **visible**
  keypad. It reads the keypad's buttons in document order: the ten labels in one
  batch, or button by button when one of them is not a digit (the grid carries a
  control button). Only digit labels become keys; the challenge carries them in
  order, the six clicked positions index that list, and each click addresses the
  button the digit actually sits in (`>> nth=`). The page's own script writes
  those positions into its `password` field; the connector never sends digits
  and never stores them.
- **Keypad integrity.** Ten distinct single-digit labels or `Broken`; six
  positions in `0..=9` or `Broken`. A changed order between two reads is caught
  by the page's own submit, not guessed.
- **Submit and classification.** `#btnConfirmer` submits once, never retried.
  The connector then polls the page: leaving `/auth/` **with** a session marker
  (`Se déconnecter` or `Mon profil`) is success, as is a legacy synthesis URL
  (matched on its path: a login route may name a synthesis in its query); a
  page that left the app without a marker is not a session yet. A re-rendered
  `formAccesCompte` is `AuthFailed`, the bank's
  `message` pages are classified on their code (`0x132120c8` is
  `AuthFailed`, any other refusal ends the attempt as `ChallengeTimeout`), and
  an unsupported strong-auth screen (SMS, Certicode Plus, a new keypad) is
  `Broken`.
- **Approval.** The security notice is checked **before** the approval screen:
  its `Continuer` is the only push trigger. The connector clicks it once (the
  SPA's notice button, or the old page's `#back-link`) and then waits for the
  same session proof while raising `AppValidation`. The bank stays the authority;
  a message page during the wait is `ChallengeTimeout`, and a login that never
  reaches the client area is `ChallengeTimeout` too — never a `Network` failure
  the engine would retry with another keypad. Once the keypad answer is
  submitted, **no** failure is retryable: a helper timeout there becomes
  `ChallengeTimeout`, because a retry would submit the code again and may send a
  new push.
- **Session.** The blob is the cookie jar and nothing else, each cookie with
  its name, value, domain and path (`{"cookies":[{"name","value","domain","path"}]}`);
  a request carries only the cookies whose domain and path cover it. No
  `valid_until` is announced: the bank states no expiry, and a made-up date
  would surface as a renewal notice for a consent that does not exist. A saved
  jar is probed with the checking synthesis page before use; a redirect to the
  login form or to the login app, a page that renders the form, or the login
  app's own shell is `SessionExpired`. Unattended mode stops there with
  `ScaRequired` and never opens the bank's page.
- **Rendered probe.** The connector keeps the login browser open: the bank
  fills its account pages with script, so a page with no card is rendered in
  that browser and the DOM is parsed. The session blob carries the helper's
  handle on that browser (an opaque capability, sealed with the blob), so the
  reads can render the pages; the helper closes it once idle (ten minutes), and
  a later sync re-logs in. A render that fails is logged (`browser render
  failed`, with the failure kind and the page's final path) and its error is
  reported as itself: an expired wait is a `Network` failure the engine
  retries, while a page that moved under the connector stays `Broken` — it is
  never turned into a shell's parsing error.
- **Reads.** The server-rendered page is read first over HTTP; when it carries
  no account card (the bank fills its pages with script), the same URL is
  rendered in the login browser and that DOM is parsed. One idempotent retry on
  a `502`-class status or a transport error, never on a login step. `404` is
  reported apart so the savings `init` endpoint can fall back to its `frame`
  page; any other `4xx` is `Broken`.
- **Accounts.** Both synthesis pages are read (HTTP, else rendered); a cardless
  page, an unknown product label, a missing balance or two cards sharing a
  number is `Broken`. The displayed number is the `remote_id` (whitespace
  removed). The card's statement link is a menu (checking) or a `frame`
  (savings) page; its `compte.numero` and `typeRecherche` are rebuilt into the
  matching `init` page and stay in memory for the sync only.
- **Transactions.** Every row needs its date, label and both amount cells; the
  visible (French) and dot-decimal amounts must agree, and the euro
  marker is mandatory (one marker, before or after the number; the typographic
  minus is accepted). A statement page with no table is rendered in the browser
  before the savings `frame` is tried. Rows carry no id: the connector keys them
  on the date, amount and currency (§ 10), and the window (`since`) is applied
  **after** the numbering so the twins of the boundary day keep their rank.
  Pagination follows a `page=` link that carries the same `compte.numero` and
  `typeRecherche` on a page that renders operations (`init`, or the savings
  `frame`, so a `frame` fallback still links its `init` successor), strictly
  increasing, at most ten pages; a link naming another account is never
  followed, and a page that still follows the tenth is a `Broken` snapshot
  rather than a silently truncated one.
- **Diagnostics.** Every read names its step at `info`, so a failed sync says
  where it stopped: `saved session accepted`/`unusable`, `starting an
  interactive login`, `synthesis read` (endpoint constant, `http`/`browser`
  source, byte and card counts), `reading a statement` (the sync's n-th
  statement read, its family), `statement page read` (page, source, row count)
  and `statement read complete` (pages, rows, and `truncated` when the page cap
  cut a page that exists). A rejected page adds `synthesis page rejected` and
  its shape (class counts, masked link paths) at `debug`; a failed render adds
  `browser render failed` with its kind and the page's final path. No query
  string, session UUID, account number, label or amount is ever logged.
- **Scope.** Checking accounts and the regulated savings products of § 9. Cards
  and loans, which the bank also shows, are not imported yet: an unknown
  product on a synthesis page is `Broken`, never a skipped account.
