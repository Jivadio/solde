// SPDX-License-Identifier: AGPL-3.0-or-later
//! Reads the bank's pages into the SDK's DTOs, and nothing else.
//!
//! Every marker here comes from `docs/connectors/banque-postale/protocol.md`
//! and is exercised by the fixtures. Nothing is guessed: a card whose product
//! is not listed, a row missing a cell, an amount without an explicit euro
//! marker or a page with no account card is a format change
//! ([`ConnectorError::Broken`]), never an empty or partial result that would
//! read as "this account is closed".

use solde_connector_sdk::crypto::{hex, sha256};
use solde_connector_sdk::http::Url;
use solde_connector_sdk::{
    AccountKind, ConnectorError, Currency, NaiveDate, RemoteAccount, RemoteAccountId,
    RemoteTransaction, TransactionStatus,
};

use std::collections::BTreeMap;

use crate::html;
use crate::protocol::{self, StatementRef};

/// An account card read from a synthesis page, with the statement coordinates
/// the session must use for it. The coordinates carry a per-session UUID: they
/// are kept in memory for this sync only, never as an identity (§ 9).
pub struct ParsedAccount {
    pub account: RemoteAccount,
    pub statement: StatementRef,
}

/// Whether a page carries the login form (§ 7: a data read that lands back on
/// it means the session is dead).
pub fn is_login_form(page: &str) -> bool {
    page.contains("formAccesCompte")
}

/// Whether a page is the login app's shell, served instead of a data page: the
/// Angular root the bank mounts for `/auth/` (measured 11 Dec 2026), never a
/// synthesis or a statement. Detected by markers only, never by content.
pub fn is_login_app_shell(page: &str) -> bool {
    page.contains("hj9-root") || (page.contains("polyfills-") && page.contains("type=\"module\""))
}

/// Whether a page carries at least one account card.
pub fn has_account_card(page: &str) -> bool {
    !html::by_class(page, "div", "account-resume2020").is_empty()
}

/// Reads every account card of a synthesis page (§ 9). A page without a
/// recognizable card is a format change, never an empty account list.
pub fn parse_synthesis(page: &str) -> Result<Vec<ParsedAccount>, ConnectorError> {
    let cards = html::by_class(page, "div", "account-resume2020");
    if cards.is_empty() {
        return Err(ConnectorError::broken(
            "the synthesis page lists no recognizable account",
        ));
    }
    cards.into_iter().map(parse_card).collect()
}

fn parse_card(card: &str) -> Result<ParsedAccount, ConnectorError> {
    let anchor = html::find_tags(card, "a")
        .into_iter()
        .next()
        .ok_or_else(|| ConnectorError::broken("an account card has no link"))?;
    let href = html::attr(anchor.attrs, "href")
        .ok_or_else(|| ConnectorError::broken("an account card link has no target"))?;
    // The card links to the checking menu or to the savings `frame` page, never
    // to the operations page: only its coordinates are reused (§ 9).
    let statement = StatementRef::from_link(&protocol::resolve(&html::unescape(href))?)?;
    let name = html::by_class(card, "span", "pseudo-h3")
        .into_iter()
        .next()
        .map(html::text)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| ConnectorError::broken("an account card has no product label"))?;
    let kind = product_kind(&name)
        .ok_or_else(|| ConnectorError::broken("an account card has an unknown product"))?;
    let number = html::by_tag(card, "span")
        .into_iter()
        .map(html::text)
        .find_map(|text| account_number(&text))
        // The rendered page may carry the number as the link's text rather
        // than in a span of its own: search the card's whole text too.
        .or_else(|| account_number(&html::text(card)));
    let Some(number) = number else {
        // Structural only: where the text sits and what it looks like, never a
        // value (a text length is enough to tell a masked number from a label).
        log_card_shape(card);
        return Err(ConnectorError::broken(
            "an account card has no account number",
        ));
    };
    let balance_cell = html::by_class(card, "p", "amount-euro")
        .into_iter()
        .next()
        .ok_or_else(|| ConnectorError::broken("an account card has no balance"))?;
    let balance = parse_amount(&html::text(without_leading_span(balance_cell)))
        .ok_or_else(|| ConnectorError::broken("an account card has an unreadable balance"))?;
    Ok(ParsedAccount {
        account: RemoteAccount::new(RemoteAccountId::new(number), kind, name, Currency::EUR)
            .with_balance_minor(Some(balance)),
        statement,
    })
}

