-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Solde schema, version 18 (PostgreSQL): a quote always has a price.
--
-- Mirrored by ../sqlite/0018_quote_price_not_null.sql: keep both files in step
-- (`cargo xtask schema-parity` checks it).
--
-- 0015 replaced the rounded price with exact decimal text but left the new
-- column nullable. SQLite cannot change a column's nullability, so the table
-- is rebuilt on both backends. A quote without a price carries no information
-- and is dropped.

CREATE TABLE quotes_v18 (
    account_id UUID NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    isin TEXT NOT NULL,
    price TEXT NOT NULL,
    currency TEXT NOT NULL,
    quoted_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (account_id, isin)
);

INSERT INTO quotes_v18 (account_id, isin, price, currency, quoted_at)
SELECT account_id, isin, price, currency, quoted_at
FROM quotes
WHERE price IS NOT NULL;

DROP TABLE quotes;
ALTER TABLE quotes_v18 RENAME TO quotes;
