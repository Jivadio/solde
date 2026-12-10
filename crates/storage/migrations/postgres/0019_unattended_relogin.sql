-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Solde schema, version 19 (PostgreSQL): unattended re-login on a trusted
-- device (ADR-0005).
--
-- Mirrored by ../sqlite/0019_unattended_relogin.sql: keep both files in step
-- (`cargo xtask schema-parity` checks it).

-- The re-login secret of a connection whose owner opted in: the identifier
-- and the password only, sealed by the sync engine's vault under its own
-- `relogin` domain (ciphertext, never the clear value). NULL means re-login
-- is off. It is erased (set back to NULL) when the owner turns the option
-- off, replaces the connection's credential, switches the bank to Enable
-- Banking, or when a re-login attempt fails; deleting the connection drops it.
ALTER TABLE bank_connections ADD COLUMN sealed_relogin TEXT;

-- The job's write-ahead marker of its one password submit: `sent` is
-- committed before the submit leaves, `accepted` once the bank's answer was
-- recognised as a success. A retried or reclaimed job that finds either one
-- never sends the password again.
ALTER TABLE sync_jobs ADD COLUMN relogin_marker TEXT CHECK (relogin_marker IN ('sent', 'accepted'));
