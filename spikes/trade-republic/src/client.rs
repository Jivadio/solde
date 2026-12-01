// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Trade Republic web client, reduced to what the spike needs: log in,
//! refresh the session, open a WebSocket.
//!
//! It goes through the SDK's [`HttpClient`] and [`LoginContext`] on purpose:
//! the probe then measures the contract the real connector will use, not a
//! parallel implementation.

use std::time::Duration;

use serde_json::json;
use solde_connector_sdk::http::{HttpClient, HttpConfig, HttpRequest, HttpResponse, Url};
use solde_connector_sdk::{Challenge, ChallengeResponse, CredentialSet, Interaction, LoginContext};

use crate::error::{Error, Result};
use crate::protocol::{self, API_HOST, APP_VERSION, LoginProcess, LoginStart};
use crate::session::Session;
use crate::ws_session::WsSession;

/// One redacted line of the login transcript, for the report.
pub struct Step {
    pub name: &'static str,
    pub status: Option<u16>,
    pub note: String,
}

pub struct TrClient {
    http: HttpClient,
    pub session: Session,
    locale: String,
    app_version: String,
    /// Cached `X-TR-Device-Info` value.
    device: String,
    /// Which endpoint the last `refresh` used, for the transcript.
    pub refresh_method: &'static str,
    pub steps: Vec<Step>,
}

impl TrClient {
    pub fn new(session: Session, locale: &str, timezone: &str) -> Result<Self> {
        let http = HttpClient::new(HttpConfig::live().with_user_agent(protocol::USER_AGENT))?;
        Ok(Self {
            http,
            session,
            locale: locale.to_owned(),
            app_version: std::env::var("TR_APP_VERSION")
                .ok()
                .filter(|version| !version.trim().is_empty())
                .unwrap_or_else(|| APP_VERSION.to_owned()),
            device: protocol::device_info(locale, timezone),
            refresh_method: "none",
            steps: Vec::new(),
        })
    }

    /// Phone number and PIN, then whichever second factor the account uses.
    pub async fn login(&mut self, phone: &str, pin: &str, io: &dyn Interaction) -> Result<()> {
        let request = self
            .login_headers(HttpRequest::post(self.api("/api/v2/auth/web/login")?))
            .json(&json!({ "phoneNumber": phone, "pin": pin }))?;
        // The login call is the SCA trigger, so it goes through the context.
        let request = self.with_cookies(request).triggers_sca();
        let context = LoginContext::interactive(
            io,
            CredentialSet::new().with("phone", phone).with("pin", pin),
        );
        let response = context.send(&self.http, request).await?;
        self.session.absorb(&response);
        let status = response.status();
        let start: LoginStart = response.json()?;
        self.steps.push(Step {
            name: "POST /api/v2/auth/web/login",
            status: Some(status),
            note: format!(
                "{}, {} cookie(s) after the call",
                describe_start(&start),
                self.session.cookie_count()
            ),
        });
        let process_id = start
            .process_id
            .clone()
            .ok_or_else(|| Error::Protocol("the login answer carries no process id".to_owned()))?;

        let process = self.login_process(&process_id).await?;
        self.steps.push(Step {
            name: "GET /api/v2/auth/web/login/processes/{id}",
            status: None,
            note: describe_process(&process),
        });

        if process.needs_authenticator() {
            let answer = context
                .challenge(Challenge::Otp {
                    label: "Authenticator code for Trade Republic".to_owned(),
                })
                .await?;
            let code = match answer {
                ChallengeResponse::Code(code) => code,
                _ => {
                    return Err(Error::Protocol(
                        "the challenge answered something other than a code".to_owned(),
                    ));
                }
            };
            let url = self.api(&format!(
                "/api/v2/auth/web/login/processes/{process_id}/authenticator-verification"
            ))?;
            let request = self
                .login_headers(HttpRequest::post(url))
                .json(&json!({ "code": code.expose() }))?;
            let request = self.with_cookies(request);
            let response = self.send(request).await?;
            let status = response.status();
            if !response.is_success() {
                return Err(Error::Protocol(format!(
                    "the authenticator code was refused (status {status})"
                )));
            }
            self.steps.push(Step {
                name: "POST .../authenticator-verification",
                status: Some(status),
                note: "code accepted".to_owned(),
            });
        } else {
            context
                .challenge(Challenge::AppValidation {
                    label: "Confirm the login in the Trade Republic app".to_owned(),
                })
                .await?;
        }

        self.await_confirmation(&process_id).await?;

        // Proves the cookies authenticate before the spike relies on them.
        let status = self.refresh().await?;
        self.steps.push(Step {
            name: "session refresh",
            status: Some(status),
            note: format!(
                "{} via {}, {} cookie(s) held",
                if status == 200 {
                    "the session authenticates"
                } else {
                    "the session does not authenticate"
                },
                self.refresh_method,
                self.session.cookie_count()
            ),
        });
        if status != 200 {
            return Err(Error::Protocol(format!(
                "the login completed but the session answers status {status} ({} cookie(s) held)",
                self.session.cookie_count()
            )));
        }
        self.session.mark_logged_in();
        Ok(())
    }

