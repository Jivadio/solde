// SPDX-License-Identifier: AGPL-3.0-or-later
// Categories: the household runs on a short flat list. Every member may add
// their own; admins manage the household's and can share a personal one with
// everyone. Archiving only hides a category from the pickers.
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import {
  api,
  call,
  type Category,
  type CategoryKind,
} from '../api/client';
import { errorMessage } from '../api/errors';
import {
  allCategoriesQuery,
  categoriesQuery,
  meQuery,
} from '../api/queries';
import { Button } from '../components/Button';
import { CategoryDot } from '../components/Category';
import { ConfirmDialog, Dialog, DialogFooter } from '../components/Dialog';
import { Badge, Notice } from '../components/Display';
import { ColorSwatchField, SelectField, TextField } from '../components/Fields';
import { Menu } from '../components/Menu';
import { EmptyState } from '../components/States';
import { useToast } from '../components/Toast';
import { CATEGORY_COLORS, useCategoryLabel } from '../lib/categories';
import { ErrorState, LoadingState, PageHeader, useForm } from './common';

const KINDS: CategoryKind[] = ['expense', 'income'];

interface CategoryValues extends Record<string, string> {
  name: string;
  kind: CategoryKind;
  color: string;
  shared: string;
}

function CategoryForm({
  category,
  admin,
  initialShared = false,
  pending,
  error,
  onCancel,
  onSubmit,
}: {
  category?: Category;
  admin: boolean;
  initialShared?: boolean;
  pending: boolean;
  error: unknown;
  onCancel: () => void;
  onSubmit: (values: CategoryValues) => void;
}) {
  const { t } = useTranslation();
  const form = useForm<CategoryValues>(
    {
      name: category?.name ?? '',
      kind: category?.kind ?? 'expense',
      color: category?.color ?? 'pine',
      shared: initialShared ? 'shared' : '',
    },
    (values) => {
      const errors: Partial<CategoryValues> = {};
      if (!values.name.trim())
        errors.name = t('categories.errors.nameRequired');
      return errors;
    },
  );

  return (
    <form
      className="sd-dialog__body sd-form"
      onSubmit={form.handleSubmit(onSubmit)}
      noValidate
    >
      {error != null && (
        <Notice tone="negative" title={t('categories.addFailed')}>
          {errorMessage(t, error)}
        </Notice>
      )}
      <TextField
        label={t('categories.name')}
        hint={t('categories.nameHint')}
        autoComplete="off"
        {...form.bind('name')}
      />
      <SelectField label={t('categories.kind')} {...form.bind('kind')}>
        {KINDS.map((kind) => (
          <option key={kind} value={kind}>
            {t(`categories.kinds.${kind}`)}
          </option>
        ))}
      </SelectField>
      <ColorSwatchField
        label={t('categories.color')}
        value={form.values.color}
        onChange={(color) => form.reset({ color })}
        customLabel={t('categories.customColor')}
        options={CATEGORY_COLORS.map((color) => ({
          value: color,
          label: t(`categories.colors.${color}`),
        }))}
      />
      {admin && !category && (
        <label className="label sd-inline-check">
          <input
            type="checkbox"
            checked={form.values.shared === 'shared'}
            onChange={(event) =>
              form.reset({ shared: event.target.checked ? 'shared' : '' })
            }
          />
          <span>{t('categories.shared')}</span>
          <span className="caption sd-muted">{t('categories.sharedHint')}</span>
        </label>
      )}
      <DialogFooter>
        <Button variant="ghost" onClick={onCancel} disabled={pending}>
          {t('common.cancel')}
        </Button>
        <Button type="submit" icon="plus" loading={pending}>
          {category ? t('categories.save') : t('categories.submit')}
        </Button>
      </DialogFooter>
    </form>
  );
}

