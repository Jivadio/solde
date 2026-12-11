// SPDX-License-Identifier: AGPL-3.0-or-later
//! The bank's endpoints and the rules its links must obey.
//!
//! Everything here is documented in `docs/connectors/banque-postale/protocol.md`.
//! No endpoint is hard-coded from a page's `action` or `href` without checking
//! that it stays on the bank's own origin ([`resolve`]): a link the bank served
//! is untrusted input like any other.

use solde_connector_sdk::ConnectorError;
use solde_connector_sdk::http::Url;

/// The documents origin.
pub const ORIGIN: &str = "https://voscomptesenligne.labanquepostale.fr";

// A path and its query, as the bank serves them (§ 2, § 8).

/// The only supported entry point: it sets the WAF/SSO cookies and redirects
/// to the login form (§ 1).
pub const ENTRY: &str = "/voscomptes/canalXHTML/identif.ea?origin=particuliers";

/// The absolute entry URL the browser opens.
pub fn entry_url() -> String {
    format!("{ORIGIN}{ENTRY}")
}

/// The checking accounts synthesis (§ 8).
pub const SYNTHESIS_CHECKING: &str =
    "/voscomptes/canalXHTML/comptesCommun/synthese_ccp/afficheSyntheseCCP-synthese_ccp.ea";

/// The savings accounts synthesis (§ 8).
pub const SYNTHESIS_SAVINGS: &str =
    "/voscomptes/canalXHTML/comptesCommun/synthese_ep/afficheSyntheseEP-synthese_ep.ea";

/// How the checking statement path starts (§ 8).
pub const CHECKING_STATEMENT_PREFIX: &str = "/voscomptes/canalXHTML/CCP/releves_ccp/";
/// How the savings statement path starts (§ 8).
pub const SAVINGS_STATEMENT_PREFIX: &str = "/voscomptes/canalXHTML/CNE/releveCNE/";

/// The checking statement's `init` page, which renders the operations (§ 8).
/// The card's own link points at the menu page (`menuReleve-…`), never at this
/// one (measured live, 11 Dec 2026).
pub const CHECKING_STATEMENT: &str = "/voscomptes/canalXHTML/CCP/releves_ccp/init-releve_ccp.ea";
/// The savings statement's `init` page, which renders the operations (§ 8).
/// The card's own link points at the `frame` fallback page.
pub const SAVINGS_STATEMENT: &str = "/voscomptes/canalXHTML/CNE/releveCNE/init-releve_cne.ea";

/// The savings statement fallback, served when its `init` page answers `404`
/// (§ 8).
pub const SAVINGS_FRAME: &str = "/voscomptes/canalXHTML/CNE/releveCNE/frame-releve_cne.ea";

/// The login app every data page redirects to when the session is dead, and
/// the page a login stays on until it has left it (measured 11 Dec 2026).
pub const AUTH_APP_PREFIX: &str = "/auth/";

/// The locale announced to the bank. Labels come back in the account's own
/// language; this is a display preference, not data.
pub const LANGUAGE: &str = "fr-FR";

/// A bank path and query, resolved on the bank's origin.
pub fn url(path: &str) -> Result<Url, ConnectorError> {
    Url::parse(&format!("{ORIGIN}{path}"))
        .map_err(|_| ConnectorError::broken("cannot build a bank URL"))
}

/// Resolves a link or form target the bank served. Only the bank's own origin
/// is accepted (absolute on that origin, or root-relative); anything else is a
/// format change, never a navigation.
pub fn resolve(href: &str) -> Result<Url, ConnectorError> {
    let href = href.trim();
    let href = href.split('#').next().unwrap_or(href);
    let path = match href.strip_prefix(ORIGIN) {
        Some(rest) if rest.starts_with('/') => rest,
        Some(_) => return Err(ConnectorError::broken("the bank linked off its own origin")),
        None if href.starts_with('/') => href,
        None => return Err(ConnectorError::broken("the bank linked off its own origin")),
    };
    if path.starts_with("//") {
        // `//host` is a scheme-relative URL in disguise; no bank page links
        // that way.
        return Err(ConnectorError::broken("the bank linked off its own origin"));
    }
    url(path)
}

