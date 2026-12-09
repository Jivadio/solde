// SPDX-License-Identifier: AGPL-3.0-or-later
//! Reads the bank's pages into the SDK's DTOs, and nothing else.
//!
//! Every marker here comes from `docs/connectors/banque-postale/protocol.md`
//! and is exercised by the fixtures. Nothing is guessed: a card whose product
//! is not listed, a row missing a cell, an amount without an explicit euro
//! marker or a page with no account card is a format change
//! ([`ConnectorError::Broken`]), never an empty or partial result that would
//! read as "this account is closed".

use solde_connector_sdk::http::Url;
use solde_connector_sdk::{
    AccountKind, ConnectorError, Currency, NaiveDate, RemoteAccount, RemoteAccountId,
    RemoteTransaction, TransactionStatus,
};

use crate::html;
use crate::protocol;

/// The login form, as served (§ 2).
pub struct LoginForm {
    /// The form's `action`, resolved on the bank origin.
    pub action: Url,
    hidden: Vec<(String, String)>,
    /// The ten keypad labels, in on-screen (DOM) order.
    keypad: Vec<char>,
}

impl LoginForm {
    /// The value the bank's own script would have written in `password`: one
    /// decimal digit per clicked DOM position (§ 2). `None` for anything that
    /// is not a six-digit code, so a malformed stored credential fails before
    /// the one authentication POST that must never be retried (§ 3).
    ///
    /// Labels and positions together reveal the code: callers must not log
    /// either.
    pub fn positions(&self, code: &str) -> Option<String> {
        if code.chars().count() != 6 {
            return None;
        }
        let mut positions = String::with_capacity(code.len());
        for digit in code.chars() {
            if !digit.is_ascii_digit() {
                return None;
            }
            let index = self.keypad.iter().position(|label| *label == digit)?;
            positions.push(char::from(b'0' + u8::try_from(index).ok()?));
        }
        Some(positions)
    }

    /// The form fields of the authentication POST: every hidden field as
    /// served, then the identifier, the keypad positions and the anti-fraud
    /// flag the bank's script sets (§ 3).
    pub fn fields(&self, username: &str, password: &str) -> Vec<(String, String)> {
        let mut fields: Vec<(String, String)> = self
            .hidden
            .iter()
            .filter(|(name, _)| !matches!(name.as_str(), "username" | "password" | "cltName"))
            .cloned()
            .collect();
        fields.push(("username".to_owned(), username.to_owned()));
        fields.push(("password".to_owned(), password.to_owned()));
        fields.push(("cltName".to_owned(), "1".to_owned()));
        fields
    }
}

/// An account card read from a synthesis page, with the statement link the
/// session must use for it. The link carries a per-session UUID: it is kept
/// in memory for this sync only, never as an identity (§ 9).
pub struct ParsedAccount {
    pub account: RemoteAccount,
    pub statement: Url,
}

/// Whether a page carries the login form (§ 7: a data read that lands back on
/// it means the session is dead).
pub fn is_login_form(page: &str) -> bool {
    page.contains("formAccesCompte")
}

/// Whether a page carries at least one account card.
pub fn has_account_card(page: &str) -> bool {
    !html::by_class(page, "div", "account-resume2020").is_empty()
}