/// Logs where an unreadable card keeps its text, in lengths and attribute
/// names only: enough to adapt the parser without a single account number,
/// label or amount reaching a log line.
fn log_card_shape(card: &str) {
    let spans = html::find_tags(card, "span");
    let shapes: Vec<String> = spans
        .iter()
        .take(14)
        .map(|span| {
            let inner = html::contents(card, span)
                .map(|(inner, _)| inner)
                .unwrap_or("");
            let text = html::text(inner);
            format!(
                "{{len={},digits={},n={},deg={},attrs={},shape={}}}",
                text.chars().count(),
                text.chars().any(|c| c.is_ascii_digit()),
                text.trim_start().starts_with(['N', 'n']),
                text.contains(['°', 'º']),
                attribute_names(span.attrs),
                text_shape(&text),
            )
        })
        .collect();
    let anchors = html::find_tags(card, "a");
    let anchor_shapes: Vec<String> = anchors
        .iter()
        .take(3)
        .map(|anchor| {
            let inner = html::contents(card, anchor)
                .map(|(inner, _)| inner)
                .unwrap_or("");
            let text = html::text(inner);
            format!(
                "{{len={},digits={},deg={},attrs={},shape={}}}",
                text.chars().count(),
                text.chars().any(|c| c.is_ascii_digit()),
                text.contains(['°', 'º']),
                attribute_names(anchor.attrs),
                text_shape(&text),
            )
        })
        .collect();
    let text = html::text(card);
    tracing::debug!(
        card_bytes = card.len(),
        text_len = text.chars().count(),
        degree = text.matches(['°', 'º']).count(),
        digits = text.chars().filter(char::is_ascii_digit).count(),
        spans = spans.len(),
        span_shapes = shapes.join(","),
        anchors = anchors.len(),
        anchor_shapes = anchor_shapes.join(","),
        "account card shape"
    );
}

/// The character classes of a text, never its values: the lengths of its digit
/// runs (whitespace does not split a number) plus the counts of spaces,
/// letters, masks and other punctuation. Enough to tell `N° 000 00000001` from a
/// masked number, without writing either down.
fn text_shape(text: &str) -> String {
    let mut lengths: Vec<usize> = Vec::new();
    let mut current = 0usize;
    let mut spaces = 0usize;
    let mut letters = 0usize;
    let mut masks = 0usize;
    let mut other = 0usize;
    for character in text.chars() {
        if character.is_ascii_digit() {
            current += 1;
        } else if character.is_whitespace() {
            // Whitespace does not split a number: `N° 000 00000001` is one run.
            spaces += 1;
        } else {
            if current > 0 {
                lengths.push(current);
                current = 0;
            }
            if character.is_alphabetic() {
                letters += 1;
            } else if matches!(character, '•' | '*' | '×' | 'x' | 'X') {
                masks += 1;
            } else {
                other += 1;
            }
        }
    }
    if current > 0 {
        lengths.push(current);
    }
    format!(
        "chars={},runs={},spaces={},letters={},masks={},other={}",
        text.chars().count(),
        lengths
            .iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join("+"),
        spaces,
        letters,
        masks,
        other,
    )
}

/// The attribute names of an opening tag, never their values.
fn attribute_names(attrs: &str) -> String {
    let bytes = attrs.as_bytes();
    let mut names: Vec<&str> = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        while index < bytes.len() && (bytes[index].is_ascii_whitespace() || bytes[index] == b'/') {
            index += 1;
        }
        let start = index;
        while index < bytes.len()
            && !bytes[index].is_ascii_whitespace()
            && bytes[index] != b'='
            && bytes[index] != b'/'
        {
            index += 1;
        }
        if index > start && names.len() < 6 {
            names.push(&attrs[start..index]);
        }
        while index < bytes.len() && !bytes[index].is_ascii_whitespace() {
            index += 1;
        }
    }
    names.join("|")
}

/// The bank's displayed account number, normalized (whitespace removed), which
/// is the stable identity (§ 9).
///
/// The displayed number is alphanumeric: it carries a letter key after the
/// digits (live: `N° 1234567Z890`). A stray `N` in a label only matches when a
/// degree sign follows, and the run must end on a word boundary, so a truncated
/// or malformed value is refused rather than shortened.
fn account_number(text: &str) -> Option<String> {
    let mut rest = text;
    while let Some(index) = rest.find(['N', 'n']) {
        let after = &rest[index + 1..];
        rest = after;
        let Some(after) = after.strip_prefix(['°', 'º']) else {
            continue;
        };
        // One number: digits, then an optional letter key (live: `1234567Z890`).
        // A space is accepted only between digit groups; a space followed by a
        // letter means the run has ended into a label, so this occurrence is
        // malformed rather than a truncated number.
        let mut number = String::new();
        let mut end = 0;
        let mut malformed = false;
        let mut characters = after.char_indices().peekable();
        while let Some(&(offset, character)) = characters.peek() {
            let digit = character.is_ascii_digit();
            let key = character.is_ascii_alphabetic() && !number.is_empty();
            if digit || key {
                number.push(character);
                end = offset + character.len_utf8();
                characters.next();
            } else if character.is_whitespace() {
                let mut lookahead = characters.clone();
                while let Some(&(_, next)) = lookahead.peek() {
                    if next.is_whitespace() {
                        lookahead.next();
                    } else {
                        break;
                    }
                }
                match lookahead.peek() {
                    Some(&(_, next)) if next.is_ascii_digit() => {
                        characters.next();
                    }
                    Some(&(_, next)) if next.is_ascii_alphabetic() => {
                        malformed = true;
                        break;
                    }
                    _ => break,
                }
            } else {
                break;
            }
        }
        if malformed {
            continue;
        }
        let boundary = after[end..]
            .chars()
            .next()
            .is_none_or(|character| !character.is_alphanumeric());
        if boundary && (5..=20).contains(&number.len()) {
            return Some(number);
        }
    }
    None
}