    /// Refreshes the session the way the current frontend does.
    ///
    /// With a refresh token (`tr_refresh`), a device cookie (`tr_device`) and a
    /// subject (`sub` from `tr_claims`), the canonical call is
    /// `POST /api/v2/auth/web/session` with `{"subjectId": sub}`, which issues
    /// the short-lived `tr_session` the WebSocket needs. The older
    /// `GET /api/v1/auth/web/session` (pytr) stays as a fallback.
    pub async fn refresh(&mut self) -> Result<u16> {
        if self.session.cookie("tr_refresh").is_some()
            && let Some(subject) = self.session.subject()
        {
            let request = HttpRequest::post(self.api("/api/v2/auth/web/session")?)
                .json(&json!({ "subjectId": subject }))?;
            let response = self.send(request).await?;
            self.refresh_method = "POST /api/v2/auth/web/session";
            return Ok(response.status());
        }
        let response = self
            .send(HttpRequest::get(self.api("/api/v1/auth/web/session")?))
            .await?;
        self.refresh_method = "GET /api/v1/auth/web/session";
        Ok(response.status())
    }

    /// Opens the cookie-authenticated WebSocket.
    pub async fn connect(&self) -> Result<WsSession> {
        let cookies = self.session.cookie_header().ok_or_else(|| {
            Error::Usage("the saved session has no cookies: run `tr-spike login`".to_owned())
        })?;
        WsSession::open(&cookies, &self.locale).await
    }

    /// `GET /api/v2/auth/account`: the account settings. Only the securities
    /// account number is read, and it is never printed.
    pub async fn securities_account_number(&mut self) -> Result<Option<String>> {
        let response = self
            .send(HttpRequest::get(self.api("/api/v2/auth/account")?))
            .await?;
        if !response.is_success() {
            return Err(Error::Protocol(format!(
                "the account settings answered status {}",
                response.status()
            )));
        }
        let settings: serde_json::Value = response.json()?;
        Ok(settings
            .get("securitiesAccountNumber")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned))
    }

    /// Sends a request with the session cookies, and keeps the cookies it sets.
    ///
    /// The SDK's `HttpClient` has no cookie jar on purpose, so the client plays
    /// the browser: every call carries the jar accumulated so far. Without it
    /// the login confirmation is not bound to this client and the session
    /// endpoint answers `401`.
    pub async fn send(&mut self, request: HttpRequest) -> Result<HttpResponse> {
        let request = self.with_cookies(request);
        let response = self.http.send(request).await?;
        self.session.absorb(&response);
        Ok(response)
    }

    /// Adds the `cookie` header when the session has cookies.
    fn with_cookies(&self, request: HttpRequest) -> HttpRequest {
        match self.session.cookie_header() {
            Some(cookies) => request.header("cookie", &cookies),
            None => request,
        }
    }

    fn login_headers(&self, request: HttpRequest) -> HttpRequest {
        request
            .header("accept-language", &self.locale)
            .header("x-tr-device-info", &self.device)
            .header("x-tr-app-version", &self.app_version)
            .header("x-tr-platform", protocol::PLATFORM)
    }

    fn api(&self, path: &str) -> Result<Url> {
        Url::parse(&format!("{API_HOST}{path}"))
            .map_err(|_| Error::Protocol(format!("invalid API path {path}")))
    }

    async fn login_process(&mut self, process_id: &str) -> Result<LoginProcess> {
        let url = self.api(&format!("/api/v2/auth/web/login/processes/{process_id}"))?;
        let response = self.send(self.login_headers(HttpRequest::get(url))).await?;
        if !response.is_success() {
            return Err(Error::Protocol(format!(
                "the login process answered status {}",
                response.status()
            )));
        }
        Ok(response.json::<LoginProcess>()?)
    }

    async fn await_confirmation(&mut self, process_id: &str) -> Result<()> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(180);
        loop {
            let process = self.login_process(process_id).await?;
            if process.is_confirmed() {
                self.steps.push(Step {
                    name: "login confirmed",
                    status: None,
                    note: format!(
                        "{} ({} cookie(s) held)",
                        process.status.clone().unwrap_or_default(),
                        self.session.cookie_count()
                    ),
                });
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(Error::Protocol(
                    "the login was not confirmed within 180 s".to_owned(),
                ));
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }
}

fn describe_start(start: &LoginStart) -> String {
    if let Some(error) = start
        .errors
        .first()
        .and_then(|error| error.error_code.as_deref())
    {
        return format!("refused: {}", protocol::login_error_message(error));
    }
    match &start.process_id {
        Some(_) => format!(
            "process started, {}s to confirm",
            start.countdown_in_seconds.unwrap_or(120)
        ),
        None => "no process id in the answer".to_owned(),
    }
}

fn describe_process(process: &LoginProcess) -> String {
    let status = process.status.as_deref().unwrap_or("unknown");
    let action = match process.required_action.as_deref() {
        Some(action) => format!(", required action {action}"),
        None => String::new(),
    };
    let expiry = if process.expires_at.is_some() {
        ", expiry present"
    } else {
        ""
    };
    format!("status {status}{action}{expiry}")
}
