//! Where the Banque Populaire platform lives, and which URLs the spike may call.
//!
//! The allow-list is the safety rule of the spike: every URL the bank hands
//! back (SAML `action`s, the consume URL) is checked before anything is sent,
//! so the SSO cookies never reach a host that was not vetted.

use solde_connector_sdk::http::Url;

/// The 12 regional banks of the identifier page: `(code, exact option text)`.
pub const REGIONS: [(&str, &str); 12] = [
    ("ALSACE_LORRAINE_CHAMPAGNE", "ALSACE LORRAINE CHAMPAGNE"),
    ("AQUITAINE_CENTRE_ATLANTIQUE", "AQUITAINE CENTRE ATLANTIQUE"),
    ("AUVERGNE_RHONE_ALPES", "AUVERGNE RHONE ALPES"),
    ("BOURGOGNE_FRANCHE_COMTE", "BOURGOGNE FRANCHE-COMTÉ"),
    ("BRED", "BRED"),
    ("GRAND_OUEST", "GRAND OUEST"),
    ("MEDITERRANEE", "MEDITERRANEE"),
    ("NORD", "NORD"),
    ("OCCITANE", "OCCITANE"),
    ("RIVES_DE_PARIS", "RIVES DE PARIS"),
    ("SUD", "SUD"),
    ("VAL_DE_FRANCE", "VAL DE FRANCE"),
];

/// The option text of a region code, `None` for an unknown code.
pub fn region_label(code: &str) -> Option<&'static str> {
    REGIONS
        .iter()
        .find(|(c, _)| *c == code)
        .map(|(_, label)| *label)
}

const LOGIN_URL: &str = "https://www.icgauth.banquepopulaire.fr/se-connecter/sso?service=cyber";
const AUTHORIZE_URL: &str = "https://www.as-ext-bad-ib.banquepopulaire.fr/api/oauth/v2/authorize";
const TOKEN_URL: &str = "https://www.as-ext-bad-ib.banquepopulaire.fr/api/oauth/v2/token";
const DATA_BASE: &str = "https://www.rs-ext-bad-ib.banquepopulaire.fr";
const DOMAIN_SUFFIX: &str = ".banquepopulaire.fr";

/// Hosts and URLs of one bank, and the rule that decides which URLs are allowed.
pub struct Site {
    pub login_url: String,
    pub authorize_url: Url,
    pub token_url: Url,
    pub data_base: Url,
    local_host: Option<String>,
}

impl Site {
    /// The real Banque Populaire platform.
    pub fn real() -> Self {
        let parse = |s: &str| Url::parse(s).expect("constant URL");
        Self {
            login_url: LOGIN_URL.to_owned(),
            authorize_url: parse(AUTHORIZE_URL),
            token_url: parse(TOKEN_URL),
            data_base: parse(DATA_BASE),
            local_host: None,
        }
    }

    /// A fake server on loopback, for the tests only: plain HTTP, that one host.
    pub fn local(base: &Url) -> Self {
        let join = |path: &str| base.join(path).expect("path joins");
        Self {
            login_url: join("/se-connecter/sso").to_string(),
            authorize_url: join("/api/oauth/v2/authorize"),
            token_url: join("/api/oauth/v2/token"),
            data_base: base.clone(),
            local_host: base.host_str().map(str::to_owned),
        }
    }

    /// Whether the spike is allowed to send anything to `url`.
    ///
    /// Real site: `https`, no user info, the default port, and a host under
    /// `banquepopulaire.fr` (never the apex, never a look-alike such as
    /// `evilbanquepopulaire.fr`). A local test site accepts only its own host.
    pub fn is_allowed(&self, url: &Url) -> bool {
        if !url.username().is_empty() || url.password().is_some() {
            return false;
        }
        let Some(host) = url.host_str() else {
            return false;
        };
        if let Some(local) = &self.local_host {
            return url.scheme() == "http" && host == local;
        }
        url.scheme() == "https"
            && url.port().is_none()
            && host.len() > DOMAIN_SUFFIX.len()
            && host.ends_with(DOMAIN_SUFFIX)
            && !host.starts_with('.')
    }

    /// Browser allow-list the driver enforces (suffix match, https only).
    pub fn driver_suffix(&self) -> &'static str {
        DOMAIN_SUFFIX
    }

    /// Whether this is the loopback test site.
    pub fn is_local(&self) -> bool {
        self.local_host.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allowed(url: &str) -> bool {
        Site::real().is_allowed(&Url::parse(url).expect("url"))
    }

    #[test]
    fn real_site_accepts_only_https_subdomains() {
        assert!(allowed("https://www.as-ext-bad-ib.banquepopulaire.fr/x"));
        assert!(allowed("https://www.icgauth.banquepopulaire.fr/y"));
        assert!(!allowed("http://www.banquepopulaire.fr/"));
        assert!(!allowed("https://banquepopulaire.fr/"));
        assert!(!allowed("https://evilbanquepopulaire.fr/"));
        assert!(!allowed("https://www.banquepopulaire.fr.evil.example/"));
        assert!(!allowed("https://user@www.banquepopulaire.fr/"));
        assert!(!allowed("https://www.banquepopulaire.fr:8443/"));
        assert!(!allowed("https://www.caisse-epargne.fr/"));
        assert!(!allowed("https://www.as-ext-bad-me.bpce.fr/"));
    }

    #[test]
    fn region_labels_cover_the_twelve_banks() {
        assert_eq!(REGIONS.len(), 12);
        assert_eq!(region_label("RIVES_DE_PARIS"), Some("RIVES DE PARIS"));
        assert_eq!(region_label("NOPE"), None);
    }
}