/// Maps a product label to the SDK account kind (§ 9). The subtype stays in
/// the name.
fn product_kind(label: &str) -> Option<AccountKind> {
    Some(match fold(label).as_str() {
        "compte bancaire" => AccountKind::Checking,
        "livret a"
        | "ldds"
        | "livret de developpement durable"
        | "livret de developpement durable et solidaire"
        | "livret d'epargne populaire"
        | "lep"
        | "compte sur livret"
        | "livret jeune"
        | "pel"
        | "plan d'epargne logement"
        | "cel"
        | "compte epargne logement" => AccountKind::Savings,
        _ => return None,
    })
}

/// Lower-cases and strips the French accents, and collapses punctuation to
/// single spaces, so a label is matched on its words, not its typography.
fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut after_space = true;
    for char in text.chars() {
        let char = match char {
            'À'..='Å' | 'à'..='å' => 'a',
            'Ç' | 'ç' => 'c',
            'È' | 'É' | 'Ê' | 'Ë' | 'è' | 'é' | 'ê' | 'ë' => 'e',
            'Ì' | 'Í' | 'Î' | 'Ï' | 'ì' | 'í' | 'î' | 'ï' => 'i',
            'Ñ' | 'ñ' => 'n',
            'Ò'..='Õ' | 'ò'..='õ' => 'o',
            'Ù' | 'Ú' | 'Û' | 'Ü' | 'ù' | 'ú' | 'û' | 'ü' => 'u',
            'Ý' | 'ý' | 'ÿ' => 'y',
            'Œ' | 'œ' => 'o',
            'Æ' | 'æ' => 'a',
            '\u{2018}' | '\u{2019}' | '`' | '\u{b4}' => '\'',
            other => other,
        };
        let char = char.to_ascii_lowercase();
        if char.is_alphanumeric() || char == '\'' {
            out.push(char);
            after_space = false;
        } else if !after_space {
            out.push(' ');
            after_space = true;
        }
    }
    out.trim().to_owned()
}

/// Drops a leading screen-reader `<span>` from a fragment (the balance cell
/// prefixes its amount with a hidden "Solde").
fn without_leading_span(fragment: &str) -> &str {
    let trimmed = fragment.trim_start();
    let offset = fragment.len() - trimmed.len();
    if let Some(tag) = html::next_tag(fragment, offset)
        && tag.name.eq_ignore_ascii_case("span")
        && let Some((_, end)) = html::contents(fragment, &tag)
    {
        return &fragment[end..];
    }
    fragment
}

/// Reads a statement page's rows (§ 10).
pub fn statement_rows(page: &str) -> Result<Vec<RemoteTransaction>, ConnectorError> {
    let Some(table) = html::by_id(page, "table", "mouvementsTable") else {
        if reads_as_empty(page) {
            return Ok(Vec::new());
        }
        return Err(ConnectorError::broken(
            "the statement page has no operations table",
        ));
    };
    html::by_class(table, "tr", "btn-full-lightbox")
        .into_iter()
        .map(parse_row)
        .collect()
}

fn parse_row(row: &str) -> Result<RemoteTransaction, ConnectorError> {
    let date_cell = one_cell(row, "col-date", "date")?;
    let label_cell = one_cell(row, "col-libelle", "label")?;
    let amount_cell = one_cell(row, "col-montant", "amount")?;
    let machine_cell = one_cell(row, "col-montant-brut", "machine amount")?;
    let date_text = html::by_class(date_cell, "span", "sorted-value")
        .into_iter()
        .next()
        .map(html::text)
        .ok_or_else(|| ConnectorError::broken("a statement row has no booking date"))?;
    let date = parse_date(&date_text)
        .ok_or_else(|| ConnectorError::broken("a statement row has an unreadable date"))?;
    let label = html::text(label_cell);
    if label.is_empty() {
        return Err(ConnectorError::broken("a statement row has no label"));
    }
    let amount = parse_amount(&html::text(amount_cell))
        .ok_or_else(|| ConnectorError::broken("a statement row has an unreadable amount"))?;
    let machine = parse_machine_amount(&html::text(machine_cell))
        .ok_or_else(|| ConnectorError::broken("a statement row has an unreadable amount"))?;
    if amount != machine {
        return Err(ConnectorError::broken(
            "a statement amount disagrees with its machine value",
        ));
    }
    Ok(RemoteTransaction::new(
        date,
        amount,
        Currency::EUR,
        label,
        TransactionStatus::Booked,
    ))
}

