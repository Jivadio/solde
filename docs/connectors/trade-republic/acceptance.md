# Trade Republic connector: acceptance

Issue #55 is done when the offline checks pass **and** the owner has run the
connector against their own account. Until then the connector stays
`Experimental` and must not be described as validated.

## AC1 — offline contract

Covered by `crates/connectors/trade-republic/tests/connector.rs`, against
replayed HTTP and WebSocket fixtures (no network, fake data only):

- a full sync: login, accounts, transactions (pagination, a skipped
  position-change event), positions and quotes;
- the same fixtures give the same transaction ids across runs;
- an Unattended login with no saved session sends nothing and returns
  `ScaRequired`;
- an Unattended login with a saved session refreshes it with one request and
  asks for no code;
- a refused refresh stops before anything that could ask for a code;
- both second factors are exercised: the authenticator code and the in-app
  confirmation;
- the session never holds a credential, and no log line carries a canary.

Also enforced by the repository's checks: `cargo xtask check-deps`,
`cargo xtask clippy-connectors`, `cargo xtask fixtures-scrub-check`,
`cargo vet`, and the schema/contract tests for the new storage methods.

## AC2 — a real account

Run by hand through a Solde instance pointed at the account (there is no
`#[ignore]` live test: every login needs a 2FA the test harness cannot answer).
Record only the outcomes, never the data.

- [ ] Login: phone number + PIN; the second factor the account uses appears in
      the Solde UI and completes.
- [ ] A session is reused without a new code until it expires (measured: about
      a day).
- [ ] Accounts: a cash account with the `cash` balance, plus one securities
      account per product (PEA, CTO, …), each with the right holdings.
- [ ] The cash balance matches the app (or stays "unknown" if the `cash`
      answer has a shape the parser does not know: report it).
- [ ] Transactions: the amounts and dates match the app; the event types that
      move cash are confirmed (or `CASH_EVENT_TYPES` is corrected); no
      duplicated savings-plan execution.
- [ ] Positions: quantities and values match the app.
- [ ] Quotes: prices match the app within the usual delay.
- [ ] No request in a scheduled sync ever asked for a code.

## AC3 — seven days of scheduled syncs

**Reworded**: the measured session lifetime is about 24 hours and Trade
Republic requires a 2FA at each login, so seven days cannot pass without the
owner's intervention. The criterion is therefore:

> Seven days of `Scheduled` syncs, during which each expired session stops as
> *action required* and is renewed by the owner (phone number, PIN, 2FA in the
> UI), with **zero unsolicited one-time codes** and **no code requested by a
> background sync**.

- [ ] Seven consecutive days with the schedule enabled.
- [ ] Each session expiry surfaced as *action required*, not as a failed sync
      and not as a silent empty sync.
- [ ] Zero one-time codes sent without the owner starting a login.
- [ ] The 2FA is validated in the UI every time it is requested.

## Sign-off

- [ ] AC1 and AC2 green on the owner's account.
- [ ] AC3's seven days observed after the pull request.
- [ ] `docs/connectors/trade-republic/protocol.md` updated with anything the
      real account contradicts (event types, fields, venues).
