# M3 design pass: bank screens

The design review of the Milestone 3 screens (issue #48): the Banks screen and
its cards, banners and dialogs, checked against [`DESIGN.md`](../../../DESIGN.md).
The screenshots below were taken after the fixes listed under
[Findings](#findings). The maintainer's visual check happens on the pull
request.

## How the captures are made

```sh
pnpm --dir apps/web exec playwright install chromium   # once
pnpm --dir apps/web design:m3
```

`design:m3` builds the web app into `apps/web/dist-design/`, then runs
[`apps/web/e2e/design-m3.capture.ts`](../../../apps/web/e2e/design-m3.capture.ts),
which rewrites every PNG in this folder. CI does not run it.

- **No server, no bank.** Playwright answers every request: the built app from
  `dist-design/`, the API from a script with fake data only
  ([`e2e/design/fixtures.ts`](../../../apps/web/e2e/design/fixtures.ts): the
  demo Fake Bank, an invented savings bank with a long name, the Doe family).
  No credential, code or key exists anywhere. The clock is frozen on
  20 November 2026, 10:30 in Paris, so dates and consent notices do not move.
- **Viewports**: `desktop` is 1440×900, `mobile` is 390×844 (touch). Screens
  are captured whole, by growing the window to the page so the mobile tab bar
  stays at the bottom; dialogs are captured as the window shows them.
- **Themes**: `light` and `dark`, from the browser's colour scheme, as the app
  follows it.
- **Locales**: `en` is English (`en-GB` formats). `de` uses German dates and
  amounts (`de-DE`) with **pseudo-German text**: the real `de` catalogue is not
  translated yet (it holds the English text), so it would say nothing about
  text expansion. The capture build swaps it for one generated from English
  ([`e2e/design/pseudo.ts`](../../../apps/web/e2e/design/pseudo.ts)): every
  word of four letters or more grows by about 40 % as one unbreakable word,
  like a German compound, with umlauts ("Cönnectung ä bänkun"). Brand names
  and bank data (bank, application and account names) stay as they are. It
  only exists in that build; the shipped app is unchanged.

## Index

Every state has eight files,
`<screen>-<state>-<viewport>-<theme>-<locale>.png`, with viewport `desktop` or
`mobile`, theme `light` or `dark`, locale `en` or `de`. For example
`banks-list-mobile-dark-de.png`.

| Screen | State | What it shows |
|---|---|---|
| `banks` | `empty` | No bank yet: the empty state holds "Connect a bank". |
| `banks` | `loading` | The connections are loading: card-shaped skeleton. |
| `banks` | `error` | The connections did not load: negative notice with "Try again". |
| `banks` | `unavailable` | The server runs without bank sync. |
| `banks` | `list` | Every kind of card: two Enable Banking banks grouped under their application (failed last sync with automatic sync off; never synced), a healthy direct bank, a direct bank syncing now, a direct bank switched to Enable Banking. "Manage applications" and "Connect a bank" in the header. |
| `banks` | `action-required` | "Action required" badge, the "<bank> needs you" banner and a primary "Sync now". |
| `banks` | `proposal-switch` | The direct connector is broken: "Switch to Enable Banking" and "Not now". |
| `banks` | `proposal-set-up` | The same, for a member without Enable Banking: "Connect Enable Banking". |
| `banks` | `consent-renewal` | The three renewal notices: D-14 (`info`), D-3 and D0 (`warning`). |
| `banks` | `2fa-waiting` | A 2FA dialog put aside with "Later": the "Answer the check" banner. |
| `banks` | `overview-banner` | The shell banner on another screen (Overview) while a bank needs its owner. |
| `challenge` | `one-time-code` | The 2FA dialog asking for a code. |
| `challenge` | `app-approval` | The 2FA dialog asking for an approval in the bank's app. |
| `challenge` | `redirect` | The 2FA dialog with the bank's consent page and the address to paste back. |
| `challenge` | `code-missing` | "Send" without a code: the field error, focus on the field. |
| `connect` | `direct` | "Connect a bank": the connector list, then the chosen connector's declared setup flow (bank name, experimental sentence, back, sign-in fields). |
| `connect` | `direct-errors` | The same after "Connect" with empty fields. |
| `connect` | `enable-banking-new` | Enable Banking without a stored application: application name, ID and the PEM picker. |
| `connect` | `enable-banking-banks` | Enable Banking reusing a stored application: its bank list loaded, a country chosen. |
| `connect` | `enable-banking-banks-failed` | The bank list did not load: negative notice and manual entry. |
| `settings` | `direct` | A direct bank's settings: source and automatic sync. |
| `disconnect` | `confirm` | The disconnect confirmation (`alertdialog`, `danger` action). |
| `applications` | `list` | Bank applications: one in use (deleting it is blocked, and says why), one unused. |
| `applications` | `rotate` | Replacing an application's key: the impact notice and the key fields. |
| `applications` | `delete` | Deleting an unused application: the confirmation in place. |

## Findings

Reviewed against `DESIGN.md`: spacing, typography, colours and contrast,
components, truncation and overflow with long German text, touch targets on
mobile, focus states and dark-mode tokens.

| # | Where | Finding | Resolution |
|---|---|---|---|
| 1 | Every `Notice` (bank banners, consent notices, errors) | The title was `label` (13 px, 500) above a `body` sentence (15 px): the "short bold title" read smaller and lighter than the text under it. | **Fixed.** The title is `body` at weight 600 (`.sd-notice__title`), so it leads. |
| 2 | Bank cards, mobile | A long bank name ("Sparkasse Musterstadt-Beispielhausen") pushed the "More actions" menu onto a line of its own, under the title, on the left. | **Fixed.** The card header no longer wraps: the title wraps (`overflow-wrap: anywhere`) and the action keeps its place on the right. |
| 3 | Bank cards | With automatic sync off, the card read "Automatic sync: Automatic sync off". | **Fixed.** It now says "Automatic sync is off." (new message `connections.schedule.captionOff`). |
| 4 | Connect a bank, bank applications | Enable Banking's "Application ID" and "Application private key (PEM)" labels came from the connector manifest, in English, so they could never be translated (they stayed English in pseudo-German). | **Fixed.** Both are now known credential fields with catalogue labels (`credentials.application_id`, `credentials.private_key`). |
| 5 | Bank applications dialog | Applications followed each other with nothing between them; with the key form open, the next application looked like part of it. | **Fixed.** A `border` line and `space-4` separate the applications. |
| 6 | Banks screen | The application group's name was a 12 px caption, and groups were as close to each other as cards inside a group: where a group ended was unclear. | **Fixed.** The group name is a `label`, and groups sit `space-6` apart (`space-8` from `md`), the section rhythm. |
| 7 | Banks screen, loading | The skeleton was three 48 px rows, not the shape of the cards that follow. | **Fixed.** A `cards` skeleton variant draws card-sized blocks. |
| 8 | Enable Banking cards | Every Enable Banking bank is titled "Enable Banking", and its source badge says it again; the bank itself is not named. | **Accepted for now.** The API does not return the bank (ASPSP) name: it lives in the sealed credential. Naming the card needs the server to keep that name in the clear, like `consent_valid_until`; that is a follow-up, not a design fix. The application group name tells the cards apart meanwhile. |
| 9 | Mobile dialogs (Connect a bank with Enable Banking) | The longest forms are taller than the sheet: "Connect" is reached by scrolling inside it. | **Accepted.** `DESIGN.md` caps sheets at 90 % of the height and scrolls inside; the fields come first in reading order. |
| 10 | Tab bar, mobile, German | Long labels wrap to two lines (hyphenated by the browser for `de`). | **Accepted.** Labels wrap, never truncate, as `DESIGN.md` asks; the targets keep 44 px. |
| 11 | Ghost `sm` buttons ("Paste the key instead", "Enter the bank by hand", "Not now") | Their text starts a little right of the fields' edge. | **Accepted.** The padding is the button's 44 px hit area, the same as every ghost button. |
| 12 | Bank applications, dark | A disabled `danger` "Delete" is close to an enabled one. | **Accepted.** It uses the shared disabled style, and the caption under it says why it cannot be deleted. |
| 13 | Focus, contrast, dark tokens | The first field (or the safe action) of each dialog takes the `focus` ring in both themes; notices, badges and buttons use their tokens in dark mode with no hard-coded colour. | No change needed. |
| 14 | Captures only | The first run left the last button clicked in its hover colour, and full-page mobile shots drew the fixed tab bar in the middle of the page. | **Fixed in the capture script** (the pointer moves away; the window grows to the page). Not an app issue. |

## Points

The `DESIGN.md` sections on `Notice`, `Card`, `Skeleton` and the Banks screen
now describe the patterns M3 introduced:

- card banners: consent renewal, action required, deferred check, proposal;
- banks grouped under their Enable Banking application;
- the connector picker and the setup flow each connector declares;
- the 2FA dialog, its "Later" deferral, and Trade Republic's own check;
- bank applications: reuse, key rotation and deletion.