fn one_cell<'a>(row: &'a str, class: &str, what: &str) -> Result<&'a str, ConnectorError> {
    html::by_class(row, "td", class)
        .into_iter()
        .next()
        .ok_or_else(|| ConnectorError::broken(format!("a statement row has no {what} cell")))
}

/// Whether a page states, in words, that the period has no operations.
fn reads_as_empty(page: &str) -> bool {
    let text = fold(&html::text(page));
    text.contains("aucune operation")
        || text.contains("aucun mouvement")
        || text.contains("pas d'operation")
}

/// A `DD/MM/YYYY` booking date, for years 0000-9999.
fn parse_date(text: &str) -> Option<NaiveDate> {
    let mut parts = text.split('/');
    let day_text = parts.next()?;
    let month_text = parts.next()?;
    let year_text = parts.next()?;
    if parts.next().is_some()
        || day_text.len() != 2
        || month_text.len() != 2
        || year_text.len() != 4
    {
        return None;
    }
    let day: u32 = day_text.parse().ok()?;
    let month: u32 = month_text.parse().ok()?;
    let year: i32 = year_text.parse().ok()?;
    NaiveDate::from_ymd_opt(year, month, day)
}

/// A visible amount cell: a narrow no-break space as the thousand separator,
/// a comma decimal, and one explicit euro marker (§ 10). Anything else fails
/// closed: never default to EUR.
///
/// The marker may precede or follow the number, and the sign may be the
/// typographic minus the bank sometimes serves (`&minus;`, U+2212): the
/// reference implementation normalises both, and so does this parser. The
/// number itself stays strict: one leading sign at most, digits and one
/// decimal mark, so a cell can never be silently stitched back together.
fn parse_amount(text: &str) -> Option<i64> {
    let text = text.replace('\u{2212}', "-");
    let body = strip_currency(&text)?;
    let mut plain = String::with_capacity(body.len());
    for (index, character) in body
        .chars()
        .filter(|character| !character.is_whitespace())
        .enumerate()
    {
        match character {
            '0'..='9' => plain.push(character),
            ',' => plain.push('.'),
            // A sign only ever opens the number, and only once.
            '-' | '+' if index == 0 => plain.push(character),
            // Anything else — a second sign, a letter, a currency symbol, a
            // stray separator — means the cell is not one EUR amount.
            _ => return None,
        }
    }
    Currency::EUR.parse_minor(&plain)
}

/// `body` once its single currency marker was removed, or `None` when the cell
/// names no euro, names it twice, or puts the marker inside the digits.
///
/// A bare number never defaults to EUR, and a cell like `12€50 €` or
/// `12,50 EUR EUR` is a format change, not an amount to guess at.
fn strip_currency(text: &str) -> Option<String> {
    let trimmed = text.trim();
    let body = trimmed
        .strip_prefix('€')
        .or_else(|| trimmed.strip_suffix('€'))
        .or_else(|| strip_euro_word(trimmed, true))
        .or_else(|| strip_euro_word(trimmed, false))?;
    if body.contains('€') || contains_euro_word(body) {
        return None;
    }
    Some(body.to_owned())
}

/// `text` without a leading or trailing `EUR` word (case-insensitive).
fn strip_euro_word(text: &str, leading: bool) -> Option<&str> {
    const WORD: &str = "EUR";
    if leading {
        let head = text.get(..WORD.len())?;
        head.eq_ignore_ascii_case(WORD).then(|| &text[WORD.len()..])
    } else {
        let start = text.len().checked_sub(WORD.len())?;
        let tail = text.get(start..)?;
        tail.eq_ignore_ascii_case(WORD).then(|| &text[..start])
    }
}

/// Whether `text` still names the euro anywhere, which makes it a second
/// marker (or one inside the digits).
fn contains_euro_word(text: &str) -> bool {
    text.as_bytes()
        .windows(3)
        .any(|window| window.eq_ignore_ascii_case(b"EUR"))
}

/// The machine amount cell (`col-montant-brut`): dot decimal, no currency.
fn parse_machine_amount(text: &str) -> Option<i64> {
    let text = text.trim();
    if !text.contains('.') {
        return None;
    }
    Currency::EUR.parse_minor(text)
}

