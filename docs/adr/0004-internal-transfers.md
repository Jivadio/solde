# ADR-0004: Internal Transfers and the Non-Leak Rule

- Status: accepted (M4 step 3 implements it)
- Date: 2026-12-06

## Context

Money moving between two accounts of the same household (Alice's private
account to the joint account, a checking account to savings) is neither
spending nor income. Both sides should be recognised as one transfer. But the
two accounts are often visible to different members: Bob sees the joint
account, not Alice's private one. Pairing must look at both, while showing Bob
nothing he could not see before.

## Decision

- A transfer is a pair of **booked** transactions on two different accounts of
  one household, with opposite amounts in the same currency, booked at most
  three days apart (`TRANSFER_WINDOW_DAYS`). Each transaction is in at most one
  transfer. Pending rows never pair: the bank may still amend or drop them.
- Pairing is a pure function, `solde_core_domain::pair_transfers`: outflows in
  booking order take the free inflow closest in date, then the oldest by id, so
  the same rows always give the same pairs.
- The store detects transfers under the write lock, inside the write that can
  create one: after a booked manual transaction and after each ingestion. The
  upgrade to schema 10 pairs what is already stored. Links are kept in
  `transfer_links`; a link is never re-paired, and deleting either transaction
  (or its account) deletes it.
- **Non-leak rule.** What a member sees is decided per member at read time
  (`solde_services::transfer_counterparts`): the other side's account and
  transaction id when they can see that account; otherwise only "internal
  transfer (account not visible)", with no account, label, date or amount of
  the other side. Transactions on accounts the member cannot see are never
  returned. Sharing an account later reveals the counterpart; unsharing hides
  it again.
- **No probing with manual entries.** A manual transaction pairs only with an
  account that every member holding any grant on the manual transaction's
  account can already see. Otherwise Bob could type `-123.45` on the joint
  account and learn, from the badge, that Alice's private account received
  `123.45`. Readers count, not only writers: Bob could otherwise type guesses,
  make Alice an owner of that account and demote himself to read, and the
  next detection run would pair the guesses he still sees.
  Bank-imported rows pair freely: a member cannot fabricate them.
- A transaction in a transfer is flagged in the API (`transfer` on
  `TransactionDto`) and the web app shows a badge. Totals and future spending
  analytics must leave such transactions out of spending and income.

## Consequences

- A coincidence can pair (two members exchanging the same amount for
  unrelated reasons within three days). There is no way yet to undo a pair by
  hand; that will come with the transaction details screen if it proves
  needed.
- Revealing "internal transfer (account not visible)" tells Bob that some
  household account he cannot see holds the opposite amount. This is the
  accepted cost of the feature (issue #51); nothing more is revealed.
- A grant change does not re-check existing links: a link made while the
  rule allowed it stays. New links always follow the current grants.
