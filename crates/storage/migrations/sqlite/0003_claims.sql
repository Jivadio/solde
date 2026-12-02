-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Solde schema, version 3 (SQLite): account claims.
--
-- Mirrored by ../postgres/0003_claims.sql: keep both files in step, same
-- tables, columns, constraints and indexes (`cargo xtask schema-parity`).
-- Nothing here holds a credential or a transaction: a claim only records who
-- asked for which IBAN and what the account's owner decided.

-- One member's claim on an account whose IBAN belongs to another member's
-- private account. Until accepted, the claiming connection's source stays
-- quarantined; a refusal is durable and blocks later claims on the same IBAN.
CREATE TABLE account_claims (
    id TEXT PRIMARY KEY,
    household_id TEXT NOT NULL REFERENCES households (id) ON DELETE CASCADE,
    iban TEXT NOT NULL,
    requester_user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    target_account_id TEXT REFERENCES accounts (id) ON DELETE SET NULL,
    status TEXT NOT NULL CHECK (status IN ('pending', 'accepted', 'refused', 'cancelled')),
    created_at TEXT NOT NULL,
    decided_at TEXT
);

CREATE UNIQUE INDEX account_claims_iban_requester ON account_claims (household_id, iban, requester_user_id);
CREATE INDEX account_claims_target_idx ON account_claims (target_account_id);
CREATE INDEX account_claims_requester_idx ON account_claims (requester_user_id);