/// One query parameter of `url` (decoded).
pub fn query_param(url: &Url, name: &str) -> Option<String> {
    url.query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

/// Whether `url` is the checking statement endpoint.
pub fn is_checking_statement(url: &Url) -> bool {
    url.path().starts_with(CHECKING_STATEMENT_PREFIX)
}

/// Whether `url` is a savings statement endpoint (`init` or fallback).
pub fn is_savings_statement(url: &Url) -> bool {
    url.path().starts_with(SAVINGS_STATEMENT_PREFIX)
}

/// Whether `url` belongs to the login app, never to a data page.
pub fn is_login_app(url: &Url) -> bool {
    url.path().starts_with(AUTH_APP_PREFIX)
}

/// The product family an account's statement belongs to, read from its card
/// link (§ 9).
#[derive(Clone, Copy, PartialEq, Eq)]
enum StatementFamily {
    Checking,
    Savings,
}

/// The per-session coordinates of one account's operations, read from its card
/// link (§ 9).
///
/// The card links to the checking menu (`menuReleve-releve_ccp.ea`) or, for a
/// savings account, to the `frame` fallback (`frame-releve_cne.ea`) — never to
/// the `init` page that renders the table (measured live, 11 Dec 2026). Only
/// the search type and the per-session account UUID of that link are reused
/// ([`StatementRef::url`]); the UUID changes at every login, is never an
/// identity, and is never logged or persisted.
#[derive(Clone)]
pub struct StatementRef {
    family: StatementFamily,
    numero: String,
    type_recherche: String,
}

impl StatementRef {
    /// The coordinates of the card link `link`, or a clean format failure.
    pub fn from_link(link: &Url) -> Result<Self, ConnectorError> {
        let family = if is_checking_statement(link) {
            StatementFamily::Checking
        } else if is_savings_statement(link) {
            StatementFamily::Savings
        } else {
            return Err(ConnectorError::broken(
                "an account card links to an unknown statement",
            ));
        };
        let numero = query_param(link, "compte.numero")
            .filter(|value| is_account_token(value))
            .ok_or_else(|| {
                ConnectorError::broken("an account card links to a statement without its account")
            })?;
        let type_recherche = query_param(link, "typeRecherche")
            .filter(|value| is_search_type(value))
            .ok_or_else(|| {
                ConnectorError::broken(
                    "an account card links to a statement without its search type",
                )
            })?;
        Ok(Self {
            family,
            numero,
            type_recherche,
        })
    }

    /// Whether this account's operations live on the savings endpoint.
    pub fn is_savings(&self) -> bool {
        self.family == StatementFamily::Savings
    }

    /// Whether `url` carries this account's coordinates, whatever page of the
    /// statement it names. A pagination link must not pull another account's
    /// operations into this one.
    ///
    /// The comparison is lenient where the bank may vary its own encoding: the
    /// UUID is matched case-insensitively (the query is already decoded) and the
    /// search type numerically, so `05` still names search type `5`. Being
    /// strict here would silently drop a legitimate page of operations.
    pub fn matches(&self, url: &Url) -> bool {
        let same_account = query_param(url, "compte.numero")
            .is_some_and(|value| value.eq_ignore_ascii_case(&self.numero));
        let same_type = query_param(url, "typeRecherche")
            .and_then(|value| value.parse::<u32>().ok())
            == self.type_recherche.parse::<u32>().ok();
        same_account && same_type
    }

    /// The `init` page that renders this account's operations (§ 8).
    ///
    /// Both parts are validated by [`StatementRef::from_link`], so the query
    /// built here needs no escaping.
    pub fn url(&self) -> Result<Url, ConnectorError> {
        let path = match self.family {
            StatementFamily::Checking => CHECKING_STATEMENT,
            StatementFamily::Savings => SAVINGS_STATEMENT,
        };
        let mut url = url(path)?;
        url.set_query(Some(&format!(
            "compte.numero={}&typeRecherche={}",
            self.numero, self.type_recherche
        )));
        Ok(url)
    }
}

/// Whether `value` looks like the per-session account UUID the bank's statement
/// links carry (letters, digits and dashes, at most 64 characters).
fn is_account_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

/// Whether `value` is a `typeRecherche`, a short decimal (§ 8).
fn is_search_type(value: &str) -> bool {
    (1..=4).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_digit())
}

/// Whether `url` is one of the pages that render operations, never the menu a
/// card links to: the checking `init` page, or the savings `init` and `frame`
/// pages (§ 8).
pub fn is_operations_page(url: &Url) -> bool {
    url.path() == CHECKING_STATEMENT
        || url.path() == SAVINGS_STATEMENT
        || url.path() == SAVINGS_FRAME
}

