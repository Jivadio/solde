-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Solde schema, version 7 (PostgreSQL): flat budget categories.
--
-- Mirrored by ../sqlite/0007_categories.sql: keep both files in step
-- (`cargo xtask schema-parity` checks it).
--
-- Categories are flat: no parent, no child. `owner_user_id` tells a personal
-- category (only that member may choose or manage it) from a household one
-- (NULL: shared by every member). `key` is the stable, language-neutral
-- identity of a default category; custom and promoted categories have none,
-- which is why display names may repeat freely. Categories are archived, never
-- deleted, so transactions that point at them keep their meaning.
--
-- `owner_user_id` cascades with its member. Removing a member is not a feature
-- yet; when one ships, it must archive or reassign that member's personal
-- categories first. A transaction whose category vanished renders without one.

CREATE TABLE categories (
    id UUID PRIMARY KEY,
    household_id UUID NOT NULL REFERENCES households (id) ON DELETE CASCADE,
    owner_user_id UUID REFERENCES users (id) ON DELETE CASCADE,
    key TEXT,
    name TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('expense', 'income')),
    color TEXT NOT NULL CHECK (color IN ('pine', 'slate', 'ochre', 'violet', 'teal', 'mauve')),
    archived_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL
);

CREATE INDEX categories_household_idx ON categories (household_id);

-- One default category per household and key. Personal categories have no
-- key, so several members may use the same display name without clashing.
CREATE UNIQUE INDEX categories_key_idx ON categories (household_id, key) WHERE key IS NOT NULL;
