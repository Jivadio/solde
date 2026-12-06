-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Solde schema, version 10 (PostgreSQL): internal transfers.
--
-- Mirrored by ../sqlite/0010_transfer_links.sql: keep both files in step
-- (`cargo xtask schema-parity` checks it).
--
-- One row per detected internal transfer: two booked transactions of the
-- same household, on different accounts, with opposite amounts, booked at
-- most three days apart (see `solde_core_domain::transfer`). A transaction
-- takes part in at most one transfer, on either side. Deleting either
-- transaction (or its account) deletes the link; the other side may then
-- pair again at the next detection.
--
-- Who may see what of the other side is decided at read time, per member:
-- this table holds no visibility.

CREATE TABLE transfer_links (
    outflow_id UUID PRIMARY KEY REFERENCES transactions (id) ON DELETE CASCADE,
    inflow_id UUID NOT NULL REFERENCES transactions (id) ON DELETE CASCADE,
    created_at TIMESTAMPTZ NOT NULL,
    CHECK (outflow_id <> inflow_id)
);

CREATE UNIQUE INDEX transfer_links_inflow_key ON transfer_links (inflow_id);
