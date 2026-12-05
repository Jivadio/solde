-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Solde schema, version 9 (PostgreSQL): categorization rules.
--
-- Mirrored by ../sqlite/0009_categorization_rules.sql: keep both files in step
-- (`cargo xtask schema-parity` checks it).
--
-- A rule matches whole words of a bank label (`terms`, normalized and
-- space-separated) in `all` or `any` mode, and assigns `category_id`.
-- Exactly one scope column is set:
--   - `owner_user_id`: personal rule, only the member's own private accounts;
--   - `account_id`: rule of one shared account, managed by its writers.
-- Archiving a category deletes its rules (`ON DELETE CASCADE` also covers a
-- category removed behind the API's back). Archived categories keep their past
-- transactions; only the rules that would pick them again disappear.

CREATE TABLE categorization_rules (
    id UUID PRIMARY KEY,
    household_id UUID NOT NULL REFERENCES households (id) ON DELETE CASCADE,
    owner_user_id UUID REFERENCES users (id) ON DELETE CASCADE,
    account_id UUID REFERENCES accounts (id) ON DELETE CASCADE,
    category_id UUID NOT NULL REFERENCES categories (id) ON DELETE CASCADE,
    terms TEXT NOT NULL,
    match_mode TEXT NOT NULL CHECK (match_mode IN ('all', 'any')),
    priority INTEGER NOT NULL CHECK (priority >= 0 AND priority <= 1000),
    created_at TIMESTAMPTZ NOT NULL,
    CHECK ((owner_user_id IS NULL) <> (account_id IS NULL))
);

CREATE INDEX categorization_rules_household_idx ON categorization_rules (household_id);
CREATE INDEX categorization_rules_account_idx ON categorization_rules (account_id);
CREATE INDEX categorization_rules_owner_idx ON categorization_rules (owner_user_id);
CREATE INDEX categorization_rules_category_idx ON categorization_rules (category_id);
