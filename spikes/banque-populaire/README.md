# Banque Populaire spike (issue #35)

Throwaway probe for the go/no-go questions of the Banque Populaire feasibility
study. It is **not** a connector: nothing here is shipped, `spikes/` is excluded
from the workspace (root `Cargo.toml`), so CI never builds it and `cargo build
--workspace` never sees it.

The deliverable of the spike is the report:
[`docs/spikes/S2-banque-populaire.md`](../../docs/spikes/S2-banque-populaire.md).

## What it answers

| Question | Command | Report section |
|---|---|---|
| Identifier + virtual keypad login over plain HTTP, on the new IAG (ForgeRock) stack | `login` | § 2.1 |
| Sécur'Pass as an app validation the SDK can carry (`Challenge::AppValidation` + polling) | `login` | § 2.2 |
| Accounts (synthesis: families, PFM ids, cards, amounts) | `probe` | § 4 |
| Transactions: page size, depth, total count, fields, codes, amount parsing | `probe [--deep]` | § 4 |
| Is the saved session usable without any credential (idle / absolute expiry)? | `reuse` | § 2.3 |
| Password-only re-login on the trusted device, and does the server announce an SCA **before** the password is sent? | `relogin` | § 2.4 |
| Are keypad images stable per digit across sessions? | `login`, `relogin` (hashes) | § 2.4 |
| Token lifetime, refresh token, `amr` of the id_token | every command that mints a token | § 2.3 |

## Before the first run

This drives **your own** Banque Populaire account through the bank's web
login, without the browser:

- `login` can push a Sécur'Pass notification to your phone; you validate it
  yourself, the probe only waits;
- typing the wrong keypad positions counts as a failed password: the probe
  stops at the first refusal instead of retrying, but
  three failures in a row lock online access — type carefully;
- the bank may consider unusual traffic suspicious. Run it by hand, a few times,
  as the spike plan says; never in a loop;
- the protocol facts it implements were observed on 2026-12-01 (see
  *Provenance*). They are not contractual: when the bank changes something, the
  probe fails with a status and a step name, it does not guess.

The probe never asks for your password. It saves the 10 keypad images the bank
sends and asks for the **positions** of your digits on those images: it never
learns a digit, and positions are not stored.

## Run it

```sh
cd spikes/banque-populaire

# 1. Full login. Identifier, keypad positions, Sécur'Pass if the bank asks.
export BP_LOGIN='your identifier'   # or leave unset: the probe asks, without echo
export BP_CDETAB=10207              # your regional bank code (public, in the bank's URLs)
cargo run -- login

# 2. Measure accounts and transactions (from the saved session, no credential).
cargo run -- probe                  # 4 pages of 50 rows per account
cargo run -- probe --deep           # until the bank runs out of rows

# 3. Later: is the session still usable without any credential?
cargo run -- reuse                  # e.g. after 5 min, 15 min, 1 h, 5 h

# 4. Later still (hours, days): password-only login on the same device.
cargo run -- relogin                # stops BEFORE the password if more than a password is announced
```

PowerShell:

```powershell
cd spikes\banque-populaire
$env:BP_LOGIN = 'your identifier'
$env:BP_CDETAB = '10207'
cargo run -- login
cargo run -- probe --deep
cargo run -- reuse
cargo run -- relogin
```

`BP_LOGIN` in an environment variable lands in your shell history
(PowerShell keeps every command line in `ConsoleHost_history.txt`). Leaving it
unset makes `login` and `relogin` ask for it without echo; `probe` and `reuse`
then send an empty login hint to the silent `sso` transaction.

Optional settings: `BP_STATE_DIR` (default `.state`), `BP_TYP_SRV` (`part`),
`BP_BRAND` (`BP`), `BP_CONTINUE_URL` (the customer area, used as the as-ext
`redirect_uri`; it is never loaded), `BP_PFM_PATH`
(`/bapi/pfm/user/v1.1/transactions`). They exist because those values were read
from the bank's JS rather than observed on the wire: if a step fails, they are
the first knobs to try.

`login --new-device` forgets the saved device id (`termId`) and starts as a new
device, which is how to measure "first login on a device" again.

## What each command does

- **`login`**: reads the public SPA configuration, gets an anonymous token,
  calls identification routing and the IdP check (stops unless the IdP is
  `IAG`), opens an IAG transaction (`authorize/generate`, then the JWE
  authorize URL, redirects followed one by one), starts the ForgeRock
  `authent` tree, writes the keypad, asks for positions, sends the password.
  If a Sécur'Pass comes next it asks you to validate it in the app
  (`Challenge::AppValidation`) and polls the tree at the interval the bank
  announces. Then it walks the `successUrl` form_post page, swaps the code for
  the IAG `id_token`, gets an as-ext code with that `id_token_hint` (PKCE), the
  as-ext access token, and sends `PUT lastConnect` with `X-Id-Terminal:
  termId`.
