# Waivers

A waiver records an acceptance criterion that a release does not meet, why, and
what users get instead. Every no-go of a feasibility study gets one, in the
form "AC3 not met for the direct connector of <bank>" plus the route that is
available. The go/no-go matrix behind them is
[docs/spikes/M1-synthesis.md](../spikes/M1-synthesis.md).

A waiver is **in force** once the maintainer has taken the decision it depends
on. Until then it is **pending**, and its text says what would apply.

AC3 is the `Unattended` criterion: a scheduled, background or MCP-triggered
sync runs without an OTP and without the user, on the saved session alone
([ADR-0001](../adr/0001-architecture-v1.md),
[writing-a-connector.md](../connectors/writing-a-connector.md)).

## In force

None yet.

## Pending

### Banque Populaire direct connector

- **Status:** pending — it takes effect only if the maintainer keeps the
  current `Unattended` rule. If an ADR amends the rule instead, this waiver is
  dropped and the conditional go of the report applies.
- **Waiver:** AC3 not met for the direct connector of Banque Populaire.
- **Why:** the bank's session dies after 10 minutes idle and 4 hours at most,
  and its access token cannot be refreshed. The only thing that outlives it, a
  trusted device, still needs the password to sign in again, and an unattended
  sync holds no credentials
  ([S2 § 0](../spikes/S2-banque-populaire.md)).
- **Available route:** Enable Banking for automatic syncs (one ASPSP per
  regional bank, [enable-banking.md § 5](../spikes/enable-banking.md)), with
  statement import (M5b) triggered for these users. A direct connector may
  still serve user-initiated syncs only; it is never an automatic source.
