-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Solde schema, version 15 (PostgreSQL): exact unit prices.
--
-- Mirrored by ../sqlite/0015_exact_prices.sql: keep both files in step
-- (`cargo xtask schema-parity` checks it).
--
-- A bank prices to more decimals than the currency has (`averageBuyIn` at
-- Trade Republic, a bond quoted as a percentage). Storing minor units rounded
-- the price before it was multiplied by the quantity, so these columns become
-- exact decimal text. The old values were rounded and worth nothing: the next
-- successful sync rewrites them.

ALTER TABLE positions ADD COLUMN unit_price TEXT;
ALTER TABLE positions ADD COLUMN unit_cost TEXT;
ALTER TABLE positions DROP COLUMN unit_price_minor;
ALTER TABLE positions DROP COLUMN unit_cost_minor;

ALTER TABLE quotes ADD COLUMN price TEXT;
ALTER TABLE quotes DROP COLUMN price_minor;
