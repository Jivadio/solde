-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Solde schema, version 11 (PostgreSQL): recurring monthly budgets.
--
-- Mirrored by ../sqlite/0011_budgets.sql: keep both files in step
-- (`cargo xtask schema-parity` checks it).
--
-- One budget per member and category. It recurs every month until the member
-- changes or deletes it. It is personal: the same shared account feeds every
-- member's budget who can see it, but no member reads another member's
-- budgets.
--
-- `currency` is the budget's own currency. Solde has no exchange rates, so a
-- transaction in another currency never counts towards it; clients show the
-- other currencies separately. EUR is the reference currency used when a
-- client omits one.

CREATE TABLE budgets (
    id UUID PRIMARY KEY,
    user_id UUID NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    category_id UUID NOT NULL REFERENCES categories (id) ON DELETE CASCADE,
    currency TEXT NOT NULL CHECK (length(currency) = 3),
    limit_minor BIGINT NOT NULL CHECK (limit_minor > 0),
    created_at TIMESTAMPTZ NOT NULL
);

CREATE UNIQUE INDEX budgets_user_category_key ON budgets (user_id, category_id);
CREATE INDEX budgets_user_idx ON budgets (user_id);
CREATE INDEX budgets_category_idx ON budgets (category_id);