function CategoryDialog({
  open,
  onClose,
  category,
  admin,
  initialShared,
}: {
  open: boolean;
  onClose: () => void;
  category?: Category;
  admin: boolean;
  initialShared?: boolean;
}) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const toast = useToast();

  const save = useMutation({
    mutationFn: (values: CategoryValues) =>
      category
        ? call(
            api.PATCH('/api/v1/categories/{category_id}', {
              params: { path: { category_id: category.id } },
              body: {
                name: values.name.trim(),
                kind: values.kind,
                color: values.color,
              },
            }),
          )
        : call(
            api.POST('/api/v1/categories', {
              body: {
                name: values.name.trim(),
                kind: values.kind,
                color: values.color,
                shared: values.shared === 'shared',
              },
            }),
          ),
    onSuccess: async () => {
      onClose();
      toast(category ? t('categories.saved') : t('categories.added'));
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: categoriesQuery.queryKey }),
        queryClient.invalidateQueries({
          queryKey: allCategoriesQuery.queryKey,
        }),
      ]);
    },
  });

  const title = category
    ? t('categories.editTitle')
    : initialShared
      ? t('categories.addSharedTitle')
      : t('categories.addTitle');

  return (
    <Dialog
      open={open}
      onClose={() => {
        save.reset();
        onClose();
      }}
      busy={save.isPending}
      title={title}
      description={
        category ? t('categories.editSubtitle') : t('categories.addSubtitle')
      }
    >
      <CategoryForm
        category={category}
        admin={admin}
        initialShared={initialShared}
        pending={save.isPending}
        error={save.isError ? save.error : null}
        onCancel={onClose}
        onSubmit={(values) => save.mutate(values)}
      />
    </Dialog>
  );
}

function CategoryRow({
  category,
  admin,
  onEdit,
  onArchive,
  onRestore,
  onPromote,
}: {
  category: Category;
  admin: boolean;
  onEdit: () => void;
  onArchive: () => void;
  onRestore: () => void;
  onPromote: () => void;
}) {
  const { t } = useTranslation();
  const label = useCategoryLabel();
  const personal = category.scope === 'personal';
  return (
    <tr className="sd-table__row">
      <td className="sd-table__main">
        <span className="sd-table__with-icon">
          <CategoryDot color={category.color} />
          <span className="sd-table__stack">
            <span className="body">{label(category)}</span>
            <span className="caption sd-muted">
              {t(`categories.kinds.${category.kind}`)}
            </span>
          </span>
          {category.archived && (
            <Badge>
              <span className="caption">{t('categories.archived')}</span>
            </Badge>
          )}
        </span>
      </td>
      <td className="sd-table__actions">
        <Menu
          label={t('common.actions')}
          items={[
            {
              label: t('categories.edit'),
              icon: 'pencil',
              onSelect: onEdit,
            },
            ...(admin && personal && !category.archived
              ? [
                  {
                    label: t('categories.promote'),
                    icon: 'users' as const,
                    onSelect: onPromote,
                  },
                ]
              : []),
            ...(category.archived
              ? [
                  {
                    label: t('categories.restore'),
                    icon: 'refresh' as const,
                    onSelect: onRestore,
                  },
                ]
              : [
                  {
                    label: t('categories.archive'),
                    icon: 'close' as const,
                    danger: true,
                    onSelect: onArchive,
                  },
                ]),
          ]}
        />
      </td>
    </tr>
  );
}

function CategorySection({
  title,
  hint,
  categories,
  admin,
  onEdit,
  onArchive,
  onRestore,
  onPromote,
}: {
  title: string;
  hint?: string;
  categories: Category[];
  admin: boolean;
  onEdit: (category: Category) => void;
  onArchive: (category: Category) => void;
  onRestore: (category: Category) => void;
  onPromote: (category: Category) => void;
}) {
  const { t } = useTranslation();
  if (categories.length === 0) return null;
  return (
    <section className="sd-stack">
      <h2 className="heading">{title}</h2>
      {hint && <p className="caption sd-muted">{hint}</p>}
      <div className="sd-card sd-card--flush">
        <table className="sd-table">
          <caption className="sd-visually-hidden">{title}</caption>
          <thead>
            <tr>
              <th scope="col" className="caption">
                {t('categories.name')}
              </th>
              <th scope="col" className="caption">
                <span className="sd-visually-hidden">{t('common.actions')}</span>
              </th>
            </tr>
          </thead>
          <tbody>
            {categories.map((category) => (
              <CategoryRow
                key={category.id}
                category={category}
                admin={admin}
                onEdit={() => onEdit(category)}
                onArchive={() => onArchive(category)}
                onRestore={() => onRestore(category)}
                onPromote={() => onPromote(category)}
              />
            ))}
          </tbody>
        </table>
      </div>
    </section>
  );
}

