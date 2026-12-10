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
[writing-a-connector.md](../connectors/writing-a-connector.md)), or, for a
scheduled sync of a connector and a connection that opt in, with a password
re-login on a device the bank already trusts ([ADR-0005](../adr/0005-unattended-trusted-device-relogin.md)).

## In force

None yet.

## Pending

None.

The Banque Populaire entry drafted here was dropped on 2026-12-08: the
maintainer amended the `Unattended` rule by
[ADR-0005](../adr/0005-unattended-trusted-device-relogin.md) instead of
keeping it, which gives the direct connector a conditional go. If condition
1 or 2 of [ADR-0005 § 5](../adr/0005-unattended-trusted-device-relogin.md#5-activation-the-three-conditions-of-the-conditional-go)
fails (a second factor announced only after the password, or keypad images
that change per session), or condition 3 if the maintainer judges the device
trust too short, a waiver "AC3 not met for the direct connector of
Banque Populaire" is written here, with Enable Banking as the route for
automatic syncs and statement import (M5b) triggered for its users.
