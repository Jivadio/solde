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
  type Rule,
} from '../api/client';
import { errorMessage } from '../api/errors';
import {
  allCategoriesQuery,
  budgetsKey,
  categoriesQuery,
  meQuery,
  rulesQuery,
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
  onEdit,
  onArchive,
  onRestore,
}: {
  category: Category;
  onEdit: () => void;
  onArchive: () => void;
  onRestore: () => void;
}) {
  const { t } = useTranslation();
  const label = useCategoryLabel();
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
  onEdit,
  onArchive,
  onRestore,
}: {
  title: string;
  hint?: string;
  categories: Category[];
  onEdit: (category: Category) => void;
  onArchive: (category: Category) => void;
  onRestore: (category: Category) => void;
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
                onEdit={() => onEdit(category)}
                onArchive={() => onArchive(category)}
                onRestore={() => onRestore(category)}
              />
            ))}
          </tbody>
        </table>
      </div>
    </section>
  );
}

/**
 * Applies a rule to the uncategorized transactions matching it, after showing
 * exactly what would change. Manual categorizations are never listed.
 */
function ApplyRuleDialog({
  rule,
  onClose,
}: {
  rule: Rule;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const toast = useToast();
  const preview = useQuery({
    queryKey: ['rules', rule.id, 'preview'],
    queryFn: () =>
      call(
        api.GET('/api/v1/rules/{rule_id}/preview', {
          params: { path: { rule_id: rule.id } },
        }),
      ),
  });

  const apply = useMutation({
    mutationFn: () =>
      call(
        api.POST('/api/v1/rules/{rule_id}/apply', {
          params: { path: { rule_id: rule.id } },
        }),
      ),
    onSuccess: async (result) => {
      toast(t('rules.applied', { count: result.updated }));
      onClose();
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: rulesQuery.queryKey }),
        // The rule recategorized past transactions across accounts.
        queryClient.invalidateQueries({ queryKey: ['accounts'] }),
        queryClient.invalidateQueries({ queryKey: budgetsKey }),
      ]);
    },
  });

  const transactions = preview.data?.transactions ?? [];

  return (
    <Dialog
      open
      onClose={onClose}
      busy={apply.isPending}
      title={t('rules.applyTitle')}
      description={t('rules.applyHint')}
    >
      <div className="sd-dialog__body sd-stack">
        {preview.isError && (
          <Notice tone="negative" title={t('rules.previewFailed')}>
            {errorMessage(t, preview.error)}
          </Notice>
        )}
        {apply.isError && (
          <Notice tone="negative" title={t('rules.applyFailed')}>
            {errorMessage(t, apply.error)}
          </Notice>
        )}
        {preview.isPending ? (
          <LoadingState />
        ) : transactions.length === 0 ? (
          <p className="body">{t('rules.previewEmpty')}</p>
        ) : (
          <>
            <p className="body">
              {t('rules.previewCount', { count: transactions.length })}
            </p>
            <ul className="sd-stack">
              {transactions.slice(0, 10).map((transaction) => (
                <li key={transaction.id} className="caption">
                  {transaction.label}
                </li>
              ))}
            </ul>
          </>
        )}
        <DialogFooter>
          <Button variant="ghost" onClick={onClose} disabled={apply.isPending}>
            {t('common.cancel')}
          </Button>
          <Button
            type="button"
            loading={apply.isPending}
            disabled={preview.isPending || transactions.length === 0}
            onClick={() => apply.mutate()}
          >
            {t('rules.apply')}
          </Button>
        </DialogFooter>
      </div>
    </Dialog>
  );
}

/** The rules the member manages: their own and the shared accounts' ones. */
function RulesSection() {
  const { t } = useTranslation();
  const rules = useQuery(rulesQuery);
  const categories = useQuery(categoriesQuery);
  const queryClient = useQueryClient();
  const toast = useToast();
  const label = useCategoryLabel();
  const [applying, setApplying] = useState<Rule | null>(null);
  const [deleting, setDeleting] = useState<Rule | null>(null);

  const remove = useMutation({
    mutationFn: (rule: Rule) =>
      call(
        api.DELETE('/api/v1/rules/{rule_id}', {
          params: { path: { rule_id: rule.id } },
        }),
      ),
    onSuccess: async () => {
      setDeleting(null);
      toast(t('rules.deleted'));
      await queryClient.invalidateQueries({ queryKey: rulesQuery.queryKey });
    },
  });

  const categoryOf = (id: string) =>
    (categories.data ?? []).find((category) => category.id === id);

  return (
    <section className="sd-stack">
      <h2 className="heading">{t('rules.title')}</h2>
      <p className="caption sd-muted">{t('rules.subtitle')}</p>
      {rules.isPending ? (
        <LoadingState />
      ) : rules.isError ? (
        <ErrorState error={rules.error} onRetry={() => void rules.refetch()} />
      ) : rules.data.length === 0 ? (
        <EmptyState icon="tag" title={t('rules.empty')}>
          {t('rules.emptyBody')}
        </EmptyState>
      ) : (
        <div className="sd-card sd-card--flush">
          <table className="sd-table">
            <caption className="sd-visually-hidden">{t('rules.title')}</caption>
            <thead>
              <tr>
                <th scope="col" className="caption">
                  {t('rules.words')}
                </th>
                <th scope="col" className="caption">
                  {t('rules.category')}
                </th>
                <th scope="col" className="caption">
                  <span className="sd-visually-hidden">{t('common.actions')}</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {rules.data.map((rule) => {
                const category = categoryOf(rule.category_id);
                return (
                  <tr key={rule.id} className="sd-table__row">
                    <td className="sd-table__main">
                      <span className="sd-table__stack">
                        <span className="body">{rule.terms.join(' + ')}</span>
                        <span className="caption sd-muted">
                          {rule.match_mode === 'all'
                            ? t('rules.matchAll')
                            : t('rules.matchAny')}
                          {' · '}
                          {rule.scope === 'account'
                            ? t('rules.scopeAccount')
                            : t('rules.scopePersonal')}
                          {' · '}
                          {t('rules.priorityShort', { priority: rule.priority })}
                        </span>
                      </span>
                    </td>
                    <td>
                      <span className="body">
                        {category ? label(category) : t('categories.none')}
                      </span>
                    </td>
                    <td className="sd-table__actions">
                      <Menu
                        label={t('common.actions')}
                        items={[
                          {
                            label: t('rules.apply'),
                            icon: 'refresh' as const,
                            onSelect: () => setApplying(rule),
                          },
                          {
                            label: t('common.delete'),
                            icon: 'close' as const,
                            danger: true,
                            onSelect: () => setDeleting(rule),
                          },
                        ]}
                      />
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      )}
      {applying && (
        <ApplyRuleDialog rule={applying} onClose={() => setApplying(null)} />
      )}
      <ConfirmDialog
        open={deleting !== null}
        onClose={() => setDeleting(null)}
        title={t('rules.deleteTitle')}
        confirmLabel={t('common.delete')}
        cancelLabel={t('common.cancel')}
        busy={remove.isPending}
        onConfirm={() => deleting && remove.mutate(deleting)}
      >
        {t('rules.deleteBody')}
      </ConfirmDialog>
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
            onEdit={setEditing}
            onArchive={setArchiving}
            onRestore={(category) => restore.mutate(category)}
          />
          <CategorySection
            title={t('categories.personalTitle')}
            hint={t('categories.personalHint')}
            categories={personal}
            onEdit={setEditing}
            onArchive={setArchiving}
            onRestore={(category) => restore.mutate(category)}
          />
        </div>
      )}
      <RulesSection />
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
