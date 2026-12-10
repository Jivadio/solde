-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Solde schema, version 14 (PostgreSQL): a holding's average cost.
--
-- Mirrored by ../sqlite/0014_position_cost.sql: keep both files in step
-- (`cargo xtask schema-parity` checks it).
--
-- `unit_cost_minor` is what one unit cost on average (`averageBuyIn` at Trade
-- Republic), in minor units of the position's currency. The invested amount
-- of a position is `quantity * unit_cost_minor`, so a portfolio can be valued
-- before any market price is known.

ALTER TABLE positions ADD COLUMN unit_cost_minor BIGINT;
