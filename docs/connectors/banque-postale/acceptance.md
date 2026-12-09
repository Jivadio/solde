# La Banque Postale connector: acceptance

Issue #57 is done when the offline checks pass **and** the owner has run the
connector against their own account. Until then the connector stays
`Experimental` and must not be described as validated.

The connector currently speaks the bank's pages over plain HTTP, which is what
the T2 fixtures model. The browser-driven login of protocol § 5 is not
implemented yet (see "Known gaps"); a real account may therefore refuse the
login through its anti-fraud fingerprint.

## AC1 — offline contract

Covered by `crates/connectors/banque-postale/tests/connector.rs` and the unit
tests of `src/html.rs`, `src/data.rs`, `src/protocol.rs` and `src/session.rs`,
against the replayed T2 fixtures (no network, fake data only):

- a full sync: login, both synthesis pages, three accounts with their
  balances, and every statement page including the paginated one;
- the same fixtures give the same transaction ids across runs, and legitimate
  twins (two identical card payments the same day) keep distinct ids;
- an Unattended login with no saved session sends nothing and returns
  `ScaRequired`; with a dead saved session it stops after the session probe;
- a trusted-device login needs no challenge; an untrusted one raises exactly
  one `AppValidation` and closes when the bank reports the approval;
- a refused or cancelled approval ends as `ChallengeTimeout` or
  `ChallengeCancelled`;
- a refused code is never re-posted, and a malformed stored code fails before
  the POST;
- the wrong-code, refusal and upstream-error `message.html` parameters map to
  `AuthFailed` and `Network` as documented;
- a dead session answered with a redirect or with a re-rendered login form is
  `SessionExpired`, never `Broken`;
- one transient `502` is retried exactly once, then reported as `Network`;
- the savings statement falls back to its `frame` page on `404`;
- an explicit "no operations" message reads as an empty list, while a cardless
  synthesis page or an unknown product is `Broken`, never an empty or partial
  snapshot;
- the session holds no credential, and no log line or error carries a canary.

Also enforced by the repository's checks: `cargo xtask check-deps`,
`cargo xtask clippy-connectors`, `cargo xtask fixtures-scrub-check`,
`cargo xtask schema-parity`, `cargo xtask openapi --check` and `cargo vet`.

## AC2 — a real account

Run by hand through a Solde instance pointed at the account. Record only the
outcomes, never the data. The container recipe (rebuild, check the image lists
`banque-postale`, connect from the Banks page, follow the connector's requests)
is in [Trying an experimental direct connector](../self-hosting.md#trying-an-experimental-direct-connector).

- [ ] Login: customer identifier and six-digit code; the code is read from the
      shuffled keypad, never typed into Solde as positions.
- [ ] An untrusted device shows exactly one `AppValidation` and the bank's push
      arrives once the challenge is raised (not before).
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
- [ ] If the login is refused by the bank's anti-fraud check, record that fact:
      it is the trigger for the browser-driven path of protocol § 5.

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

- **No browser-driven login.** Protocol § 5 requires a real browser for the
  keypad and the anti-fraud fingerprint, and the browser-helper cannot replay a
  cookie jar, so every browser login would be untrusted. The connector therefore
  submits the login form over HTTP, as the fixtures model. Live validation must
  confirm the bank accepts it; if it does not, the browser path is the next
  task, and its request budget must stay explicit.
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

## Sign-off

- [ ] AC1 green, and the connector registered and buildable.
- [ ] AC2 green on the owner's account, or the browser gap confirmed and
      scheduled.
- [ ] AC3's seven days observed after the pull request.
- [ ] `docs/connectors/banque-postale/protocol.md` updated with anything the
      real account contradicts (endpoints, markers, amounts, session lifetime).
