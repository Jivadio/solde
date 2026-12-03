-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Solde schema, version 4 (PostgreSQL): the source choice of each bank
-- connection (ADR-0001).
--
-- Mirrored by ../sqlite/0004_connection_source.sql: keep both files in step,
-- same tables, columns, constraints and indexes (`cargo xtask
-- schema-parity`). Nothing here holds a credential.

-- Which source the user chose for this bank: its own connector (`direct`) or
-- Enable Banking. Only a user action changes it, never a sync.
ALTER TABLE bank_connections ADD COLUMN sync_source TEXT NOT NULL DEFAULT 'direct' CHECK (sync_source IN ('direct', 'enable_banking'));
-- When the direct connector last started reporting itself broken; NULL while
-- it works. A broken direct connector shows a proposal to switch.
ALTER TABLE bank_connections ADD COLUMN direct_broken_since TIMESTAMPTZ;
-- The owner dismissed the proposal of the current breakage (reset when a new
-- breakage starts).
ALTER TABLE bank_connections ADD COLUMN proposal_dismissed BIGINT NOT NULL DEFAULT 0 CHECK (proposal_dismissed IN (0, 1));