/// The next statement page, when the page carries an advancing `page=` link on
/// this account's operations (§ 10).
///
/// The link must name the same account coordinates and one of the pages that
/// render operations (`init`, or the savings `frame`), whichever endpoint the
/// current page came from: after a `frame` fallback the bank still links the
/// `init` page. A link that points at another account is never followed — its
/// rows would be booked on this one. The cap and the strictly-increasing page
/// number keep a wrong or hostile link from looping.
pub fn next_statement_page(page: &str, current: &Url, statement: &StatementRef) -> Option<Url> {
    let current_page = protocol::query_param(current, "page")
        .and_then(|page| page.parse::<u32>().ok())
        .unwrap_or(0);
    let mut chosen = None;
    let mut skipped = 0usize;
    for tag in html::find_tags(page, "a") {
        let Some(href) = html::attr(tag.attrs, "href") else {
            continue;
        };
        let Ok(url) = protocol::resolve(&html::unescape(href)) else {
            continue;
        };
        let Some(number) = protocol::query_param(&url, "page").and_then(|p| p.parse::<u32>().ok())
        else {
            continue;
        };
        if number > current_page && statement.matches(&url) && protocol::is_operations_page(&url) {
            chosen = Some(url);
            break;
        }
        skipped += 1;
    }
    if chosen.is_none() && skipped > 0 {
        // Never silent: a dropped page is a truncated statement, and the
        // reason (another account, a menu page, a stale number) is needed to
        // tell a format change from a page that simply has no successor.
        tracing::debug!(links = skipped, "statement pagination not followed");
    }
    chosen
}

/// Prefix of the connector's own transaction ids (`lbp` + algorithm version).
pub const STATEMENT_ID_PREFIX: &str = "lbp1:";

/// Fills a stable id for every booked statement row, keyed on the parts the
/// bank does not rewrite: the booking date, the signed amount and the currency
/// (§ 10).
///
/// La Banque Postale rewrites a label in place — a pending transfer's
/// `VIREMENT POUR M. …` becomes `VIREMENT DEBIT` — and an identity that
/// carried the label booked the same operation twice. Rows that share the key
/// (genuinely identical operations on one day) keep distinct ids through
/// `occurrence_index`, numbered in the order the bank returned them.
///
/// Rows dated after `last_complete_day` are dropped, as the SDK's synthesizer
/// does: an id-less day that is still in progress could renumber its twins on
/// the next sync.
pub fn synthesize_statement_ids(
    transactions: Vec<RemoteTransaction>,
    last_complete_day: NaiveDate,
) -> Vec<RemoteTransaction> {
    let mut occurrences: BTreeMap<String, u32> = BTreeMap::new();
    transactions
        .into_iter()
        .filter_map(|mut transaction| {
            if transaction.booking_date > last_complete_day {
                return None;
            }
            let key = statement_key(&transaction);
            let occurrence = occurrences.entry(key.clone()).or_insert(0);
            transaction.remote_id = Some(format!("{STATEMENT_ID_PREFIX}{key}"));
            transaction.occurrence_index = Some(*occurrence);
            *occurrence = occurrence.saturating_add(1);
            Some(transaction)
        })
        .collect()
}

