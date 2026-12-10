# Solde — Design System (Ledger direction)

> The reference for designing and building the Solde interface. Source of truth: the tokens below. Always use the CSS variables, never hard-coded values.

This is the design system for Solde, a personal finance app covering accounts, transactions, budgets and savings. Solde reads your accounts; it never moves money, so there are no transfers or payments in the UI. The **Ledger** direction is precise, calm and legible. It has one goal: **users know where they stand within three seconds**, and feel safe with their money.

Two themes: **Light** (default) and **Dark**. Same roles, same token names.

The UI ships in five languages (**EFIGS**: English, French, Italian, German, Spanish). English is the source locale. Everything here applies to every language.

## Principles

1. **The number comes first.** One hero amount per screen (`amount-xl`). Everything else is subordinate to it, and nothing decorative sits next to a balance. The hero is always a **current** balance: an opening balance is never a hero, and a hero card is never empty (when the balance is unknown, say so in a plain card and say why).
2. **Ink, not colour.** The interface is black and off-white, and the accent is the ink itself (`accent` = `ink`). Colour is reserved for **meaning**: `positive`, `negative`, `warning`.
3. **One lime.** `highlight` (#c8f04a) is Solde's identity: a healthy gauge, a goal reached, the active tab, the main chart series. In the light theme it never carries text (1.3:1 on white). It is a fill, with `on-highlight` on top.
4. **Never colour alone.** `+€120.00` / `−€42.90` (real minus sign, U+2212), "Almost reached" spelled out, an arrow on deltas. Readable by colour-blind users and in greyscale.
5. **Calm by default.** An ordinary expense is in `ink`, not red. `negative` means overdraft, overspending, a penalty or an error.
6. **Visible trust.** Sync freshness is always shown, every hero amount has a discreet mode (eye), every action that talks to a bank (sync, reconnect) shows `loading`, and anything irreversible asks for confirmation.

## Voice

Short sentences, concrete numbers. Say what is happening and what to do. Write the English source string first; translations keep the same tone.

| Yes | No |
|---|---|
| Rent of €1,100.00 due tomorrow. Your balance covers it. | Warning! Upcoming transaction on your account. |
| Over by €22 | Budget exceeded (122%) |
| Reconnect Banque Populaire to update your accounts. | Error 503: aggregation failed. |
| Reconnect bank | Submit |

### Localization (EFIGS)

- **Address**: direct "you" in English. Use the formal form where the language has one: *vous* (FR), *Sie* (DE), *Lei* (IT), *usted* (ES).
- **Amounts and dates are formatted by the user's locale**, never by hand: `Intl.NumberFormat` and `Intl.DateTimeFormat` / `Intl.RelativeTimeFormat`. The same amount renders as `€1,240.00` (en), `1 240,00 €` (fr), `1.240,00 €` (de), `1240,00 €` (it and es: no grouping below 10 000). The currency comes from the account, not from the locale.
- **Dates**: relative up to "Yesterday", then a short date (`Oct 28`, `28 oct.`, `28. Okt.`).
- **Strings**: ICU message format, one key per sentence, plurals through ICU. Never concatenate translated fragments, and never put text in images.
- **Text expansion**: German and French run about 30% longer than English. Buttons, tabs and badges must wrap or grow, never truncate a label. Test every screen in German.
- Labels are verb + object in every language ("Add an account", "Ajouter un compte", "Konto hinzufügen").

## Colours

- **Backgrounds**: `bg` → `surface` (cards) → `surface-sunken` (tracks, chips, hover). In dark mode `surface-sunken` is one step *lighter* than `surface`, never a hole darker than the page. Use `surface-inverse` + `on-inverse` (and `on-inverse-muted` for secondary text) for an inverted hero card, at most one per screen.
- **Text**: `ink` (≥ 15:1), `ink-muted` (≥ 4.5:1 on `bg`, `surface` and `surface-sunken` in both themes), `ink-disabled` for disabled content only.
- **Action**: `accent` / `accent-hover` / `on-accent`. In dark mode the accent inverts (off-white button, black text).
- **Meaning**: `positive`, `negative`, `warning`, each with a `-soft` background for badges and alerts (text ≥ 4.5:1 on its background).
- **Borders**: `border` is decorative. `border-strong` is for fields and secondary buttons (≥ 3:1).
- **Focus**: `focus`, the only blue in the system, 2 px offset by 2 px, on every interactive element.
- **Charts**: `chart-1` (lime) to `chart-5` ("Other", neutral). Segments are separated by 2 px, and a legend with values is mandatory.

## Typography

Inter, a single family, always with tabular figures (`font-variant-numeric: tabular-nums`). Inter covers every EFIGS character.

- **Amounts**: `amount-xl` (40), `amount-lg` (28), `amount-md` (16), `amount-sm` (13). In `xl`/`lg`, the cents are in `ink-muted`.
- **Text**: `title` (24, one per screen; `title-lg` grows it to 28 from the `lg` breakpoint for page titles), `heading` (16, card titles), `body` (15), `label` (13, buttons and fields), `caption` (12, metadata), `overline` (11, capitals, only above a hero amount).

## Spacing, shapes, sizes

A 4 px grid: `space-1` (4) … `space-12` (48). Cards: padding `space-4` (`space-5` for the hero card), gap `space-4`. Radii: `radius-sm` badges, `radius-md` buttons and fields, `radius-lg` cards, `radius-xl` sheets, `radius-pill` gauges and the segmented control. Controls: `control-md` is 44 px minimum (touch target), `control-lg` 56 px for amount entry.

Elevation: the border does the work. `shadow-card` is almost invisible. `shadow-pop` is reserved for what floats (menus, toasts, sheets). In dark mode, cards have no shadow.

## Iconography

A provisional in-house set (`Icon`): 1.75 px stroke, 24 grid, round caps, in `currentColor`. In a transaction row, the category icon sits on a 40 px `surface-sunken` tile (`icon-tile`). Until transactions have categories, rows have **no** icon tile: an arrow per row says nothing the sign does not already say (and "up-right" reads as a rise). Accounts keep their type icon. An icon never carries meaning alone: add a label or an `aria-label`.

## Account numbers

An IBAN is grouped by four (`FR76 3000 6000 0112 3456 7890 189`), in the tabular sans, never monospace. It is shown in full only in the account's details (a dialog opened from the account screen). Everywhere else (cards, lists, headers) it is masked to its last four characters: `•••• 0189`.

## Layout

Two breakpoints, written as literal `min-width` media queries (CSS variables cannot be used in media queries; these are the only literal lengths outside the tokens):

| Name | Min width | What changes |
|---|---|---|
| base | 0 | One column, gutter `space-4`. Top bar + bottom tab bar. Dialogs open as bottom sheets. Tables fold into rows. |
| `md` | 768px | Dialogs are centred. Tables show their column headers. Gutter `space-6`. |
| `lg` | 1024px | Sidebar (`sidebar-width`) replaces the top bar and the tab bar. Gutter `space-8`, `title-lg` page titles. |

- **Content width**: the content area fills the space next to the sidebar up to `content-max` (1200 px), aligned left beside it, not centred in the window. Only a lone form is narrow (`content-narrow`), and lone forms live in dialogs.
- **Rhythm**: `space-6` between sections on mobile, `space-8` from `md`. Cards keep `space-4` padding (`space-5` for the hero).
- **Card grids**: `repeat(auto-fill, minmax(min(100%, var(--card-min)), 1fr))`, gap `space-4` (mobile) / `space-6`.
- **Long text**: every row, header and button wraps (`min-width: 0`, `overflow-wrap: anywhere` on names). A label is never truncated with an ellipsis, except the household name in the mobile top bar, as a last resort.

## Motion

`motion-fast` (120 ms) for hover and colour changes, `motion-base` (200 ms) for things that appear (dialog, sheet, menu, toast), always with `ease-out`. Dialogs fade their scrim and rise 8 px; sheets slide up from the bottom edge; a row just added flashes `highlight-soft` once. Under `prefers-reduced-motion`, everything appears without moving.

No logo yet: the name is set in Inter 600, `ink`.

## Components

All monetary props (`amount`, `value`, `delta`, `spent`, `limit`, chart values) are integer minor units. Every component that shows money takes a required `currency` prop (ISO 4217 code, e.g. `'EUR'`) and a required `digits` prop (the API's `minor_digits`) from the account or transaction it belongs to; the formatter needs the currency for the symbol and the digits for the minor-unit scale.

`Button`, `Amount`, `Badge`, `Icon`, `Card`, `SegmentedControl`, `AmountField`, `Select`, `TransactionRow`, `BalanceCard`, `SummaryCard`, `AccountCard`, `DataTable`, `BudgetGauge`, `CategoryBar`, `Notice`, `EmptyState`, `Skeleton`, `Toast`, `Dialog`, `Menu`, `PageHeader`, `AppShell`, `TabBar`, and the **Home** and **Overview** reference screens. They are React components whose styles read only the token variables, in `apps/web/src/components/` (the shell in `apps/web/src/screens/AppLayout.tsx`). `BudgetGauge` is implemented on the Budgets screen (one gauge per category budget); `CategoryBar` and `BalanceCard`'s sync freshness are still waiting for their screens.

## Accessibility

Contrast is checked in both themes (text 4.5:1, controls and focus 3:1). Targets are 44 px. ARIA roles on gauges (`progressbar`), segmented controls (`radiogroup`), alerts (`alert`/`status`) and discreet mode (`aria-pressed`). Animations are reduced under `prefers-reduced-motion`. Every accessible name (`aria-label`, alt text) is translated like any other string, and `<html lang>` follows the active locale.


---

# Tokens

## Colours

Themes: `light` (default) and `dark`, applied through `[data-theme="…"]` on `<html>`.

| Token | Light | Dark | Usage |
|---|---|---|---|
| `--bg` | `#f5f5f2` | `#0e0f11` | Page background. `surface` cards on top create the hierarchy, not shadows. |
| `--surface` | `#ffffff` | `#17191c` | Cards, sheets, transaction lists, fields. |
| `--surface-sunken` | `#ebebe6` | `#202328` | Recessed areas: gauge tracks, segmented control, chips, row hover, active nav item. In dark it sits one step above `surface` (`ink-muted` on it: 5.98:1). |
| `--surface-inverse` | `#121417` | `#f2f2ee` | Inverted hero card (balance, bank card), toast. Text on top: `on-inverse`. |
| `--on-inverse` | `#f5f5f2` | `#121417` | Text on `surface-inverse`. |
| `--on-inverse-muted` | `#9aa0a8` | `#5a5f66` | Secondary text on `surface-inverse`: labels, cents, sync freshness (7.0:1 light, 5.7:1 dark). Never `ink-muted` on an inverse card. |
| `--border` | `#e3e3dc` | `#2a2d32` | Row separators and card outlines. Decorative, never the only carrier of information. |
| `--border-strong` | `#8a8f96` | `#6b717a` | Outline of fields and secondary buttons (≥ 3:1 on `surface`). |
| `--ink` | `#121417` | `#f2f2ee` | Main text and ordinary amounts (expenses included). |
| `--ink-muted` | `#5a5f66` | `#9aa0a8` | Labels, dates, metadata, placeholders (≥ 4.5:1 on `bg` and `surface`). |
| `--ink-disabled` | `#a3a7ad` | `#55595f` | Disabled text and icons only (exempt from contrast). |
| `--accent` | `#121417` | `#f2f2ee` | Primary button, active selection, active tab. The Ledger accent is the ink: black in light, off-white in dark. |
| `--accent-hover` | `#2b2f35` | `#d9d9d3` | Hover on `accent`. |
| `--on-accent` | `#ffffff` | `#121417` | Text and icons on `accent`. |
| `--highlight` | `#c8f04a` | `#c8f04a` | The Ledger lime: identity, goal reached, healthy gauge, main chart series. In light: fill only, never text. |
| `--on-highlight` | `#121417` | `#121417` | Text on `highlight`. |
| `--highlight-soft` | `#eef9c8` | `#2a3311` | "Goal" badge background, soft emphasis. |
| `--positive` | `#0a7a45` | `#4cc38a` | Income, gains, balance increase. Always with the + sign. |
| `--positive-soft` | `#e3f3ea` | `#13281d` | Positive badge background. |
| `--negative` | `#c0391f` | `#ff7a63` | Overspending, overdraft, loss, error. Not an ordinary expense. Always with the − sign. |
| `--negative-soft` | `#fbe7e3` | `#331512` | Negative badge and alert background. |
| `--warning` | `#8f5e08` | `#e8b04a` | Budget almost reached (≥ 80%), upcoming direct debit. |
| `--warning-soft` | `#f8eed9` | `#2e230d` | Warning badge and alert background. |
| `--focus` | `#1f5fd6` | `#7aa7ff` | Keyboard focus ring, 2px, offset by 2px. The only blue in the system, so it is seen everywhere. |
| `--chart-1` | `{highlight}` | `{highlight}` | Charts: main series / 1st category. |
| `--chart-2` | `#2c4a3e` | `#7fb59c` | Charts: 2nd category. |
| `--chart-3` | `#7f93a8` | `#8fa6be` | Charts: 3rd category. |
| `--chart-4` | `#c99a3c` | `#d9ad55` | Charts: 4th category. |
| `--chart-5` | `#c9c9c1` | `#4a4e55` | Charts: "Other", always last. |
| `--category-pine` | `#2c4a3e` | `#7fb59c` | Category swatch, first of six. Always paired with the label: never the only carrier of meaning. |
| `--category-slate` | `#7f93a8` | `#8fa6be` | Category swatch. |
| `--category-ochre` | `#8f6418` | `#d9ad55` | Category swatch. Darker than `chart-4` in light so it stays visible (≥ 4.5:1). |
| `--category-violet` | `#7a5ea8` | `#b49bd8` | Category swatch. |
| `--category-teal` | `#4e8a8a` | `#79c2bd` | Category swatch. |
| `--category-mauve` | `#a8637f` | `#d496ad` | Category swatch. |
| `--scrim` | `rgba(18,20,23,0.4)` | `rgba(0,0,0,0.6)` | Veil behind sheets and modals. |

Categories default to the six `--category-*` tokens, which follow the theme. A member may also pick a custom `#rrggbb` for a category: it is decorative, always rendered next to the label, and the API rejects any value that is neither a palette token nor a valid `#rrggbb`.

## Typography

Family: `--font-sans: Inter, system-ui, -apple-system, "Segoe UI", Roboto, sans-serif`. Always `font-variant-numeric: tabular-nums`.

| Style | Size / line height | Weight | Tracking | Example (en) | Usage |
|---|---|---|---|---|---|
| `.amount-xl` | 40px / 44px | 600 | -0.025em | €12,480.35 | Hero balance, one per screen. Tabular figures. |
| `.amount-lg` | 28px / 32px | 600 | -0.02em | €2,000.00 | Card header amount: budget, savings goal, entry. |
| `.amount-md` | 16px / 22px | 600 | 0 | −€42.90 | Transaction or account row amount, right-aligned. |
| `.amount-sm` | 13px / 18px | 500 | 0 | +€312.40 | Deltas, secondary amounts within a label. |
| `.title` | 24px / 30px | 600 | -0.015em | November budget | Screen title, one per screen. |
| `.title-lg` | 24px / 30px, 28px / 34px from `lg` | 600 | -0.015em, -0.02em from `lg` | Accounts | Page title in the app shell: anchors wide pages. |
| `.heading` | 16px / 22px | 600 | -0.005em | Recent transactions | Card or section title. |
| `.body` | 15px / 22px | 400 | 0 | Your rent will be debited in 3 days. | Body text, main label of a row. |
| `.label` | 13px / 18px | 500 | 0 | Add an account | Buttons, tabs, field labels. |
| `.caption` | 12px / 16px | 400 | 0 | Synced 2 min ago | Dates, metadata, hints, notes. |
| `.overline` | 11px / 14px | 600 | 0.06em | TOTAL BALANCE | Capitalised over-title above a hero amount. Sparingly. |

## Spacing

| Token | Value | Usage |
|---|---|---|
| `--space-1` | `4px` | Icon ↔ text, amount ↔ caption. |
| `--space-2` | `8px` | Chip and badge padding, gap between buttons. |
| `--space-3` | `12px` | Vertical padding of a list row. |
| `--space-4` | `16px` | Card padding, mobile gutter. |
| `--space-5` | `20px` | Hero card padding. |
| `--space-6` | `24px` | Between two cards. |
| `--space-8` | `32px` | Between two screen sections. |
| `--space-12` | `48px` | Top of screen, empty states. |

## Radii

| Token | Value | Usage |
|---|---|---|
| `--radius-sm` | `6px` | Badges, chips, small category icons. |
| `--radius-md` | `12px` | Buttons, fields, 40px icon tiles. |
| `--radius-lg` | `20px` | Cards. |
| `--radius-xl` | `28px` | Sheets (bottom sheets), modals. |
| `--radius-pill` | `999px` | Gauges, segmented control, toggles. |

## Control sizes

| Token | Value | Usage |
|---|---|---|
| `--control-sm` | `32px` | Visible height of a compact button or segmented-control option. The interactive target still extends to 44 px (padding or an invisible hit area). |
| `--control-md` | `44px` | Standard button and field height: minimum touch target. |
| `--control-lg` | `56px` | Amount entry field, full-width button at the bottom of the screen. |
| `--icon-tile` | `40px` | Category icon tile in a row. |

## Layout sizes

| Token | Value | Usage |
|---|---|---|
| `--sidebar-width` | `240px` | Desktop sidebar, from the `lg` breakpoint. |
| `--content-max` | `1200px` | Widest content area, next to the sidebar. |
| `--content-narrow` | `560px` | Dialog width; a lone form. |
| `--card-min` | `280px` | Smallest column of a card grid. |
| `--topbar-height` | `56px` | Mobile and tablet top bar. |
| `--tabbar-height` | `64px` | Mobile and tablet bottom tab bar (plus the device's safe area). |

## Motion

| Token | Value | Usage |
|---|---|---|
| `--motion-fast` | `120ms` | Hover, colour and border changes. |
| `--motion-base` | `200ms` | Dialogs, sheets, menus and toasts appearing. |
| `--ease-out` | `cubic-bezier(0.2, 0.8, 0.2, 1)` | Every transition and entrance. |

## Shadows

| Token | Value | Usage |
|---|---|---|
| `--shadow-card` | light `0 1px 2px rgba(18,20,23,0.05)` · dark `none` | Cards at rest. Almost invisible: the border does the work. |
| `--shadow-pop` | light `0 8px 24px rgba(18,20,23,0.12), 0 2px 6px rgba(18,20,23,0.06)` · dark `0 8px 24px rgba(0,0,0,0.5)` | Menus, toasts, sheets: whatever floats above the content. |

## Tokens in CSS (ready to copy)

```css
:root, [data-theme="light"] {
  --bg: #f5f5f2;
  --surface: #ffffff;
  --surface-sunken: #ebebe6;
  --surface-inverse: #121417;
  --on-inverse: #f5f5f2;
  --on-inverse-muted: #9aa0a8;
  --border: #e3e3dc;
  --border-strong: #8a8f96;
  --ink: #121417;
  --ink-muted: #5a5f66;
  --ink-disabled: #a3a7ad;
  --accent: #121417;
  --accent-hover: #2b2f35;
  --on-accent: #ffffff;
  --highlight: #c8f04a;
  --on-highlight: #121417;
  --highlight-soft: #eef9c8;
  --positive: #0a7a45;
  --positive-soft: #e3f3ea;
  --negative: #c0391f;
  --negative-soft: #fbe7e3;
  --warning: #8f5e08;
  --warning-soft: #f8eed9;
  --focus: #1f5fd6;
  --chart-1: var(--highlight);
  --chart-2: #2c4a3e;
  --chart-3: #7f93a8;
  --chart-4: #c99a3c;
  --chart-5: #c9c9c1;
  --category-pine: #2c4a3e;
  --category-slate: #7f93a8;
  --category-ochre: #8f6418;
  --category-violet: #7a5ea8;
  --category-teal: #4e8a8a;
  --category-mauve: #a8637f;
  --scrim: rgba(18,20,23,0.4);
  --shadow-card: 0 1px 2px rgba(18,20,23,0.05);
  --shadow-pop: 0 8px 24px rgba(18,20,23,0.12), 0 2px 6px rgba(18,20,23,0.06);
}
[data-theme="dark"] {
  --bg: #0e0f11;
  --surface: #17191c;
  --surface-sunken: #202328;
  --surface-inverse: #f2f2ee;
  --on-inverse: #121417;
  --on-inverse-muted: #5a5f66;
  --border: #2a2d32;
  --border-strong: #6b717a;
  --ink: #f2f2ee;
  --ink-muted: #9aa0a8;
  --ink-disabled: #55595f;
  --accent: #f2f2ee;
  --accent-hover: #d9d9d3;
  --on-accent: #121417;
  --highlight: #c8f04a;
  --on-highlight: #121417;
  --highlight-soft: #2a3311;
  --positive: #4cc38a;
  --positive-soft: #13281d;
  --negative: #ff7a63;
  --negative-soft: #331512;
  --warning: #e8b04a;
  --warning-soft: #2e230d;
  --focus: #7aa7ff;
  --chart-1: var(--highlight);
  --chart-2: #7fb59c;
  --chart-3: #8fa6be;
  --chart-4: #d9ad55;
  --chart-5: #4a4e55;
  --category-pine: #7fb59c;
  --category-slate: #8fa6be;
  --category-ochre: #d9ad55;
  --category-violet: #b49bd8;
  --category-teal: #79c2bd;
  --category-mauve: #d496ad;
  --scrim: rgba(0,0,0,0.6);
  --shadow-card: none;
  --shadow-pop: 0 8px 24px rgba(0,0,0,0.5);
}
:root {
  --font-sans: Inter, system-ui, -apple-system, "Segoe UI", Roboto, sans-serif;
  --space-1: 4px;
  --space-2: 8px;
  --space-3: 12px;
  --space-4: 16px;
  --space-5: 20px;
  --space-6: 24px;
  --space-8: 32px;
  --space-12: 48px;
  --radius-sm: 6px;
  --radius-md: 12px;
  --radius-lg: 20px;
  --radius-xl: 28px;
  --radius-pill: 999px;
  --control-sm: 32px;
  --control-md: 44px;
  --control-lg: 56px;
  --icon-tile: 40px;
  --sidebar-width: 240px;
  --content-max: 1200px;
  --content-narrow: 560px;
  --card-min: 280px;
  --topbar-height: 56px;
  --tabbar-height: 64px;
  --motion-fast: 120ms;
  --motion-base: 200ms;
  --ease-out: cubic-bezier(0.2, 0.8, 0.2, 1);
}
.amount-xl { font: 600 40px/44px var(--font-sans); letter-spacing: -0.025em; font-variant-numeric: tabular-nums; }
.amount-lg { font: 600 28px/32px var(--font-sans); letter-spacing: -0.02em; font-variant-numeric: tabular-nums; }
.amount-md { font: 600 16px/22px var(--font-sans); font-variant-numeric: tabular-nums; }
.amount-sm { font: 500 13px/18px var(--font-sans); font-variant-numeric: tabular-nums; }
.title { font: 600 24px/30px var(--font-sans); letter-spacing: -0.015em; font-variant-numeric: tabular-nums; }
.title-lg { font: 600 24px/30px var(--font-sans); letter-spacing: -0.015em; font-variant-numeric: tabular-nums; }
@media (min-width: 1024px) { .title-lg { font: 600 28px/34px var(--font-sans); letter-spacing: -0.02em; } }
.heading { font: 600 16px/22px var(--font-sans); letter-spacing: -0.005em; font-variant-numeric: tabular-nums; }
.body { font: 400 15px/22px var(--font-sans); font-variant-numeric: tabular-nums; }
.label { font: 500 13px/18px var(--font-sans); font-variant-numeric: tabular-nums; }
.caption { font: 400 12px/16px var(--font-sans); font-variant-numeric: tabular-nums; }
.overline { font: 600 11px/14px var(--font-sans); letter-spacing: 0.06em; text-transform: uppercase; font-variant-numeric: tabular-nums; }
```


---

# Components

React 18. CSS class prefix: `sd-`. Styles only read the variables above. Every visible string and accessible name comes from the translation catalogue; components never embed copy.

## Button

Triggers an action. One `primary` button per screen or per card.

- `variant`: `primary` (`accent` background), `secondary` (`border-strong` outline), `ghost` (tertiary actions, toolbars), `highlight` (celebrate: confirming a goal; rare), `danger` (irreversible, always followed by a confirmation).
- `size`: `md` 44 px by default (touch target), `sm` 32 px visible height in dense lists (its tap target still extends to 44 px), `lg` 56 px for the full-width action at the bottom of the screen (`block`).
- `icon` left of the label. An icon-only button requires `aria-label`.
- `loading` disables the button and sets `aria-busy`. Use it while a bank request runs (sync, reconnect, adding an account) to prevent double clicks.
- Labels are verb + object: "Add an account", never "OK". The label wraps rather than truncating (German).

```ts
interface ButtonProps extends React.ButtonHTMLAttributes<HTMLButtonElement> {
  variant?: 'primary'|'secondary'|'ghost'|'highlight'|'danger';
  size?: 'sm'|'md'|'lg';
  icon?: IconName;
  iconRight?: IconName;
  loading?: boolean;
  block?: boolean
}
```

## Amount

Displays an amount formatted for the active locale, with tabular figures and a real minus sign.

- `size`: `xl` hero balance (one per screen), `lg` card header, `md` rows, `sm` deltas.
- In `xl`/`lg`, the minor units are in `ink-muted` (`on-inverse-muted` on an inverse card) so the eye reads the major units first. This applies wherever the locale puts the decimals.
- `signed` shows `+` and colours values > 0 in `positive` (income, gains). An ordinary expense stays in `ink`.
- `alertNegative` colours in `negative`: only for an overdraft, a penalty, overspending.
- `hidden` → `••••` with the currency symbol in its locale position (discreet mode), with an `aria-label`.
- **Money is integer minor units** everywhere, as in the backend: `value: 124035` with `currency: 'EUR'` is €1,240.35. The consumer passes that integer, never a float or a pre-formatted string. Conversion to major units happens only inside `formatAmount(value, { locale, signed, decimals, currency, digits })`, which is also exported for text.

```ts
interface AmountProps {
  value: number;           // integer minor units
  size?: 'xl'|'lg'|'md'|'sm';
  signed?: boolean;
  tone?: 'auto'|'neutral'|'positive'|'negative';
  alertNegative?: boolean;
  hidden?: boolean;
  currency: string;
  decimals?: number;
  className?: string
}
```

## Badge

A short label (1 to 3 words): category, status, delta.

- `tone`: `neutral` (categories), `positive`, `negative`, `warning`, `highlight` (goal reached; rare).
- Always a word or a signed number: colour never carries meaning alone. Use `dot` or `icon` as reinforcement.

```ts
interface BadgeProps {
  tone?: 'neutral'|'positive'|'negative'|'warning'|'highlight';
  icon?: IconName;
  dot?: boolean;
  children?: React.ReactNode
}
```

## Icon

The Solde icon set: 1.75 px stroke, 24 grid, round caps, `currentColor`.

- Sizes: 20 px in tiles and the tab bar, 18 px in buttons, 14–16 px in badges and metadata.
- Decorative by default (`aria-hidden`). Pass `label` (translated) if the icon alone carries the meaning.
- `Icon.names` lists the set. In-house, provisional drawing, to be replaced by a designed set once the brand is set.
- Directional icons (arrows, chevrons) mirror in right-to-left layouts if an RTL locale is ever added. EFIGS is all left-to-right.

```ts
interface IconProps {
  name: IconName;
  size?: number;
  strokeWidth?: number;
  label?: string;
  className?: string
}
```

## Card

A container for a single subject: `surface`, `border` outline, `radius-lg`, padding `space-4`.

- Optional `title` (heading style) and `action` (a discreet "See all" link, or a `Menu`). The header never wraps: a long title wraps on its own lines and the action keeps its place on the right.
- `inverse`: `surface-inverse` background, for a single hero card per screen (current account, bank card).
- Gap between cards: `space-4` on mobile, `space-6` on desktop. No card inside a card.

```ts
interface CardProps {
  title?: React.ReactNode;
  action?: string;
  onAction?: () => void;
  inverse?: boolean;
  style?: React.CSSProperties;
  className?: string;
  children?: React.ReactNode
}
```

## SegmentedControl

An exclusive choice between 2 to 4 views of the same data (period, type).

- `options`: strings or `{value, label}`. Use `value`/`onChange` to control it, `defaultValue` otherwise.
- `role="radiogroup"`. Provide `label`. Beyond 4 options, or when translated labels no longer fit, use a menu.

```ts
interface SegmentedControlProps {
  options: Array<string | { value: string; label: string }>;
  value?: string;
  defaultValue?: string;
  onChange?: (v: string) => void;
  label?: string
}
```

## Choice list

A list of named options, each a row that opens what it names: picking the bank to connect, a provider, a source. Use it where a segmented control would have too many options.

- A `ul.sd-choices` of `button.sd-choice` rows, never radios: the row is the action.
- Each row is at least `control-md` high, with a border, `radius-md`, the name on the left and a `chevron-right` on the right.
- Hover strengthens the border; keyboard focus shows the `focus` ring on the row.
- An optional `Badge` follows the name (a stability warning, for instance); the row's `aria-label` stays the plain name, so the badge is not read as part of it.
- A list step has no primary action of its own: `Cancel` closes, and the chosen row's screen offers `Back` to return.

```ts
<ul className="sd-choices" aria-label="Choose a bank">
  <li>
    <button type="button" className="sd-choice" aria-label="Fake Bank">
      <span className="sd-choice__body">
        <span className="sd-choice__name">Fake Bank</span>
        <Badge tone="warning">Experimental</Badge>
      </span>
      <Icon name="chevron-right" size={18} />
    </button>
  </li>
</ul>
```

## AmountField

Entry of an amount (default) or of text (`variant="text"`): budget limits, savings goals, manual entries.

- Amount: 56 px high, digits in `amount-lg` aligned right, `inputMode="decimal"`, currency in `ink-muted`.
- Accepts the active locale's decimal and grouping separators (`1,240.50` in en, `1 240,50` in fr, `1.240,50` in de).
- `hint` under the field (e.g. last month's spending in that category). `error` replaces it, in `negative`, and says how to fix it.
- The consumer owns the value (`value`/`onChange`) and the locale-aware parsing.

```ts
interface AmountFieldProps {
  label?: string;
  variant?: 'amount'|'text';
  value?: string;
  defaultValue?: string;
  onChange?: React.ChangeEventHandler<HTMLInputElement>;
  placeholder?: string;
  currency?: string;
  hint?: string;
  error?: string;
  icon?: IconName;
  style?: React.CSSProperties
}
```

## TransactionRow

One transaction in a list: icon tile (once transactions have categories, see Iconography), label, metadata, amount aligned right. In a `DataTable` it is one row.

- Negative `amount` = expense in `ink`. Positive = `+` in `positive`. `alert` for fees and penalties, in `negative`.
- `pending`: label and amount in `ink-muted`, metadata "Pending".
- `category` as a neutral badge. `onClick` makes the row interactive (button, `surface-sunken` hover).
- Merchant labels are cleaned by the consumer ("Carrefour Market", not "CB CARREFOUR 0211"). Merchant names are bank data: displayed as-is, never translated.

```ts
interface TransactionRowProps {
  label: string;
  amount: number;          // integer minor units
  currency: string;
  icon?: IconName;
  meta?: string;
  category?: string;
  note?: string;
  pending?: boolean;
  alert?: boolean;
  onClick?: () => void
}
```

## BalanceCard

The home hero card: over-title, `xl` balance, signed delta, actions, sync freshness.

- Built-in eye for discreet mode (hides balance and delta).
- `delta` → positive/negative badge with an arrow. `period` as a label ("vs October").
- `actions`: at most two buttons (primary + secondary).
- `syncedAt` is always set: it is the proof that the number is current.
- `inverse` for the card of a specific account.

```ts
interface BalanceCardProps {
  amount: number;          // integer minor units
  currency: string;
  label?: string;
  delta?: number;
  period?: string;
  actions?: React.ReactNode;
  syncedAt: string;
  hidden?: boolean;
  inverse?: boolean;
  style?: React.CSSProperties
}
```

## BudgetGauge

Progress of a category budget, with its state in words.

- < 80%: `highlight` gauge and "40% used".
- ≥ 80% (`warnAt`): `warning` and "Almost reached".
- > 100%: `negative`, full gauge and "Over by €22".
- What is left to spend and the days remaining (`daysLeft`) are more useful than the percentage: always show them.

```ts
interface BudgetGaugeProps {
  label: string;
  spent: number;           // integer minor units
  currency: string;
  digits: number;          // the API's minor_digits
  limit: number;
  icon?: IconName;
  warnAt?: number;
  daysLeft?: number;
  style?: React.CSSProperties
}
```

## CategoryBar

Spending breakdown as a stacked bar + legend with values, preferred over a pie chart.

- 5 categories maximum, sorted descending, the last one always "Other" (`chart-5`).
- Colours `chart-1` … `chart-5`, separated by 2 px so they stay distinct even at low contrast (the lime is 1.3:1 on white: the legend carries the values).
- `aria-label` generated from the items, in the active locale.

```ts
interface CategoryBarProps {
  items: Array<{ label: string; value: number; color?: 1|2|3|4|5 }>; // value: integer minor units
  currency: string;
  style?: React.CSSProperties
}
```

## Notice

A contextual message in the flow: upcoming direct debit, failed sync, goal reached.

- `tone`: `info`, `warning`, `negative` (announced with `role="alert"`), `positive`.
- A short bold title (`body`, weight 600, so it leads the sentence under it) + one sentence saying what to do. `action` for a link, or small buttons under the sentence (one `primary` at most, then `ghost`).
- One notice per screen. No notice for a trivial confirmation (prefer a toast).
- The one exception is the shell's own warning: when the server sends the session cookie over plain HTTP (`SOLDE_INSECURE_COOKIES=1`), a `warning` notice heads every screen, for every member, until the setting changes. It cannot be dismissed, it is not an alert, and it links to the self-hosting guide. Admins read which setting it is; members are told to ask their admin about HTTPS.
- The second shell notice is the bank banner: while a bank waits for its owner ("action required") or offers to switch to Enable Banking, a `warning` notice on every other screen names the bank and links to Banks. The Banks screen shows the detailed banners on each bank's card instead.
- Inside a card, a notice belongs to that card's subject (a bank's banners on its card): several can stack there, at most one per kind.

```ts
interface NoticeProps {
  tone?: 'info'|'warning'|'negative'|'positive';
  title?: string;
  action?: string;
  onAction?: () => void;
  children?: React.ReactNode
}
```

## TabBar

Main mobile navigation, 5 destinations maximum.

- Always icon + label. The active tab gets a `highlight` pill and `aria-current="page"`.
- Canonical order: Home, Transactions, Budgets, Savings, Profile. Today it holds Overview, Accounts, Transactions, Budgets and a "More" tab: the destinations the sidebar groups after them (Categories and Banks, plus Invitations for admins and API tokens) live in that `Menu`, which opens upwards. The tab's icon wears the active pill when the current screen is one of them.
- Labels are short in every EFIGS language. Check German, the longest, at 390 px.

```ts
interface TabBarProps {
  items: Array<{ value: string; label: string; icon: IconName }>;
  value?: string;
  defaultValue?: string;
  onChange?: (v: string) => void
}
```

## Select

A native `<select>` in a field frame, with the `chevron-down` icon drawn next to it (never CSS gradients). Same height, border and focus as a text field. In a table row the visible label is dropped and the select gets a translated `aria-label` ("Access for Bob Example").

## AppShell

The frame of every signed-in screen.

- From `lg`: a `surface` sidebar of `sidebar-width` with a `border` on its right: wordmark (links to the overview), household name in `caption`, the main navigation, then a "Household" group (Invitations for admins, API tokens), and at the bottom the member's name with a `Menu` holding "Sign out". The active item has a `surface-sunken` fill, `ink` text and a 4 px `highlight` bar on its left; the others are `ink-muted`. Items wrap, never truncate.
- Below `lg`: a top bar of `topbar-height` (wordmark, household name, member `Menu`) and a bottom `TabBar` of `tabbar-height` with four destinations plus a "More" `Menu` for the rest of the sidebar's destinations (icon + label, the active one on a `highlight` pill).
- Sign out is never a destination: it lives in the member menu.
- The skip link is the first focusable element. It sits above the viewport (`transform`) until focused, then slides in at the top left as a plain `accent` button, without a shadow.
- A toast region (`role="status"`) sits above the tab bar on mobile and at the bottom right from `lg`.
- The signed-in 404 renders inside the shell, so the navigation stays.

## PageHeader

Back link (optional, `ink-muted`, chevron), `title-lg`, then a subtitle line (badges or one sentence). Actions sit on the right from `md` and wrap under the title below: **at most one primary**, plus a `Menu` for secondary actions. A permanent state (view only) is a `Badge` with a `caption` in the subtitle line, not a `Notice`. When a list is empty, its primary action moves into the `EmptyState` and the header drops it: never two identical buttons on one screen.

## SummaryCard

The overview hero: an inverse card with an `overline`, one `amount-xl` total for the main currency, then one `amount-md` line per other currency. Totals are **never converted** between currencies. A caption counts the accounts in each total, and says how many are left out because their balance is unknown. No delta until there is a history.

## AccountCard

A `surface` card in a card grid, the whole card one link: type icon tile, name (`heading`, wraps), "type · currency · •••• 0189" in `caption`, the current balance in `amount-lg` (or "Balance unknown" in `ink-muted`), and the viewer's access as a `Badge` when they are not the owner. The grid ends with a dashed (`border-strong`) "Add an account" card, the only add action on that screen.

## DataTable

A full-width list of records in a flush card: a real `<table>` with a visually hidden `<caption>`.

- From `md`: column headers in `caption` `ink-muted`, rows at least 52 px, `border` separators, `surface-sunken` on hover for rows that link somewhere. Amounts are right-aligned `amount-md`.
- Below `md`: headers are hidden (still read by screen readers), each row folds into a block: the main cell on the first line, the others as `caption` lines, the amount on the right.
- Transactions are grouped by day: a sticky `overline` row ("Today", "Yesterday", "28 Oct") heads each group. A pending transaction says "Pending" in a `warning` badge, and its label and amount are `ink-muted`.
- Row actions go in a `Menu` in the last cell. A row just added flashes `highlight-soft` once.

## Dialog

Secondary creation and anything that needs focus (add a transaction, an account, an invitation, a token, give access, confirm a deletion, account details) opens in a dialog from a button, never as a form that is always on screen.

- Native `<dialog>` opened with `showModal()`: the page behind is inert, so focus stays inside. `Esc` and a click on the `scrim` close it (unless a request is running), and focus returns to the button that opened it.
- From `md`: centred, `content-narrow` wide, `surface`, `radius-xl`, `shadow-pop`, padding `space-6`. Below `md`: a **bottom sheet**, full width, top corners `radius-xl`, at most 90 % of the height, scrolling inside.
- Header: `heading` title (the dialog's `aria-labelledby`) and an icon-only close button (`aria-label` "Close"). Footer: the primary action last, a `ghost` "Cancel" before it.
- Focus starts on the first field (or the safest action of a confirmation). A confirmation is an `alertdialog` whose irreversible action is a `danger` button.
- A secret shown once (invitation link, API token) replaces the form inside the same dialog.

## Menu

A ghost icon button (`more`, `aria-label` "More actions for …") opening a `surface` menu with `shadow-pop`, `radius-md`. ARIA menu button pattern: `aria-haspopup="menu"`, `aria-expanded`, `role="menu"` and `menuitem`, arrows, `Home`/`End`, `Esc` (focus back on the button), closes on `Tab` and on a click outside. A destructive item is in `negative` and always leads to a confirmation dialog.

## EmptyState

Centred in its area, `space-12` above: an icon tile, a `heading`, one sentence that says what the screen is for, and **one** action. Never a second copy of the header's button.

## Skeleton

While a screen loads, grey `surface-sunken` blocks the shape of the content replace it (a balance, rows, or `radius-lg` card blocks for a column of cards such as Banks), with a visually hidden "Loading…" status. They pulse gently, and stay still under `prefers-reduced-motion`.

## Toast

A short confirmation after an action that closes its dialog ("Transaction added."): `surface-inverse`, `on-inverse`, `radius-md`, `shadow-pop`, announced politely (`role="status"`), gone after a few seconds. Never for errors: errors stay in the dialog, next to what failed.

`IconName` type: `plus`, `pencil`, `arrow-up-right`, `arrow-down-left`, `arrow-right-left`, `chevron-right`, `chevron-down`, `check`, `alert`, `info`, `eye`, `eye-off`, `home`, `grid`, `chart`, `card`, `piggy`, `cart`, `building`, `briefcase`, `train`, `bolt`, `search`, `user`, `users`, `clock`, `close`, `more`, `logout`, `key`.

Utility: `formatAmount(value, { locale, signed?, decimals?, currency, digits })` takes `value` in integer minor units, divides it by 10^digits, where `digits` is the currency's minor-unit count **as the server reports it** (`minor_digits` on accounts and transactions, from ISO 4217: 2 for EUR and HUF, 0 for JPY, 3 for IQD), then formats with `Intl.NumberFormat(locale, { style: 'currency', currency })`, passing `minimumFractionDigits` and `maximumFractionDigits` explicitly. Never take the digits from `Intl`: browsers follow CLDR, which disagrees with ISO 4217 for a few currencies (HUF, IQD, LBP, IRR, ALL), and amounts would be 100× off. A value that is not a safe integer renders as `—` instead of throwing; the server never sends one (amounts are limited to ±(2^53 − 1)). `decimals` only changes how many fraction digits are *displayed* (it sets both `minimumFractionDigits` and `maximumFractionDigits`, e.g. `decimals: 0` for "Over by €22"); the conversion from minor units always uses the currency's own scale. The formatter also replaces the `-` sign with `−` (U+2212) and uses `signDisplay: 'exceptZero'` when `signed`.


---

# Reference screen: Home (mobile, 390 px)

The reference home screen, assembled only from the components: greeting, balance card, alert, priority budget, recent transactions, tab bar.

Reading order: where I stand (balance) → what needs my attention (alert, budget) → what happened (recent).

Structure, top to bottom, gutter `space-4`, gap `space-4`:

1. Header: `title` "Hello {firstName}" + a `ghost` button with the `search` icon.
2. `BalanceCard`: balance, delta vs the previous month, "Sync now" (primary) and "Add account" (secondary) actions, sync freshness.
3. A warning `Notice` if a direct debit is due within 48 h.
4. `Card` "November budget" + "See all" action → `BudgetGauge` for the budget closest to its limit.
5. `Card` "Recent" + "See all" → 3 `TransactionRow`.
6. `TabBar`: Home, Transactions, Budgets, Savings, Profile.

---

# Reference screen: Overview (desktop, 1440 px)

What Solde shows today (M2: manual accounts, no bank sync, no budgets), at `/`, inside the `AppShell`:

1. Sidebar: wordmark, household name, Overview (active), Accounts, Banks, "Household": Invitations, API tokens; the member menu at the bottom.
2. `PageHeader`: "Overview", no action (adding an account lives in the grid).
3. `SummaryCard`: total of the visible accounts with a known balance, per currency, never converted.
4. "Accounts": an `AccountCard` grid ending with the dashed "Add an account" card.
5. "Latest transactions": the 8 most recent transactions across the visible accounts, the account name in `caption`.

On mobile the same column stacks under the top bar, with the tab bar at the bottom. With no account yet, the summary and the grid give way to one `EmptyState` that explains Solde reads accounts and never moves money.

The account screen follows the same frame: `PageHeader` (back to Accounts, badges, "Add a transaction" primary, a `Menu` with "Edit account" and sharing for owners, then details), an inverse balance strip (current balance as the hero, opening balance and this month's money in and out beside it), then the transactions `DataTable`. When the balance is unknown, the strip gives way to a plain card that says so and why; owners get a secondary "Set the balance" button there, which opens the edit dialog reduced to the opening balance, and others read that an owner can set it. Editing opens a dialog with the name and the opening balance only: the type, currency and IBAN never change.

---

# Screen: Banks

The member's own bank connections, at `/connections` (nobody else in the household sees them).

- `PageHeader`: "Banks", one sentence saying Solde reads and never moves money, and "Connect a bank" (primary) once a bank exists; with none, the `EmptyState` holds that action.
- One `Card` per bank, in a single column: the brand name, a `Badge` for the source (Direct or Enable Banking), a `warning` "Action required" badge when it waits, one line of status ("Last synced on …", "Syncing now.", "The last sync failed on …", "Not synced yet."), the automatic schedule in `caption` ("Automatic sync: Every 6 hours", or "Automatic sync is off."), then "Sync now" (`secondary`, `primary` when action is required; `loading` while a job runs) and a `Menu` with Settings and Disconnect (confirmed). A direct bank switched to Enable Banking has no "Sync now": a `caption` says it now syncs through Enable Banking and where to change it.
- Banks that reuse an Enable Banking application are grouped under the application's name (`label`, `ink-muted`), the others follow without a title. Groups sit `space-6` apart (`space-8` from `md`), cards `space-4`. The header adds "Manage applications" (`secondary`) before "Connect a bank" once the member has an application.
- Banners inside the card, in this order: the consent renewal notice, when the bank announced its consent or session ends within 14 days and nothing else waits (`info` "Consent for <bank> expires on <date>" from 14 days, `warning` from 3 days and on the last day, saying how much time is left); `warning` "<bank> needs you" when a sync waits for its owner; `warning` with "Answer the check" (`primary`, small) when a 2FA dialog was put aside; `info` "<bank>'s direct connection is broken" with "Switch to Enable Banking" (or "Connect Enable Banking" when the member has none yet) and "Not now". The source never changes without the member's click.
- "Connect a bank" is a `Dialog` in two steps. Step one is a choice list (`ul.sd-choices`, see "Choice list") of every connector the server offers: one row per connector, the brand name and a `warning` "Experimental" badge (announced as the row's description), one click opening that connector's declared setup flow. Step two shows the bank's name, the full "Experimental: this connection may change…" sentence for experimental connectors, "Choose another bank" (ghost, small, disabled while a request runs) and the connector's own flow; a `setup_flow` this build does not ship answers a negative `Notice` instead of a guessed form. A card banner's "Connect Enable Banking" opens the dialog straight on Enable Banking's flow.
  The generic flow renders the declared fields: secrets and `digits` masked (`digits` with a numeric keypad and a maximum length), optional fields marked "(optional)", and a `caption` saying the details are encrypted and never shown again. Known field names (username, password, PIN, application ID, private key, bank name and country) take their label from the catalogue; any other keeps the connector's English label. Enable Banking's flow offers a stored application in a `Select` (with "New application" last); a new one asks for its name, ID and key. Enable Banking's "Bank name" and "Bank country" are the ASPSP, not the application: once the application and its key are filled, the form loads the banks that application can use and offers country and bank selects (the bank fields stay hidden and "Connect" is disabled while it loads), with manual entry as a fallback. Connecting starts the first sync at once.
- Settings is a `Dialog`: a `SegmentedControl` for the source (direct connections only, the same choice as the card's badge) and the automatic schedule `Select` (off, every hour to every week).
- "Manage applications" is a `Dialog` listing the member's bank applications, separated by a `border` line: the name, how many banks use it, its creation date, then "Replace key" (`secondary`, small) and "Delete" (`danger`, small). Deleting is disabled while banks use it, with a `caption` saying why; otherwise it asks in place, in a `warning` notice. Replacing the key opens its fields in place, under an `info` notice that states the impact.
- The 2FA dialog opens over any screen as soon as the bank asks: the bank's name in the title, one sentence per kind (a code, an approval in the bank's app, or a consent page opened from a link, never on the member's behalf), a caption saying the bank waits five minutes, "Later" (ghost) and "Send" or "I approved it" (primary). After five minutes it closes by itself and the card asks for action. Trade Republic is the exception: its setup flow answers its own check inside the connect dialog (the same fields and copy), and "Later" defers it to the card's "Answer the check" banner instead of reopening the shared dialog.

---

# To do (out of current scope)

- Transactions, Budgets, Savings and Profile screens.
- Components: balance-over-time chart, language picker, discreet mode (eye) on the hero amounts.
- Logo and final icon set (the current set is provisional).
- Translation workflow: catalogue format, contributor tooling, and a German screenshot pass in CI. A pseudo-German pass (+40 %) exists for the bank screens (`pnpm --dir apps/web design:m3`, results in `docs/design/m3/`); it is run by hand, not in CI.
