// SPDX-License-Identifier: AGPL-3.0-or-later
// A category on a row: a palette dot (or a custom colour) and its label. The
// colour never carries the meaning alone (DESIGN.md): the label is always
// there.
import { useTranslation } from 'react-i18next';
import type { TransactionCategory } from '../api/client';
import { useCategoryLabel } from '../lib/categories';
import { Swatch } from './Swatch';

export function CategoryChip({
  category,
  withArchived = false,
}: {
  category: TransactionCategory;
  /** Add "(archived)" for a category kept by an old transaction. */
  withArchived?: boolean;
}) {
  const { t } = useTranslation();
  const label = useCategoryLabel();
  return (
    <span className="sd-category">
      <Swatch color={category.color} />
      <span className="caption">
        {label(category)}
        {withArchived && category.archived
          ? ` · ${t('categories.archived')}`
          : ''}
      </span>
    </span>
  );
}

/** A bare swatch, for the management list. */
export function CategoryDot({ color }: { color: string }) {
  return <Swatch color={color} size={12} />;
}
