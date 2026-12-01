// SPDX-License-Identifier: AGPL-3.0-or-later
//! The HTTP side of the probe: the SDK's [`HttpClient`] plus what a browser
//! would add, kept visible on purpose.
//!
//! - a cookie jar (the SDK has none, by design): every request carries the
//!   cookies that match its host and path, every answer's `set-cookie` is kept;
//! - an allow-list: only `https://*.banquepopulaire.fr`, checked on every
//!   request and on every redirect target;
//! - redirects are followed **explicitly**, one hop at a time, and a caller
//!   can stop on a hop (the as-ext callback carries the code in its URL and is
//!   never loaded).

use solde_connector_sdk::LoginContext;
use solde_connector_sdk::http::{HttpClient, HttpConfig, HttpRequest, HttpResponse, Method, Url};

use crate::error::{Error, Result};
use crate::protocol;
use crate::session::Session;

/// Browser-like user agent: the bank's gateways answer browsers.
const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:128.0) Gecko/20100101 Firefox/128.0";

/// Most hops one navigation may take.
const MAX_REDIRECTS: usize = 10;

/// One redacted line of the transcript, for the report.
pub struct Step {
    pub name: String,
    pub status: Option<u16>,
    pub note: String,
}

pub struct BpClient {
    http: HttpClient,
    pub session: Session,
    pub steps: Vec<Step>,
}

/// Where an explicit navigation ended.
pub struct Landing {
    pub response: HttpResponse,
    /// The last URL requested (the one that answered `response`).
    pub url: Url,
    /// Set when the caller's `stop` matched a redirect target: that URL was
    /// not loaded.
    pub stopped_at: Option<Url>,
    pub hops: usize,
}

impl BpClient {
    pub fn new(session: Session) -> Result<Self> {
        let http = HttpClient::new(HttpConfig::live().with_user_agent(USER_AGENT))?;
        Ok(Self {
            http,
            session,
            steps: Vec::new(),
        })
    }

    pub fn note(&mut self, name: impl Into<String>, status: Option<u16>, note: impl Into<String>) {
        self.steps.push(Step {
            name: name.into(),
            status,
            note: note.into(),
        });
    }

    /// Sends a request that cannot trigger an SCA.
    pub async fn send(&mut self, request: HttpRequest) -> Result<HttpResponse> {
        let url = request.url().clone();
        let request = self.prepare(request)?;
        let response = self.http.send(request).await?;
        self.session.absorb(&url, &response);
        Ok(response)
    }

    /// Sends a request through the login context, which refuses an
    /// SCA-triggering request when nobody is there to answer.
    pub async fn send_in(
        &mut self,
        context: &LoginContext<'_>,
        request: HttpRequest,
    ) -> Result<HttpResponse> {
        let url = request.url().clone();
        let request = self.prepare(request)?;
        let response = context.send(&self.http, request).await?;
        self.session.absorb(&url, &response);
        Ok(response)
    }

    /// `GET url`, then follows `3xx` answers one by one while they stay on the
    /// allow-list. `stop` is asked about every redirect target first: when it
    /// says yes, the target is returned unloaded.
    pub async fn navigate(&mut self, url: Url, stop: impl Fn(&Url) -> bool) -> Result<Landing> {
        let mut current = url;
        let mut hops = 0;
        loop {
            let response = self
                .send(
                    HttpRequest::get(current.clone())
                        .header("accept", "text/html,application/json"),
                )
                .await?;
            if !(300..400).contains(&response.status()) {
                return Ok(Landing {
                    response,
                    url: current,
                    stopped_at: None,
                    hops,
                });
            }
            let location = response.header("location").ok_or_else(|| {
                Error::Protocol(format!(
                    "a {} redirect without a Location",
                    response.status()
                ))
            })?;
            let next = current
                .join(location)
                .map_err(|_| Error::Protocol("a redirect to an invalid URL".to_owned()))?;
            if stop(&next) {
                return Ok(Landing {
                    response,
                    url: current,
                    stopped_at: Some(next),
                    hops,
                });
            }
            if !protocol::host_allowed(&next) {
                return Err(Error::Stopped(format!(
                    "a redirect left the allow-list (to {}): not followed",
                    next.host_str().unwrap_or("an unknown host")
                )));
            }
            hops += 1;
            if hops > MAX_REDIRECTS {
                return Err(Error::Protocol(format!(
                    "more than {MAX_REDIRECTS} redirects"
                )));
            }
            current = next;
        }
    }

    /// Checks the host, then adds the cookies of the jar.
    fn prepare(&self, request: HttpRequest) -> Result<HttpRequest> {
        let url = request.url();
        if !protocol::host_allowed(url) {
            return Err(Error::Stopped(format!(
                "{} {} is outside the allow-list (https://*.banquepopulaire.fr)",
                method_name(request.method()),
                url.host_str().unwrap_or("an unknown host")
            )));
        }
        Ok(match self.session.cookie_header(url) {
            Some(cookies) => request.header("cookie", &cookies),
            None => request,
        })
    }
}

fn method_name(method: Method) -> &'static str {
    method.as_str()
}

/// Parses a URL the probe built or the bank sent.
pub fn url(text: &str) -> Result<Url> {
    Url::parse(text).map_err(|_| Error::Protocol("an invalid URL".to_owned()))
}

/// The value of one query parameter. Never print it.
pub fn query_param(url: &Url, name: &str) -> Option<String> {
    url.query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

/// Path only, with identifier-looking segments redacted: safe for the report.
pub fn shown(url: &Url) -> String {
    format!(
        "{}{}",
        url.host_str().unwrap_or_default(),
        solde_connector_sdk::http::redact_path(url.path())
    )
}
