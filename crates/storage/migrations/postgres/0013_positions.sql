-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Solde schema, version 13 (PostgreSQL): positions and quotes snapshots.
--
-- Mirrored by ../sqlite/0013_positions.sql: keep both files in step
-- (`cargo xtask schema-parity` checks it).
--
-- Both tables hold a snapshot, not history: a successful fetch replaces an
-- account's positions wholesale and overwrites a quote for its instrument.
-- `ordinal` keeps the bank's own order and avoids keying a row on untrusted
-- bank text (an instrument name may repeat or change).
--
-- Amounts are integer minor units, as everywhere. `quantity` is exact decimal
-- text: never a float.

CREATE TABLE positions (
    account_id UUID NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    ordinal INTEGER NOT NULL,
    isin TEXT,
    name TEXT NOT NULL,
    quantity TEXT NOT NULL,
    unit_price_minor BIGINT,
    market_value_minor BIGINT,
    currency TEXT NOT NULL,
    observed_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (account_id, ordinal)
);

CREATE TABLE quotes (
    account_id UUID NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    isin TEXT NOT NULL,
    price_minor BIGINT NOT NULL,
    currency TEXT NOT NULL,
    quoted_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (account_id, isin)
);
