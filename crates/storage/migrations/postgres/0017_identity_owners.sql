-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Solde schema, version 17 (PostgreSQL): identities belong to a login.
--
-- Mirrored by ../sqlite/0017_identity_owners.sql: keep both files in step
-- (`cargo xtask schema-parity` checks it).
--
-- A bank account id is unique within one login, not within a household: two
-- members can each connect their own Trade Republic account, and both report
-- the same cash account id. Keying identities per household alone would let
-- the second member's sync adopt the first one's account (and, because it is
-- not visible to them, write nothing). The owner is part of the key now.
--
-- SQLite cannot change a primary key, so the table is rebuilt on both
-- backends, which also keeps their SQL identical.

CREATE TABLE account_identities_v17 (
    household_id UUID NOT NULL REFERENCES households (id) ON DELETE CASCADE,
    owner_user_id UUID NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    connector_id TEXT NOT NULL,
    remote_account_id TEXT NOT NULL,
    account_id UUID NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    PRIMARY KEY (household_id, owner_user_id, connector_id, remote_account_id)
);

-- The connection that bound the account wins; without one, its owner does.
INSERT INTO account_identities_v17
    (household_id, owner_user_id, connector_id, remote_account_id, account_id)
SELECT i.household_id,
       COALESCE(
           (SELECT c.owner_user_id
              FROM account_sources s
              JOIN bank_connections c ON c.id = s.connection_id
             WHERE s.account_id = i.account_id
               AND s.remote_account_id = i.remote_account_id
             ORDER BY s.id
             LIMIT 1),
           (SELECT aa.user_id
              FROM account_access aa
             WHERE aa.account_id = i.account_id
               AND aa.permission = 'owner'
             ORDER BY aa.user_id
             LIMIT 1)
       ),
       i.connector_id, i.remote_account_id, i.account_id
FROM account_identities i
WHERE COALESCE(
          (SELECT c.owner_user_id
             FROM account_sources s
             JOIN bank_connections c ON c.id = s.connection_id
            WHERE s.account_id = i.account_id
              AND s.remote_account_id = i.remote_account_id
            ORDER BY s.id
            LIMIT 1),
          (SELECT aa.user_id
             FROM account_access aa
            WHERE aa.account_id = i.account_id
              AND aa.permission = 'owner'
            ORDER BY aa.user_id
            LIMIT 1)
      ) IS NOT NULL;

DROP TABLE account_identities;
ALTER TABLE account_identities_v17 RENAME TO account_identities;
CREATE INDEX account_identities_account_idx ON account_identities (account_id);
