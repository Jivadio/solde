-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Solde schema, version 8 (PostgreSQL): a member may pick a colour outside
-- the palette.
--
-- Mirrored by ../sqlite/0008_category_custom_color.sql: keep both files in
-- step (`cargo xtask schema-parity` checks it).
--
-- The palette token stays in `color` (checked, theme-aware); `custom_color`
-- overrides it when set, stored as `#rrggbb`. It is decorative: the label is
-- always shown next to the swatch.

ALTER TABLE categories ADD COLUMN custom_color TEXT;
