-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Solde schema, version 6 (SQLite): bank applications shared by several
-- connections.
--
-- Mirrored by ../postgres/0006_bank_applications.sql: keep both files in step
-- (`cargo xtask schema-parity` checks it).
--
-- An application holds the credentials that identify an aggregator
-- application (Enable Banking's application id and private key), owned by one
-- member and reusable across several bank connections. The credentials are
-- sealed by the vault; this table never holds them in the clear. A
-- connection keeps its own consent, session and bank (ASPSP), so it still
-- references at most one application.

CREATE TABLE bank_applications (
    id TEXT PRIMARY KEY,
    household_id TEXT NOT NULL REFERENCES households (id) ON DELETE CASCADE,
    owner_user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    connector_id TEXT NOT NULL,
    name TEXT NOT NULL,
    sealed_credentials TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE INDEX bank_applications_owner_idx ON bank_applications (owner_user_id);

-- NO ACTION: checked at the end of the statement, so a future cascading delete
-- of a member or household is not blocked by the order the cascades run in.
ALTER TABLE bank_connections ADD COLUMN application_id TEXT REFERENCES bank_applications (id) ON DELETE NO ACTION;

CREATE INDEX bank_connections_application_idx ON bank_connections (application_id);
