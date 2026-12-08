-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Solde schema, version 12 (PostgreSQL): indexes for paged transaction lists.
--
-- Mirrored by ../sqlite/0012_transaction_pagination.sql: keep both files in
-- step (`cargo xtask schema-parity` checks it).
--
-- The all-transactions list walks every visible account at once, newest
-- booking date first then newest id. `transactions_account_booking_idx`
-- leads with the account, so it cannot drive that order; this one does, and
-- a backwards scan serves the descending order without a sort.
--
-- A category filter narrows the same walk: the id comes first so the range
-- is one contiguous run per category, the date and id keep its order.
-- SQLite and PostgreSQL both index NULLs, so the uncategorized filter uses
-- the same index.

CREATE INDEX transactions_booking_idx ON transactions (booking_date, id);
CREATE INDEX transactions_category_booking_idx ON transactions (category_id, booking_date, id);
