-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Solde schema, version 5 (PostgreSQL): when a bank connection's consent
-- expires.
--
-- Mirrored by ../sqlite/0005_consent_expiry.sql: keep both files in step
-- (`cargo xtask schema-parity` checks it).
--
-- The bank announces, at login, the instant its consent/session stops
-- working (`LoginOutcome::valid_until`). The engine stores it here so the
-- renewal notices (D-14, D-3, D0) can read it without opening the sealed
-- session. NULL means the connector announced nothing.

ALTER TABLE bank_connections ADD COLUMN consent_valid_until TIMESTAMPTZ;