/// The `frame` fallback of a savings statement, same query.
pub fn savings_frame(url: &Url) -> Result<Url, ConnectorError> {
    let mut fallback = url.clone();
    fallback.set_path(SAVINGS_FRAME);
    fallback.set_fragment(None);
    Ok(fallback)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_bank_origin_resolves() {
        assert_eq!(
            resolve("/voscomptes/canalXHTML/identif.ea?origin=particuliers")
                .expect("relative")
                .as_str(),
            format!("{ORIGIN}/voscomptes/canalXHTML/identif.ea?origin=particuliers")
        );
        assert!(
            resolve("https://voscomptesenligne.labanquepostale.fr/wsost/OstBrokerWeb/auth").is_ok()
        );
        for off in [
            "https://evil.invalid/login",
            "//evil.invalid/login",
            "http://voscomptesenligne.labanquepostale.fr/login",
            "javascript:alert(1)",
            "",
        ] {
            assert!(resolve(off).is_err(), "{off} must not resolve");
        }
    }

    #[test]
    fn the_query_round_trips_in_order() {
        let url = url("/a/b?compte.numero=1&typeRecherche=5&page=2").expect("url");
        assert_eq!(url.query(), Some("compte.numero=1&typeRecherche=5&page=2"));
        assert_eq!(query_param(&url, "typeRecherche").as_deref(), Some("5"));
        assert_eq!(query_param(&url, "missing"), None);
    }

    #[test]
    fn the_savings_fallback_keeps_the_query() {
        let init = url("/voscomptes/canalXHTML/CNE/releveCNE/init-releve_cne.ea?compte.numero=1")
            .expect("url");
        let frame = savings_frame(&init).expect("fallback");
        assert_eq!(frame.path(), SAVINGS_FRAME);
        assert_eq!(frame.query(), Some("compte.numero=1"));
        assert!(is_savings_statement(&frame));
        assert!(!is_checking_statement(&frame));
    }

    #[test]
    fn a_checking_card_link_is_rebuilt_on_the_init_page() {
        // The live card links to the menu page, which carries no operations
        // table (measured 11 Dec 2026).
        let link = url(
            "/voscomptes/canalXHTML/CCP/releves_ccp/menuReleve-releve_ccp.ea\
             ?compte.numero=11111111-1111-1111-1111-111111111111&typeRecherche=5",
        )
        .expect("link");
        let statement = StatementRef::from_link(&link).expect("coordinates");
        assert!(!statement.is_savings());
        let init = statement.url().expect("init page");
        assert_eq!(init.path(), CHECKING_STATEMENT);
        assert_eq!(
            init.query(),
            Some("compte.numero=11111111-1111-1111-1111-111111111111&typeRecherche=5")
        );
    }

    #[test]
    fn a_savings_card_link_is_rebuilt_on_the_init_page_not_the_frame() {
        let link = url("/voscomptes/canalXHTML/CNE/releveCNE/frame-releve_cne.ea\
             ?compte.numero=22222222-2222-2222-2222-222222222222&typeRecherche=15")
        .expect("link");
        let statement = StatementRef::from_link(&link).expect("coordinates");
        assert!(statement.is_savings());
        let init = statement.url().expect("init page");
        assert_eq!(init.path(), SAVINGS_STATEMENT);
        assert_eq!(
            init.query(),
            Some("compte.numero=22222222-2222-2222-2222-222222222222&typeRecherche=15")
        );
    }

    #[test]
    fn a_card_link_keeps_only_its_coordinates() {
        // A `page=` (or any other parameter) on the card link is not part of
        // the statement request: the rebuilt URL carries the two coordinates.
        let link = url(
            "/voscomptes/canalXHTML/CCP/releves_ccp/menuReleve-releve_ccp.ea\
             ?compte.numero=1&typeRecherche=5&page=2",
        )
        .expect("link");
        let statement = StatementRef::from_link(&link).expect("coordinates");
        assert_eq!(
            statement.url().expect("init page").query(),
            Some("compte.numero=1&typeRecherche=5")
        );
    }

    #[test]
    fn a_statement_link_without_its_coordinates_is_refused() {
        let overlong = format!(
            "/voscomptes/canalXHTML/CCP/releves_ccp/menuReleve-releve_ccp.ea\
             ?compte.numero={}&typeRecherche=5",
            "a".repeat(65)
        );
        for link in [
            "/voscomptes/canalXHTML/CCP/releves_ccp/menuReleve-releve_ccp.ea?typeRecherche=5",
            "/voscomptes/canalXHTML/CCP/releves_ccp/menuReleve-releve_ccp.ea\
             ?compte.numero=bad%20token&typeRecherche=5",
            "/voscomptes/canalXHTML/CCP/releves_ccp/menuReleve-releve_ccp.ea\
             ?compte.numero=1&typeRecherche=five",
            "/voscomptes/canalXHTML/comptesCommun/synthese_ccp/afficheSyntheseCCP-synthese_ccp.ea\
             ?compte.numero=1&typeRecherche=5",
            &overlong,
        ] {
            let link = url(link).expect("link");
            assert!(
                StatementRef::from_link(&link).is_err(),
                "{link} must not describe a statement"
            );
        }
    }
}
