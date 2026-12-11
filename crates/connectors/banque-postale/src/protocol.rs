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

/// The host the browser session's cookies are read for.
pub const HOST: &str = "voscomptesenligne.labanquepostale.fr";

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
}