/// Reads the login form of the entry page (§ 2).
pub fn login_form(page: &str) -> Result<LoginForm, ConnectorError> {
    let form = html::find_tags(page, "form")
        .into_iter()
        .find(|tag| html::attr(tag.attrs, "name") == Some("formAccesCompte"))
        .ok_or_else(|| ConnectorError::broken("the entry page has no login form"))?;
    let inner = html::contents(page, &form)
        .map(|(inner, _)| inner)
        .ok_or_else(|| ConnectorError::broken("the login form is never closed"))?;
    let action = match html::attr(form.attrs, "action") {
        Some(action) => protocol::resolve(&html::unescape(action))?,
        // The form always names its target; the documented one stands in for
        // a page that lost the attribute rather than failing a valid login.
        None => protocol::url(protocol::AUTH)?,
    };
    let hidden = html::find_tags(inner, "input")
        .into_iter()
        .filter(|tag| {
            html::attr(tag.attrs, "type").is_some_and(|kind| kind.eq_ignore_ascii_case("hidden"))
        })
        .filter_map(|tag| {
            let name = html::attr(tag.attrs, "name")?;
            let value = html::attr(tag.attrs, "value").unwrap_or_default();
            Some((html::unescape(name), html::unescape(value)))
        })
        .collect();
    let keypad: Vec<char> = html::find_tags(inner, "button")
        .into_iter()
        .filter(|tag| {
            html::attr(tag.attrs, "type").is_some_and(|kind| kind.eq_ignore_ascii_case("button"))
        })
        .filter_map(|tag| {
            let label = html::contents(inner, &tag).map(|(inner, _)| html::text(inner))?;
            let mut chars = label.chars();
            let digit = chars.next()?;
            if chars.next().is_some() || !digit.is_ascii_digit() {
                return None;
            }
            Some(digit)
        })
        .collect();
    let mut seen = [false; 10];
    for digit in &keypad {
        if let Some(index) = digit.to_digit(10) {
            seen[index as usize] = true;
        }
    }
    if keypad.len() != 10 || seen.iter().any(|found| !found) {
        return Err(ConnectorError::broken(
            "the login keypad is not the ten shuffled digits",
        ));
    }
    Ok(LoginForm {
        action,
        hidden,
        keypad,
    })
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
    let statement = protocol::resolve(&html::unescape(href))?;
    if !(protocol::is_checking_statement(&statement) || protocol::is_savings_statement(&statement))
    {
        return Err(ConnectorError::broken(
            "an account card links to an unknown statement",
        ));
    }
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
        .ok_or_else(|| ConnectorError::broken("an account card has no account number"))?;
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

/// The bank's displayed account number, normalized (whitespace removed), which
/// is the stable identity (§ 9). `None` for anything that is not the `N°`
/// number: a session UUID or a label must never become an id.
fn account_number(text: &str) -> Option<String> {
    let text = text.trim();
    let rest = text.strip_prefix('N').or_else(|| text.strip_prefix('n'))?;
    let compact: String = rest.chars().filter(|c| !c.is_whitespace()).collect();
    let digits = compact
        .strip_prefix('°')
        .or_else(|| compact.strip_prefix('º'))
        .or_else(|| compact.strip_prefix('o'))
        .unwrap_or(&compact);
    if digits.len() < 5 || digits.len() > 20 || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(digits.to_owned())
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
/// a comma decimal, and an explicit euro marker (§ 10). Anything else fails
/// closed: never default to EUR.
fn parse_amount(text: &str) -> Option<i64> {
    let text = text.trim();
    let lower = text.to_ascii_lowercase();
    let body = if let Some(rest) = text.strip_suffix('€') {
        rest
    } else if lower.ends_with("eur") {
        &text[..text.len() - "eur".len()]
    } else {
        return None;
    };
    let plain: String = body
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| if c == ',' { '.' } else { c })
        .collect();
    Currency::EUR.parse_minor(&plain)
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
/// the same endpoint (§ 10). The link is illustrative; the cap and the
/// strictly-increasing page number keep a wrong or hostile link from looping.
pub fn next_statement_page(page: &str, current: &Url) -> Option<Url> {
    let current_page = protocol::query_param(current, "page")
        .and_then(|page| page.parse::<u32>().ok())
        .unwrap_or(0);
    html::find_tags(page, "a").into_iter().find_map(|tag| {
        let href = html::attr(tag.attrs, "href")?;
        let url = protocol::resolve(&html::unescape(href)).ok()?;
        if url.path() != current.path() || url.query() == current.query() {
            return None;
        }
        let page = protocol::query_param(&url, "page")?.parse::<u32>().ok()?;
        (page > current_page).then_some(url)
    })
}

/// The `Continuer` target of the security notice (§ 4). The button is
/// script-rendered; the page also carries its target as `url_retour`.
pub fn continue_url(page: &str) -> Option<Url> {
    protocol::resolve(script_var(page, "url_retour")?).ok()
}

/// The mobile-approval polling URL of the waiting page: `PPH` (a base) plus
/// `URL_AF_POLLING` (§ 4).
pub fn waiting_poll_url(page: &str) -> Option<Url> {
    let base = script_var(page, "PPH")?;
    let path = script_var(page, "URL_AF_POLLING")?;
    protocol::resolve(&format!("{}{path}", base.trim_end_matches('/'))).ok()
}

/// The value of `var name = "..."` in an inline script, unescaped.
fn script_var<'a>(page: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!("var {name}");
    let mut at = 0;
    while let Some(found) = page[at..].find(&needle) {
        let start = at + found + needle.len();
        let rest = page[start..].trim_start();
        if let Some(rest) = rest.strip_prefix('=') {
            let rest = rest.trim_start();
            for quote in ['"', '\''] {
                if let Some(after) = rest.strip_prefix(quote)
                    && let Some(end) = after.find(quote)
                {
                    return Some(&after[..end]);
                }
            }
        }
        at = start;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEYPAD: &str = r#"<form name="formAccesCompte" method="post" action="/wsost/OstBrokerWeb/auth"><input type="hidden" name="urlbackend" value="%2Fa" /><input type="hidden" name="cv" value="true" /><input type="hidden" id="iscd" name="iscdName" value="0" /><input type="hidden" id="clt" name="cltName" value="0" /><input type="text" name="username" /><div data-tb-cvd-id="password"><div><button type="button">2</button><button type="button">7</button><button type="button">0</button><button type="button">4</button><button type="button">9</button><button type="button">1</button><button type="button">8</button><button type="button">5</button><button type="button">3</button><button type="button">6</button></div></div><button id="btnContinuer" type="button">Continuer</button><button type="submit">Se connecter</button></form>"#;

    const CARD: &str = r#"<div class="account-resume2020 account-resume--ccp"><h3 class="title"><a href="https://voscomptesenligne.labanquepostale.fr/voscomptes/canalXHTML/CCP/releves_ccp/init-releve_ccp.ea?compte.numero=11111111-1111-1111-1111-111111111111&amp;typeRecherche=5"><span class="pseudo-h3">Compte Bancaire </span><span>N&deg;&nbsp;000&#8239;00000001</span></a></h3><p class="amount-euro"><span class="lib sr-only">Solde </span>- 1&#8239;234,56&#8239;&euro;</p></div>"#;

    const STATEMENT: &str = r#"<table id="mouvementsTable"><tr class="row head"><th>Date</th></tr><tr class="row btn-full-lightbox"><td class="col label col-date"><span class="sorted-value">14/10/2026</span></td><td class="col label col-libelle">CARD PAYMENT BAKERY</td><td class="col montant col-montant"><span>- 3,50&#8239;&euro;</span></td><td class="col label col-montant-brut sr-only">-3.5</td></tr></table><a href="/voscomptes/canalXHTML/CCP/releves_ccp/init-releve_ccp.ea?compte.numero=1&amp;typeRecherche=5&amp;page=2">Older operations</a>"#;

    #[test]
    fn the_keypad_maps_a_code_to_its_positions() {
        let form = login_form(KEYPAD).expect("form");
        assert_eq!(form.positions("123456").as_deref(), Some("508379"));
        assert_eq!(form.positions("000000").as_deref(), Some("222222"));
        assert_eq!(form.positions("12345"), None, "six digits only");
        assert_eq!(form.positions("12345a"), None);
    }

    #[test]
    fn the_post_carries_hidden_fields_and_overrides_the_flags() {
        let form = login_form(KEYPAD).expect("form");
        let fields = form.fields("jane.doe", "508379");
        let find = |name: &str| {
            fields
                .iter()
                .find(|(field, _)| field == name)
                .map(|(_, value)| value.as_str())
        };
        assert_eq!(find("urlbackend"), Some("%2Fa"));
        assert_eq!(find("cv"), Some("true"));
        assert_eq!(find("iscdName"), Some("0"));
        assert_eq!(find("cltName"), Some("1"));
        assert_eq!(fields.iter().filter(|(n, _)| n == "cltName").count(), 1);
        assert_eq!(find("username"), Some("jane.doe"));
        assert_eq!(find("password"), Some("508379"));
    }

    #[test]
    fn a_page_without_the_keypad_is_broken() {
        assert!(login_form("<form name=\"formAccesCompte\"></form>").is_err());
        assert!(login_form("<p>maintenance</p>").is_err());
    }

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
            accounts[0].statement.query(),
            Some("compte.numero=11111111-1111-1111-1111-111111111111&typeRecherche=5")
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
        assert_eq!(account_number("11111111-1111-1111-1111-111111111111"), None);
    }

    #[test]
    fn a_cardless_page_or_an_unknown_product_is_broken() {
        assert!(parse_synthesis("<p>Le service est indisponible.</p>").is_err());
        let unknown = CARD.replace("Compte Bancaire", "Compte Titres");
        assert!(parse_synthesis(&unknown).is_err());
        assert!(parse_synthesis(&CARD.replace("00000001", "0000000a")).is_err());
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
        assert_eq!(parse_amount("850,00 £"), None, "never default to EUR");
        assert_eq!(parse_amount("850,00"), None, "a marker is required");
        assert_eq!(parse_amount("1 234,567 €"), None);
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

    #[test]
    fn the_next_page_must_advance_on_the_same_endpoint() {
        let first = protocol::url(
            "/voscomptes/canalXHTML/CCP/releves_ccp/init-releve_ccp.ea?compte.numero=1&typeRecherche=5",
        )
        .expect("url");
        let next = next_statement_page(STATEMENT, &first).expect("page 2");
        assert_eq!(next.query(), Some("compte.numero=1&typeRecherche=5&page=2"));
        let second = protocol::url(
            "/voscomptes/canalXHTML/CCP/releves_ccp/init-releve_ccp.ea?compte.numero=1&typeRecherche=5&page=2",
        )
        .expect("url");
        assert_eq!(next_statement_page(STATEMENT, &second), None);
        let off_origin = STATEMENT.replace(
            "/voscomptes/canalXHTML/CCP/releves_ccp/init-releve_ccp.ea",
            "https://evil.invalid/x.ea",
        );
        assert_eq!(next_statement_page(&off_origin, &first), None);
    }

    #[test]
    fn the_notice_and_waiting_scripts_are_read() {
        let notice = r#"<script>var url_retour = "/wsost/OstBrokerWeb/loginform?TAM_OP=login&phase=3b&cu=attenteAF";</script>"#;
        assert_eq!(
            continue_url(notice).map(|url| url.to_string()),
            Some(format!(
                "{}/wsost/OstBrokerWeb/loginform?TAM_OP=login&phase=3b&cu=attenteAF",
                protocol::ORIGIN
            ))
        );
        let waiting = r#"<script>var PPH = "https://voscomptesenligne.labanquepostale.fr/wsost";
var URL_AF_POLLING = "/OstBrokerWeb/loginform?TAM_OP=login&phase=3b&cu=attenteAF";</script>"#;
        assert!(waiting_poll_url(waiting).is_some());
        assert_eq!(waiting_poll_url("<p>no script</p>"), None);
        assert_eq!(continue_url("<script>var other = \"x\";</script>"), None);
    }

    #[test]
    fn the_session_markers_are_recognized() {
        assert!(is_login_form(KEYPAD));
        assert!(!is_login_form(STATEMENT));
        assert!(has_account_card(CARD));
        assert!(!has_account_card(STATEMENT));
    }
}
