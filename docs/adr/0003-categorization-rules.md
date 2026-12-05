# ADR-0003: Categorization Rules

- Status: accepted (M4 step 1 implements it)
- Date: 2026-12-05

## Context

Members want labels imported from a bank to be categorized without configuring
a large rule set up front. A rule must never surprise another member, and a
manual choice must stay final.

## Decision

- A rule is created from one real transaction the member can see. Its words
  are selected from that label; the server checks each normalized word is
  really there, so a rule cannot probe a label its creator cannot read.
- Matching is whole-word, case- and accent-insensitive, and ignores
  punctuation. `all` requires every selected word, `any` at least one. Terms
  are stored normalized and single-word.
- Scope is exactly one of:
  - `personal`: owned by one member, applied only to the accounts where that
    member is the sole grant holder, never to a shared account;
  - `account`: bound to one shared account, applied only while it is shared.
    Every member holding `Write` on that account may create, change or delete
    its rules; the creator has no special right afterwards.
- Among matching rules, the highest priority wins; a tie goes to the oldest
  rule (its UUIDv7 id). Priority never settles a disagreement between two
  different scopes: an account only ever sees its own account rules or the
  sole owner's personal rules.
- Ingestion applies the winner atomically with the transaction insert. It
  writes `category_source = rule`; pending rows may be re-evaluated when the
  bank amends their label. A `manual` category is never overwritten, and a
  booked row is never recategorized by ingestion.
- Retroactive application is explicit: preview then apply. Candidates are
  uncategorized transactions (`category_source = none`) on the viewer's
  writable accounts only, so another member's private transactions are never
  listed. A manual choice landing between preview and apply still wins, since
  the update conditions on `none`.
- Archiving a category deletes the rules aiming at it in the same write;
  restoring the category does not resurrect them. Past transactions keep their
  (archived) category.
