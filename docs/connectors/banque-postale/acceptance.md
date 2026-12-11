# La Banque Postale connector: acceptance

Issue #57 is done when the offline checks pass **and** the owner has run the
connector against their own account. Until then the connector stays
`Experimental` and must not be described as validated.

The login runs in the browser helper (the bank's anti-fraud scripts set a
device fingerprint no plain HTTP client can reproduce): the owner taps the six
digits on the keypad the bank currently shows, only the clicked positions travel
back, and the page itself builds the submit. Data pages are then read over HTTP
with the resulting session, and rendered in that browser when the bank serves a
script-filled shell.

## AC1 — offline contract

Covered by `crates/connectors/banque-postale/tests/connector.rs` and the unit
tests of `src/html.rs`, `src/data.rs`, `src/protocol.rs` and `src/session.rs`,
against the replayed T2 fixtures (no network, fake data only):

- a full sync through a scripted browser: entry page, identifier, the bank's
  shuffled keypad, the clicked positions, then both synthesis pages, three
  accounts with their balances, and every statement page including the
  paginated one;
- the cards carry the live link shapes (a checking menu page, a savings `frame`
  page) and the connector rebuilds the matching `init` page from their
  `compte.numero` and `typeRecherche`: the checking menu is never read as a
  statement, and the savings `frame` only as the § 8 `404` fallback;
- a synthesis the scripts must fill is rendered in the browser; when that
  render fails, the failure keeps its own kind (a retryable `Network` for an
  expired wait, `Broken` otherwise) and is logged, never reclassified as a
  parsing error of the HTTP shell;
- the same fixtures give the same transaction ids across runs, and legitimate
  twins (two identical card payments the same day) keep distinct ids;
- an Unattended login with no saved session sends nothing and returns
  `ScaRequired`; with a dead saved session it stops after the session probe and
  never opens the bank's page;
- a trusted-device login raises only the keypad challenge; an untrusted one
  raises exactly one `AppValidation` after the notice click and closes when the
  bank reports the approval;
- a cancelled keypad challenge ends as `ChallengeCancelled`; a missing browser
  helper is a local setup gap (`Network`, retried and capped), asking nothing;
- the refusal and upstream-error `message` parameters map to `AuthFailed` and
  `ChallengeTimeout` as documented;
- a keypad that is not ten distinct digits, or an answer that is not six
  positions, is `Broken`;
- a dead session answered with a redirect or with a re-rendered login form is
  `SessionExpired`, never `Broken`;
- one transient `502` is retried exactly once, then reported as `Network`;
- the savings statement falls back to its `frame` page on `404`;
- an explicit "no operations" message reads as an empty list, while a cardless
  synthesis page or an unknown product is `Broken`, never an empty or partial
  snapshot;
- a `page=` link is followed only when it carries this account's coordinates
  and names an operations page, so a `frame` fallback keeps its `init`
  successor and another account's link is never followed;
- the session holds no credential, and no log line or error carries a canary;
  a rejected synthesis logs its shape (counts and class names) without an
  account number, and a full sync logs each read.

Also enforced by the repository's checks: `cargo xtask check-deps`,
`cargo xtask clippy-connectors`, `cargo xtask fixtures-scrub-check`,
`cargo xtask schema-parity`, `cargo xtask openapi --check` and `cargo vet`.

## AC2 — a real account

Run by hand through a Solde instance pointed at the account. Record only the
outcomes, never the data. The container recipe (rebuild, check the image lists
`banque-postale`, connect from the Banks page, follow the connector's requests)
is in [Trying an experimental direct connector](../self-hosting.md#trying-an-experimental-direct-connector).

- [ ] Login: the customer identifier, then the six digits tapped on the keypad
      the bank shows; the digits are never typed into a password field, and the
      positions never reach the logs or the session.
- [ ] The setup dialog stays open from the identifier to the end of the first
      sync: the keypad and the app approval are answered inside it, with no
      second dialog and no trip back to the Banks screen.
- [ ] The browser helper is running and configured (`SOLDE_BROWSER_HELPER_TOKEN`);
      its page loads the bank's anti-fraud scripts without a login refusal.
- [ ] An untrusted device shows exactly one `AppValidation` and the bank's push
      arrives once the challenge is raised (not before).
- [ ] The login counts as done only once the browser is out of the bank's login
      app and shows a session marker (or a legacy synthesis page); after the
      app approval, the same proof ends the wait.
- [ ] A saved session is reused until it expires (measured: a few idle
      minutes); a dead session surfaces as *action required*, never as an empty
      sync.
- [ ] Accounts: the checking account and every regulated savings product match
      the app, including the displayed numbers and negative balances.
- [ ] Transactions: amounts, dates and labels match the app on the checking and
      savings statements, including a second statement page.
- [ ] Identical operations on the same day are both kept, and a later sync does
      not duplicate them.
- [ ] No restart of the login on a scheduled sync.
- [ ] An unsupported strong-auth screen (SMS, Certicode Plus or a new keypad)
      would fail cleanly; record it if the bank shows one.

## AC3 — seven days of scheduled syncs

The measured session lifetime is short and idle-based (protocol § 7), so a
scheduled sync will almost always find it expired and stop as *action
required*. The criterion is therefore:

> Seven days of `Scheduled` syncs, during which each expired session stops as
> *action required* and is renewed by the owner (identifier, code, in-app
> approval), with **zero unsolicited push notifications** and **no login ever
> started by a background sync**.

- [ ] Seven consecutive days with the schedule enabled.
- [ ] Each expiry surfaced as *action required*, not as a failed sync and not
      as a silent empty sync.
- [ ] Zero push notifications sent without the owner starting a login.
- [ ] The approval is validated in the app every time it is requested.

## Known gaps

- **Browser-helper required.** The login cannot run without the helper; the
  connector fails with a clear error when none is configured. The helper is a
  separate service (Compose profile `browser`), not part of the server image.
- **Unsupported strong authentication.** Only the virtual keypad plus the
  mobile approval are driven. An SMS code, Certicode Plus or a new keypad
  screen fails as `Broken` with a generic reason, never a guessed flow.
- **Keypad layout.** The dialog lays the keys out in the columns the challenge
  carries (five for La Banque Postale), so a bank with another grid needs no
  change.
- **Pending rows.** No pending marker was ever observed on a statement page, so
  the connector treats every row as booked and does not read
  `data-status="pending"` (protocol § 10). The `pending-day1`/`pending-day2`
  overlays stay unused until the marker is observed live.
- **No savings-account profile.** A synthesis page with zero recognizable cards
  is a format change by design (§ 9), so a profile with no checking account, or
  with no savings account, is not representable yet. Confirm on a real profile
  before relaxing it.
- **Pagination is illustrative.** The `page=` link shape was never observed;
  the connector requires the same endpoint, a strictly increasing `page`
  parameter, and caps the chain.
- **Cards and loans are out of scope.** The bank also shows them; an unknown
  product on a synthesis page is `Broken` today. Add their mapping with the
  domain model before listing them.

## Sign-off

- [ ] AC1 green, and the connector registered and buildable.
- [ ] AC2 green on the owner's account.
- [ ] AC3's seven days observed after the pull request.
- [ ] `docs/connectors/banque-postale/protocol.md` updated with anything the
      real account contradicts (endpoints, markers, amounts, session lifetime).