- **`probe`**: mints a token **silently** (unattended `LoginContext`, `sso`
  tree, session cookie only), reads the synthesis, then pages the PFM
  transactions of every contract that has a `contractPfmId` (50 rows per page,
  `skip` in rows). A `401` mid-paging mints one new token from the session
  (the token lives about 269 s).
- **`reuse`**: `getSessionInfo` on IAG (idle and absolute expiry, as reported),
  then the same silent mint. If the `sso` tree answers with factors instead of
  a session, it prints what was asked and answers nothing.
- **`relogin`**: the same as `login`, on the saved device id and cookies, with
  a **safety stop**: if the first step announces anything but a single
  `PASSWORD` factor — another factor, a polling validation, an SCA-like phase,
  a filled notification context, an unknown callback — the password is **not**
  sent and the probe prints what was announced. If a Sécur'Pass only appears
  *after* the password, it stops there too, does not wait for it, and says so:
  that answers "can an unattended run abort before a push?" with a no.

## SDK contract

It uses the real `solde-connector-sdk` on purpose: `HttpClient`,
`LoginContext::interactive` for `login` / `relogin`,
`LoginContext::unattended()` for the silent mint of `probe` / `reuse`,
`HttpRequest::triggers_sca()` on the two requests that can push a notification
(the first `authenticate` call and the password submit), and
`Challenge::AppValidation` for the Sécur'Pass. An unattended context refuses
the SCA-marked requests before anything is sent.

The keypad positions are the one part outside the SDK: they stand in for the
digit-to-key mapping a real connector would have to do from the images (see
the hashes below).

## HTTP rules

- **Allow-list**: every request and every redirect target must be
  `https://banquepopulaire.fr` or `https://*.banquepopulaire.fr`; anything else
  stops the probe.
- **Redirects** are never followed blindly: each `3xx` is read, checked and
  followed by hand, and the as-ext callback (the customer area URL carrying the
  code) is never loaded.
- **Cookie jar**: the SDK has none by design, so the probe keeps one
  (`src/session.rs`): domain and path matching, `Max-Age` / `Expires`,
  host-only cookies, no cookie accepted for a foreign domain.

## What is stored, and where

`.state/` (or `BP_STATE_DIR`), gitignored (`spikes/**/.state/`):

- `session.json` (`0600` on Unix): the cookie jar, the device id (`termId`) and
  the login time. **No** identifier, password, keypad position or token. The
  IAG session cookie in it opens the account for up to 4 hours: it is a
  credential bundle;
- `keypad/key-1.png` … `key-10.png` (`0600`, directory `0700`): the last keypad
  the bank sent, for your eyes only.

On Windows these inherit your profile's ACLs. Delete everything when the spike
is over:

```sh
rm -rf spikes/banque-populaire/.state                   # Linux / macOS
Remove-Item -Recurse -Force spikes\banque-populaire\.state   # PowerShell
```

and log out from the bank's web app if you want the session gone server-side.
Nothing else is written: no fixture, no raw payload, no log file.

## What it prints

A redacted transcript (step, status, shape of the answer) and Markdown blocks
meant to be pasted verbatim into § 4 of the report: counts, field **names**,
family/type codes, protocol codes (`status=AC`, `PASSWORD`, `urn:bpce:amr:…`),
durations, date **spans** in days, cookie names with their lifetime, keypad
image SHA-256 hashes, and for amounts only whether every row parsed into
integer minor units. Never an amount, a label, an IBAN, an id, a name, a cookie
value, a token or a date. Free text is replaced by `(withheld)` unless it
looks like a protocol code. Read the output once before pasting it anyway.

Amounts are JSON numbers written with decimals (`N.00`). The probe enables
`serde_json`'s `arbitrary_precision`, so each number keeps the exact text the
bank sent and is parsed by the SDK's `Currency::parse_minor`, never through an
`f64`.

## Provenance

| Tag | Source | Used for |
|---|---|---|
| [live] | measurements in a browser on the maintainer's account, 2026-12-01 (facts only, no values) | hosts, the IAG / as-ext / rs-ext split, token lifetime 269 s, no refresh token, 10 min idle / 4 h session, `getSessionInfo`, synthesis and PFM endpoints and query, `skip` paging, `X-Total-Count`, row fields, `lastConnect`, password-only re-login after one Sécur'Pass |
| [bank-js] | the bank's public login SPA, served without login under `https://www.icgauth.banquepopulaire.fr/se-connecter/` (read 2026-12-01) | the facts below |
| [woob] | Woob `modules/banquepopulaire` (LGPL), protocol reading only | the `termId` / `X-Id-Terminal` idea (old flow) |
| [picsou] | picsou-finance `services/*-auth/README.md` (Apache-2.0 + Commons Clause), protocol reading only | the data endpoints of the old flow, cross-checked |

No code was copied from Woob or picsou; neither describes the IAG stack.

[bank-js] facts:

- the SPA's settings come from `assets/xld-keys.json` (public): anonymous
  token URL and client id, rs-ano / as-ext / rs-ext URLs, `IAG_BASE_URL`
  (`https://{cdetab}-auth-iag…`), the JWE factory key and the as-ext client id
  used with an IAG `id_token_hint` (`RIA_IAG_CLIENT_ID`). The probe reads them
  at run time, so the repository holds none of them;