export function CategoriesScreen() {
  const { t } = useTranslation();
  const me = useQuery(meQuery);
  const admin = me.data?.user.role === 'admin';
  const list = useQuery({
    ...(admin ? allCategoriesQuery : categoriesQuery),
  });
  const queryClient = useQueryClient();
  const toast = useToast();
  const [adding, setAdding] = useState(false);
  const [editing, setEditing] = useState<Category | null>(null);
  const [archiving, setArchiving] = useState<Category | null>(null);

  const refresh = () =>
    Promise.all([
      queryClient.invalidateQueries({ queryKey: categoriesQuery.queryKey }),
      queryClient.invalidateQueries({ queryKey: allCategoriesQuery.queryKey }),
    ]);

  const archive = useMutation({
    mutationFn: (category: Category) =>
      call(api.POST('/api/v1/categories/{category_id}/archive', {
        params: { path: { category_id: category.id } },
      })),
    onSuccess: async () => {
      setArchiving(null);
      toast(t('categories.archivedDone'));
      await refresh();
    },
  });

  const restore = useMutation({
    mutationFn: (category: Category) =>
      call(api.POST('/api/v1/categories/{category_id}/restore', {
        params: { path: { category_id: category.id } },
      })),
    onSuccess: async () => {
      toast(t('categories.restored'));
      await refresh();
    },
  });

  const promote = useMutation({
    mutationFn: (category: Category) =>
      call(api.POST('/api/v1/categories/{category_id}/promote', {
        params: { path: { category_id: category.id } },
      })),
    onSuccess: async () => {
      toast(t('categories.promoted'));
      await refresh();
    },
  });

  const addButton = (
    <Button icon="plus" onClick={() => setAdding(true)}>
      {t('categories.add')}
    </Button>
  );

  const data = list.data ?? [];
  const byName = (a: Category, b: Category) =>
    Number(a.archived) - Number(b.archived);
  const household = data
    .filter((category) => category.scope === 'household')
    .sort(byName);
  const personal = data
    .filter((category) => category.scope === 'personal')
    .sort(byName);

  return (
    <>
      <PageHeader
        title={t('categories.title')}
        subtitle={t('categories.subtitle')}
        actions={addButton}
      />
      {list.isPending ? (
        <LoadingState />
      ) : list.isError ? (
        <ErrorState error={list.error} onRetry={() => void list.refetch()} />
      ) : data.length === 0 ? (
        <EmptyState icon="tag" title={t('categories.empty')} action={addButton}>
          {t('categories.emptyBody')}
        </EmptyState>
      ) : (
        <div className="sd-stack">
          <CategorySection
            title={t('categories.householdTitle')}
            categories={household}
            admin={admin}
            onEdit={setEditing}
            onArchive={setArchiving}
            onRestore={(category) => restore.mutate(category)}
            onPromote={(category) => promote.mutate(category)}
          />
          <CategorySection
            title={t('categories.personalTitle')}
            hint={t('categories.personalHint')}
            categories={personal}
            admin={admin}
            onEdit={setEditing}
            onArchive={setArchiving}
            onRestore={(category) => restore.mutate(category)}
            onPromote={(category) => promote.mutate(category)}
          />
        </div>
      )}
      <CategoryDialog
        open={adding}
        onClose={() => setAdding(false)}
        admin={admin}
      />
      {editing && (
        <CategoryDialog
          key={editing.id}
          open
          onClose={() => setEditing(null)}
          category={editing}
          admin={admin}
        />
      )}
      <ConfirmDialog
        open={archiving !== null}
        onClose={() => setArchiving(null)}
        title={t('categories.archiveTitle')}
        confirmLabel={t('categories.archive')}
        cancelLabel={t('common.cancel')}
        busy={archive.isPending}
        onConfirm={() => archiving && archive.mutate(archiving)}
      >
        {t('categories.archiveBody')}
      </ConfirmDialog>
    </>
  );
}
