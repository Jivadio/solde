// SPDX-License-Identifier: AGPL-3.0-or-later
//! {{project-name}}: a bank connector skeleton.
//!
//! Generated from `templates/connector`. It compiles as is and answers
//! [`ConnectorError::Unsupported`] until you implement your bank's protocol.
//! Before writing code:
//!
//! 1. Read `docs/connectors/writing-a-connector.md`.
//! 2. Read `crates/connectors/fake-bank`, the reference connector: it has the
//!    full login, 2FA, pagination and tests to copy.
//! 3. Document your bank's protocol in `docs/connectors/{{project-name}}/protocol.md`.
//!
//! Every network call goes through the SDK clients inside the [`ConnectorEnv`]
//! the app hands you: a connector never builds its own HTTP client, reads the
//! system clock or touches the filesystem.

use solde_connector_sdk::{
    BankConnector, Capabilities, ConnectorEnv, ConnectorError, ConnectorManifest, CredentialField,
    GENERIC_FLOW, LoginContext, LoginOutcome, NaiveDate, RemoteAccount, RemoteAccountId,
    RemoteTransaction, SessionBlob, Stability, async_trait,
};

/// Connector id: lowercase, unique, same as the crate name suffix and the
/// `bank-<id>` registry feature.
pub const ID: &str = "{{project-name}}";

/// What your bank needs from the user, and what the connector can fetch.
pub fn manifest() -> ConnectorManifest {
    ConnectorManifest {
        id: ID,
        // A brand name, not translated.
        display_name: "TODO Bank Name",
        // Remove what you do not implement.
        capabilities: Capabilities::none().with_accounts().with_transactions(),
        // The fields of the "add a bank" form, in display order. `name` is the
        // key in the `CredentialSet`; keep personal data out of labels. Build
        // each one with a constructor: `text`, `secret`, `digits` (a masked
        // numeric code of an exact length) or `signing_key`. Chain
        // `.optional()` for a field the member may leave blank, and
        // `.constraints(FieldConstraints::between(6, 10))` to bound a value.
        // The server checks every declaration before it seals the credential.
        credential_fields: vec![
            CredentialField::text("username", "Username"),
            CredentialField::secret("password", "Password"),
        ],
        // Every new direct connector starts Experimental: banks change their
        // private APIs without notice.
        // The web flow that walks the member through this connector's setup,
        // by name: `GENERIC_FLOW` when its fields are the whole sign-in, or
        // the name of a flow shipped in `apps/web/src/connectors/`.
        setup_flow: GENERIC_FLOW,
        stability: Stability::Experimental,
    }
}

/// One bank connection, built by the app with that connection's [`ConnectorEnv`]
/// (its own HTTP client and rate limiter, an optional browser and the clock).
pub struct Connector {
    // TODO: keep what you need from `env`, usually `env.http` and `env.clock`.
}

impl Connector {
    pub fn new(_env: ConnectorEnv) -> Result<Self, ConnectorError> {
        Ok(Self {})
    }
}

#[async_trait]
impl BankConnector for Connector {
    fn manifest(&self) -> ConnectorManifest {
        manifest()
    }

    async fn login(
        &self,
        ctx: &LoginContext<'_>,
        prev: Option<SessionBlob>,
    ) -> Result<LoginOutcome, ConnectorError> {
        // Reuse the saved session when it is still valid: a sync must not
        // trigger an OTP when it does not need to.
        if let Some(prev) = prev {
            // Restate the expiry the bank announced when you know it
            // (`LoginOutcome::new(prev).with_valid_until(..)`): the app never
            // decodes your session, and the renewal notices need that date.
            return Ok(LoginOutcome::new(prev));
        }
        // No credentials are available in Unattended mode, so this fails with
        // `ScaRequired` before anything reaches the bank. Keep that order:
        // never send a request that can make the bank send an SMS or a push
        // notification in Unattended mode.
        ctx.credentials_required()?;
        // TODO: log in, mark every OTP-triggering request with
        // `HttpRequest::triggers_sca()` and send it with `ctx.send(&http, req)`.
        // Return the session you saved: tokens and cookies only, never
        // credentials.
        Err(ConnectorError::Unsupported)
    }

    async fn accounts(&self, _s: &SessionBlob) -> Result<Vec<RemoteAccount>, ConnectorError> {
        // TODO: `self.http.send(HttpRequest::get(url)?).await?`, then build
        // each account with `RemoteAccount::new(id, kind, name, currency)`.
        Err(ConnectorError::Unsupported)
    }

    async fn transactions(
        &self,
        _s: &SessionBlob,
        _account: &RemoteAccountId,
        _since: NaiveDate,
    ) -> Result<Vec<RemoteTransaction>, ConnectorError> {
        // TODO: read `let last_complete_day = self.clock.last_complete_day();`
        // once, at the start, if your bank has no stable transaction ids (then
        // call `ids::synthesize_remote_ids`). Amounts are `i64` minor units.
        Err(ConnectorError::Unsupported)
    }

    // `positions` is left to its default (`Unsupported`). Override it if your
    // bank exposes holdings.
}
