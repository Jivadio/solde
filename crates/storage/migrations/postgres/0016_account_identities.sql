-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Solde schema, version 16 (PostgreSQL): a bank account identity outlives its
-- connection.
--
-- Mirrored by ../sqlite/0016_account_identities.sql: keep both files in step
-- (`cargo xtask schema-parity` checks it).
--
-- `account_sources` dies with its connection (the foreign key cascades), so
-- reconnecting the same bank used to create a second account: the remote id
-- was nowhere left to match. This table records which local account a bank's
-- own account id stands for, per household and connector, independently of
-- any connection. A reconnect finds it and feeds the same account again.

CREATE TABLE account_identities (
    household_id UUID NOT NULL REFERENCES households (id) ON DELETE CASCADE,
    connector_id TEXT NOT NULL,
    remote_account_id TEXT NOT NULL,
    account_id UUID NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    PRIMARY KEY (household_id, connector_id, remote_account_id)
);

CREATE INDEX account_identities_account_idx ON account_identities (account_id);

-- What the live connections already know, so their accounts are found on the
-- next reconnect. A quarantined source is not an identity: its owner has not
-- been granted the account yet.
INSERT INTO account_identities (household_id, connector_id, remote_account_id, account_id)
SELECT c.household_id, c.connector_id, s.remote_account_id, s.account_id
FROM account_sources s
JOIN bank_connections c ON c.id = s.connection_id
WHERE s.state = 'active'
ON CONFLICT DO NOTHING;