/// `sha256(booking_date, amount, currency)`, hex, first 32 characters.
fn statement_key(transaction: &RemoteTransaction) -> String {
    let mut input = String::new();
    input.push_str(&transaction.booking_date.to_string());
    input.push('\u{1f}');
    input.push_str(&transaction.amount_minor.to_string());
    input.push('\u{1f}');
    input.push_str(transaction.currency.as_str());
    hex(&sha256(input.as_bytes()))[..32].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const CARD: &str = r#"<div class="account-resume2020 account-resume--ccp"><h3 class="title"><a href="https://voscomptesenligne.labanquepostale.fr/voscomptes/canalXHTML/CCP/releves_ccp/init-releve_ccp.ea?compte.numero=11111111-1111-1111-1111-111111111111&amp;typeRecherche=5"><span class="pseudo-h3">Compte Bancaire </span><span>N&deg;&nbsp;000&#8239;00000001</span></a></h3><p class="amount-euro"><span class="lib sr-only">Solde </span>- 1&#8239;234,56&#8239;&euro;</p></div>"#;

    const STATEMENT: &str = r#"<table id="mouvementsTable"><tr class="row head"><th>Date</th></tr><tr class="row btn-full-lightbox"><td class="col label col-date"><span class="sorted-value">14/10/2026</span></td><td class="col label col-libelle">CARD PAYMENT BAKERY</td><td class="col montant col-montant"><span>- 3,50&#8239;&euro;</span></td><td class="col label col-montant-brut sr-only">-3.5</td></tr></table><a href="/voscomptes/canalXHTML/CCP/releves_ccp/init-releve_ccp.ea?compte.numero=1&amp;typeRecherche=5&amp;page=2">Older operations</a>"#;

    #[test]
    fn a_card_becomes_an_account_with_its_stable_number() {
        let accounts = parse_synthesis(CARD).expect("card");
        assert_eq!(accounts.len(), 1);
        let account = &accounts[0].account;
        assert_eq!(account.remote_id, RemoteAccountId::new("00000000001"));
        assert_eq!(account.kind, AccountKind::Checking);
        assert_eq!(account.name, "Compte Bancaire");
        assert_eq!(account.balance_minor, Some(-123_456));
        assert_eq!(account.currency, Currency::EUR);
        assert_eq!(account.iban, None);
        assert_eq!(
            accounts[0].statement.url().expect("statement").query(),
            Some("compte.numero=11111111-1111-1111-1111-111111111111&typeRecherche=5")
        );
    }

    #[test]
    fn the_card_links_are_rebuilt_on_the_statement_pages() {
        // Live (11 Dec 2026): the checking card links to the menu page and the
        // savings card to the `frame` page; the operations live on `init`.
        let checking = CARD.replace(
            "/voscomptes/canalXHTML/CCP/releves_ccp/init-releve_ccp.ea",
            "/voscomptes/canalXHTML/CCP/releves_ccp/menuReleve-releve_ccp.ea",
        );
        let statement = &parse_synthesis(&checking).expect("menu link")[0].statement;
        assert_eq!(
            statement.url().expect("statement").path(),
            protocol::CHECKING_STATEMENT
        );

        let savings = CARD
            .replace("Compte Bancaire", "Livret A")
            .replace(
                "/voscomptes/canalXHTML/CCP/releves_ccp/init-releve_ccp.ea",
                "/voscomptes/canalXHTML/CNE/releveCNE/frame-releve_cne.ea",
            )
            .replace("typeRecherche=5", "typeRecherche=15");
        let statement = &parse_synthesis(&savings).expect("frame link")[0].statement;
        assert!(statement.is_savings());
        assert_eq!(
            statement.url().expect("statement").path(),
            protocol::SAVINGS_STATEMENT
        );
    }

    #[test]
    fn only_the_displayed_number_becomes_an_id() {
        assert_eq!(
            account_number("N° 000 00000001").as_deref(),
            Some("00000000001")
        );
        assert_eq!(
            account_number("Nº 00000000002").as_deref(),
            Some("00000000002")
        );
        assert_eq!(
            account_number("n° 000 00000003").as_deref(),
            Some("00000000003")
        );
        assert_eq!(account_number("Nouveau solde 1 234,56"), None);
        assert_eq!(account_number("Compte Bancaire"), None);
        // The rendered card may carry the number as its link's text, after the
        // product label.
        assert_eq!(
            account_number("Compte Bancaire N° 000 00000004 - 1 234,56 €").as_deref(),
            Some("00000000004")
        );
        // The displayed number carries a letter key (live: N° 1234567Z890): it is
        // alphanumeric, never digits only.
        assert_eq!(
            account_number("N° 1234567Z890").as_deref(),
            Some("1234567Z890")
        );
        // A space inside a number only sits between digit groups; a space that
        // runs into a word is not a number at all (never a truncated id).
        assert_eq!(account_number("N° 1234567 Z 890"), None);
        assert_eq!(account_number("N° 000 Solde"), None);
        assert_eq!(account_number("N° 1234567Z890é"), None);
        assert_eq!(account_number("11111111-1111-1111-1111-111111111111"), None);
    }

    #[test]
    fn a_cardless_page_or_an_unknown_product_is_broken() {
        assert!(parse_synthesis("<p>Le service est indisponible.</p>").is_err());
        let unknown = CARD.replace("Compte Bancaire", "Compte Titres");
        assert!(parse_synthesis(&unknown).is_err());
        // A truncated number is a format change, not an account with no id.
        assert_eq!(
            account_number("Compte Bancaire N° 000  - 1 234,56 €"),
            None,
            "the truncated card text must not read as a number"
        );
        assert!(parse_synthesis(&CARD.replace("00000001", "")).is_err());
    }

    #[test]
    fn products_map_on_their_words() {
        for label in [
            "Livret A",
            "LDDS",
            "Livret de Développement Durable",
            "Livret d'Épargne Populaire",
            "LEP",
            "Compte sur Livret",
            "Livret Jeune",
            "PEL",
            "Plan d'Épargne Logement",
            "CEL",
            "Compte Épargne Logement",
        ] {
            assert_eq!(product_kind(label), Some(AccountKind::Savings), "{label}");
        }
        assert_eq!(product_kind("Compte Bancaire"), Some(AccountKind::Checking));
        assert_eq!(product_kind("Compte Titres"), None);
        assert_eq!(product_kind("Assurance Vie"), None);
    }

    #[test]
    fn amounts_and_dates_fail_closed() {
        assert_eq!(parse_amount("- 1 234,56 €"), Some(-123_456));
        assert_eq!(parse_amount("+ 2\u{202f}500,00\u{202f}€"), Some(250_000));
        assert_eq!(parse_amount("850,00 EUR"), Some(85_000));
        assert_eq!(parse_amount("850,00 eur"), Some(85_000));
        assert_eq!(parse_amount("€12,50"), Some(1_250), "the marker may lead");
        assert_eq!(parse_amount("1 234,56\u{a0}€"), Some(123_456), "NBSP");
        assert_eq!(
            parse_amount("\u{2212} 1 234,56 €"),
            Some(-123_456),
            "the bank's typographic minus is the sign, not an unreadable cell"
        );
        assert_eq!(parse_amount("850,00 £"), None, "never default to EUR");
        assert_eq!(parse_amount("850,00"), None, "a marker is required");
        assert_eq!(parse_amount("12,50 EUR chf"), None, "a second currency");
        assert_eq!(parse_amount("1 234,567 €"), None);
        // A wrongly placed or repeated marker is a format change, never an
        // amount stitched back together from its parts.
        assert_eq!(parse_amount("12€50 €"), None);
        assert_eq!(parse_amount("12,50 € HT"), None);
        assert_eq!(parse_amount("2EUR3"), None);
        assert_eq!(parse_amount("12,50 EUR EUR"), None);
        // One leading sign at most.
        assert_eq!(parse_amount("1+2,50 €"), None);
        assert_eq!(parse_amount("--12,50 €"), None);
        assert_eq!(parse_machine_amount("-850.0"), Some(-85_000));
        assert_eq!(parse_machine_amount("-850"), None);
        assert_eq!(parse_machine_amount("-850,0"), None);

        assert_eq!(
            parse_date("14/10/2026"),
            NaiveDate::from_ymd_opt(2026, 10, 14)
        );
        assert_eq!(parse_date("32/10/2026"), None);
        assert_eq!(parse_date("14/10/26"), None);
        assert_eq!(parse_date("14-10-2026"), None);
    }

    #[test]
    fn a_statement_row_is_read_and_its_machine_value_checked() {
        let rows = statement_rows(STATEMENT).expect("rows");
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].booking_date,
            NaiveDate::from_ymd_opt(2026, 10, 14).expect("date")
        );
        assert_eq!(rows[0].amount_minor, -350);
        assert_eq!(rows[0].label, "CARD PAYMENT BAKERY");
        assert_eq!(rows[0].status, TransactionStatus::Booked);
        assert_eq!(rows[0].remote_id, None, "the bank gives no row id");
        let disagreeing = STATEMENT.replace("-3.5", "-4.5");
        assert!(statement_rows(&disagreeing).is_err());
        assert!(statement_rows("<p>maintenance</p>").is_err());
    }

    #[test]
    fn only_an_explicit_message_reads_as_empty() {
        assert!(
            statement_rows("<p>Aucune opération sur la période sélectionnée.</p>")
                .expect("empty")
                .is_empty()
        );
        assert!(
            statement_rows("<table id=\"mouvementsTable\"><tr class=\"row head\"></tr></table>")
                .expect("header only")
                .is_empty()
        );
    }

    fn statement_row(date: &str, amount: i64, label: &str) -> RemoteTransaction {
        RemoteTransaction::new(
            parse_date(date).expect("date"),
            amount,
            Currency::EUR,
            label,
            TransactionStatus::Booked,
        )
    }

    #[test]
    fn a_rewritten_label_keeps_the_same_identity() {
        let day = NaiveDate::from_ymd_opt(2026, 10, 20).expect("day");
        let before = synthesize_statement_ids(
            vec![statement_row("14/10/2026", -85_000, "VIREMENT POUR M TEST")],
            day,
        );
        let after = synthesize_statement_ids(
            vec![statement_row("14/10/2026", -85_000, "VIREMENT DEBIT")],
            day,
        );
        assert_eq!(before[0].remote_id, after[0].remote_id);
        assert_eq!(before[0].occurrence_index, after[0].occurrence_index);
        assert_ne!(before[0].label, after[0].label, "only the label moved");
    }

    #[test]
    fn identical_operations_keep_distinct_ids() {
        let day = NaiveDate::from_ymd_opt(2026, 10, 20).expect("day");
        let rows = synthesize_statement_ids(
            vec![
                statement_row("13/10/2026", -350, "CARD PAYMENT BAKERY"),
                statement_row("13/10/2026", -350, "CARD PAYMENT BAKERY"),
                statement_row("13/10/2026", -351, "CARD PAYMENT OTHER"),
            ],
            day,
        );
        assert_eq!(rows[0].remote_id, rows[1].remote_id, "twins share a key");
        assert_eq!(rows[0].occurrence_index, Some(0));
        assert_eq!(rows[1].occurrence_index, Some(1));
        assert_ne!(rows[0].remote_id, rows[2].remote_id, "the amount keys it");
        assert_eq!(rows[2].occurrence_index, Some(0));
        assert!(
            rows[0]
                .remote_id
                .as_deref()
                .is_some_and(|id| id.starts_with(STATEMENT_ID_PREFIX)),
            "{:?}",
            rows[0].remote_id
        );
    }

    #[test]
    fn a_day_is_keyed_on_its_date_and_an_incomplete_one_is_dropped() {
        let last_complete = NaiveDate::from_ymd_opt(2026, 10, 15).expect("day");
        let rows = synthesize_statement_ids(
            vec![
                statement_row("16/10/2026", -350, "TODAY"),
                statement_row("15/10/2026", -350, "LAST COMPLETE"),
                statement_row("14/10/2026", -350, "THE DAY BEFORE"),
            ],
            last_complete,
        );
        assert_eq!(rows.len(), 2, "the truncated day is dropped");
        assert_ne!(rows[0].remote_id, rows[1].remote_id, "dates key rows");
        assert_eq!(rows[0].occurrence_index, Some(0));
        assert!(synthesize_statement_ids(Vec::new(), last_complete).is_empty());
    }

    #[test]
    fn the_next_page_must_advance_on_the_same_account() {
        let statement = StatementRef::from_link(
            &protocol::url(
                "/voscomptes/canalXHTML/CCP/releves_ccp/init-releve_ccp.ea\
                 ?compte.numero=1&typeRecherche=5",
            )
            .expect("link"),
        )
        .expect("coordinates");
        let first = protocol::url(
            "/voscomptes/canalXHTML/CCP/releves_ccp/init-releve_ccp.ea?compte.numero=1&typeRecherche=5",
        )
        .expect("url");
        let next = next_statement_page(STATEMENT, &first, &statement).expect("page 2");
        assert_eq!(next.query(), Some("compte.numero=1&typeRecherche=5&page=2"));
        let second = protocol::url(
            "/voscomptes/canalXHTML/CCP/releves_ccp/init-releve_ccp.ea?compte.numero=1&typeRecherche=5&page=2",
        )
        .expect("url");
        assert_eq!(next_statement_page(STATEMENT, &second, &statement), None);
        let off_origin = STATEMENT.replace(
            "/voscomptes/canalXHTML/CCP/releves_ccp/init-releve_ccp.ea",
            "https://evil.invalid/x.ea",
        );
        assert_eq!(next_statement_page(&off_origin, &first, &statement), None);
    }

    #[test]
    fn a_page_link_for_another_account_is_never_followed() {
        let statement = StatementRef::from_link(
            &protocol::url(
                "/voscomptes/canalXHTML/CCP/releves_ccp/init-releve_ccp.ea\
                 ?compte.numero=1&typeRecherche=5",
            )
            .expect("link"),
        )
        .expect("coordinates");
        let first = protocol::url(
            "/voscomptes/canalXHTML/CCP/releves_ccp/init-releve_ccp.ea?compte.numero=1&typeRecherche=5",
        )
        .expect("url");
        let other = STATEMENT.replace("compte.numero=1", "compte.numero=2");
        assert_eq!(next_statement_page(&other, &first, &statement), None);
    }

    #[test]
    fn a_pagination_link_matches_its_account_leniently() {
        // The bank may re-encode its own query: an upper-cased UUID or a padded
        // search type still names this account, and dropping the page would
        // silently truncate the statement.
        let statement = StatementRef::from_link(
            &protocol::url(
                "/voscomptes/canalXHTML/CCP/releves_ccp/init-releve_ccp.ea\
                 ?compte.numero=ab12&typeRecherche=5",
            )
            .expect("link"),
        )
        .expect("coordinates");
        let current = protocol::url(
            "/voscomptes/canalXHTML/CCP/releves_ccp/init-releve_ccp.ea?compte.numero=ab12&typeRecherche=5",
        )
        .expect("url");
        let page = STATEMENT.replace(
            "compte.numero=1&amp;typeRecherche=5&amp;page=2",
            "compte.numero=AB12&amp;typeRecherche=05&amp;page=2",
        );
        let next = next_statement_page(&page, &current, &statement).expect("page 2");
        assert_eq!(
            next.query(),
            Some("compte.numero=AB12&typeRecherche=05&page=2")
        );
    }

    #[test]
    fn a_frame_fallback_still_follows_its_init_pagination() {
        // The savings `init` answered 404 and the frame page was read; its
        // pagination link names `init`, which must still be followed.
        let statement = StatementRef::from_link(
            &protocol::url(
                "/voscomptes/canalXHTML/CNE/releveCNE/frame-releve_cne.ea\
                 ?compte.numero=3&typeRecherche=15",
            )
            .expect("link"),
        )
        .expect("coordinates");
        let frame = protocol::url(
            "/voscomptes/canalXHTML/CNE/releveCNE/frame-releve_cne.ea?compte.numero=3&typeRecherche=15",
        )
        .expect("url");
        let page = STATEMENT
            .replace(
                "/voscomptes/canalXHTML/CCP/releves_ccp/init-releve_ccp.ea",
                "/voscomptes/canalXHTML/CNE/releveCNE/init-releve_cne.ea",
            )
            .replace(
                "compte.numero=1&amp;typeRecherche=5",
                "compte.numero=3&amp;typeRecherche=15",
            );
        let next = next_statement_page(&page, &frame, &statement).expect("page 2");
        assert_eq!(
            next.path(),
            "/voscomptes/canalXHTML/CNE/releveCNE/init-releve_cne.ea"
        );
    }

    #[test]
    fn the_session_markers_are_recognized() {
        assert!(is_login_form(
            r#"<form name="formAccesCompte" action="/wsost/OstBrokerWeb/auth"></form>"#
        ));
        assert!(!is_login_form(STATEMENT));
        assert!(has_account_card(CARD));
        assert!(!has_account_card(STATEMENT));
    }
}
