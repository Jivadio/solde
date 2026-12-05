// SPDX-License-Identifier: AGPL-3.0-or-later
// Category labels and colours. A default category carries a stable key: the
// catalogue translates it. A category a member created or renamed has no key:
// its label is their text, shown as-is, never translated.
//
// A colour is either a palette token (`pine`, `slate`, ...) or a custom
// `#rrggbb`; both arrive as one string on the wire.
import { useTranslation } from 'react-i18next';
import type { Category, TransactionCategory } from '../api/client';

/** Every palette token a category may wear (DESIGN.md), in display order. */
export const CATEGORY_COLORS = [
  'pine',
  'slate',
  'ochre',
  'violet',
  'teal',
  'mauve',
] as const;
export type PaletteColor = (typeof CATEGORY_COLORS)[number];

/** Whether a colour is a free `#rrggbb` rather than a palette token. */
export function isCustomColor(color: string): boolean {
  return /^#[0-9a-fA-F]{6}$/.test(color);
}

/** Keys of the default catalogue, kept in step with the API. */
const DEFAULT_KEYS = [
  'groceries',
  'restaurants',
  'bills',
  'rent',
  'transport',
  'shopping',
  'other_expense',
  'salary',
  'capital_income',
  'other_income',
] as const;
type DefaultKey = (typeof DEFAULT_KEYS)[number];

function isDefaultKey(key: string): key is DefaultKey {
  return (DEFAULT_KEYS as readonly string[]).includes(key);
}

/** A category as it arrives on a transaction. */
type Labelled = Pick<Category, 'key' | 'name'> | TransactionCategory;

/** The label to show: a translated default, unless an admin renamed it. */
export function useCategoryLabel() {
  const { t } = useTranslation();
  return (category: Labelled): string => {
    if (!category.key || !isDefaultKey(category.key)) return category.name;
    // A default renamed by an admin keeps their label; the catalogue only
    // names the untouched ones.
    const english = t(`categories.defaults.${category.key}`, { lng: 'en' });
    if (category.name !== english) return category.name;
    return t(`categories.defaults.${category.key}`);
  };
}