- anonymous token: `POST` form `grant_type=client_credentials&client_id=…&scope=`;
- identification routing body: `{characteristics: {bankId, iTEntityType:
  {code: "03", label: "BP"}, numberCode: "", subscribeTypeItems: [], userCode}}`
  with `X-CdEtab`; the answer's `characteristics.userCode` is the login the IAG
  tree expects;
- IdP check: `POST bapi/authenticationSetting/v1/idps/userCheck` with
  `{characteristics: {subscribeType: {code}, userId: {entityCode, id}}}`,
  answer `userCheck.characteristics.idpType`;
- `POST {iag}/authorize/generate/{key}` body: `code_challenge`,
  `context_metadata {bpce_bank_id, bpce_media: "web", bpce_request_metadata:
  {desc_key: {typ_tech: "out-band"}}, bpce_session_id, nonce, state}`,
  `enseigne`, `login`, `response_mode: "form_post"`, `typ_act` (`auth` /
  `sso`), `typ_srv`; answer `{client_id, authorize, authenticate_url}`;
- **`IDToken1` is the clicked keys' ids joined by one space** (the keypad
  component keeps `value.split(" ")`); 8 uuids + 7 spaces = 295 characters,
  which matches the [live] length;
- the `ConfirmationCallback` keeps the server's default value on submit; the
  SPA only changes it to cancel, fall back or ask for the audio keypad;
- factor types the SPA knows: `PASSWORD`, `PASSWORD_ENROLL`, `SECURPASS`,
  `SMS`, `CAP`, `CERTIFICATE`, `TLS_CLIENT_CERTIFICATE`; the factor is
  `factors[0].type` of the `MetadataCallback`;
- Sécur'Pass: the factor carries `asynchronousWaitingTime` (ms) and
  `requestTimeToLive` (s); the SPA re-posts `{authId, callbacks:
  [ConfirmationCallback]}` at that interval until the tree answers a session;
- end of the tree: `GET successUrl` returns a form_post page (`action`,
  `code`, `id_token`, `state`); the SPA swaps the code at
  `{iag}/am/oauth2/access_token` (`client_id` from generate, `redirect_uri` =
  the form action, the PKCE verifier), then builds the as-ext authorize URL
  with `id_token_hint`, its own PKCE, `client_id` = `RIA_IAG_CLIENT_ID`,
  `redirect_uri`, `state`, `nonce` and a `claims` object;
- `PUT {AUTH_RS_URL}/user/v1/user/lastConnect`, body `{}`, with `Authorization`
  and `X-Id-Terminal: termId`; `termId` is a random v4 UUID the SPA creates once
  in `localStorage`.

Still to confirm on the wire (the probe makes each one a visible step):
`typ_srv` and `enseigne` values, the exact PFM path prefix, the as-ext
`redirect_uri` the authorization server accepts, and whether the `sso` tree
needs a login hint. The SPA's `POST icgauth /gsu/sessions` (the customer-area
session bridge, which also carries `termId`) is **not** reproduced: the probe
does not need the customer area, and if device trust turns out to depend on it,
`relogin` will show it.

## Reproducibility

`spikes/**/Cargo.lock` is gitignored, so the probe's dependency versions are
**not pinned by the repository**: `cargo build` resolves them fresh. That is
deliberate for a throwaway probe. If it is ever promoted into a real connector,
it moves into the workspace, takes the workspace lockfile, and keeps only the
dependencies `crates/connectors/allowed-deps.toml` allows.

## Code map

| File | Role |
|---|---|
| `src/main.rs` | CLI: `login`, `probe`, `reuse`, `relogin` |
| `src/config.rs` | settings from the environment, identifier prompt |
| `src/client.rs` | SDK `HttpClient` + cookie jar + allow-list + explicit redirects |
| `src/login.rs` | the IAG flow: routing, generate, ForgeRock tree, Sécur'Pass polling, tokens, `lastConnect`, `getSessionInfo`, silent `sso` mint, the relogin safety stop |
| `src/protocol.rs` | pure protocol pieces: config file, callbacks, announced factors and SCA signals, keypad, `IDToken1`, form_post page, id_token claims, PKCE, UUID (with unit tests) |
| `src/data.rs` | synthesis and PFM page analysers, amount parsing into minor units (with unit tests) |
| `src/report.rs` | the Markdown blocks |
| `src/interaction.rs` | the terminal `Interaction` the web app will implement later |
| `src/session.rs` | cookie jar and its state file |
| `src/error.rs` | one error type |

## Checks

```sh
cd spikes/banque-populaire
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

No test touches the network, and every test uses obviously fake data: the
unit tests cover the callbacks, the safety-stop signals, `IDToken1`, the
form_post page, the id_token claims, PKCE, the cookie jar, the synthesis and
transaction analysers, amount parsing and the report rendering.
