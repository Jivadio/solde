// SPDX-License-Identifier: AGPL-3.0-or-later
//! [`SyncBackend`]: what the API needs from the sync engine, as one
//! object-safe trait over the `solde-sync-facade` traits.
//!
//! The facade traits return `impl Future`, so they cannot be held as trait
//! objects; this trait boxes their futures. It is implemented for every type
//! that implements all of them (the server passes its `SyncEngine`), so the
//! API never names `solde-sync` and stays behind the facade.

use std::future::Future;
use std::pin::Pin;

use solde_core_domain::{BankApplicationId, ConnectionId};
use solde_sync_facade::{
    AspspInfo, ChallengeIntake, ChallengeView, ConnectionDirectory, ConnectorInfo, CredentialInput,
    CredentialIntake, EventStream, FacadeError, InteractiveSync, NewApplicationInput,
    NewConnectionInput, Requester, SecretString, SourceChoiceError, SourceKind, SourceStatus,
    SyncEvents, SyncJobView, SyncTrigger,
};

/// A boxed future borrowing the backend.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The sync engine as the API sees it. Blanket-implemented: never implement
/// it by hand.
pub trait SyncBackend: Send + Sync + 'static {
    /// [`InteractiveSync::request_interactive_sync`]: may raise a 2FA
    /// challenge for the connection owner.
    fn request_interactive_sync(
        &self,
        requester: Requester,
        connection: ConnectionId,
    ) -> BoxFuture<'_, Result<SyncJobView, FacadeError>>;

    /// [`SyncTrigger::trigger_background_sync`]: unattended, never a
    /// challenge.
    fn trigger_background_sync(
        &self,
        requester: Requester,
        connection: ConnectionId,
    ) -> BoxFuture<'_, Result<SyncJobView, FacadeError>>;

    /// [`CredentialIntake::submit_credential`].
    fn submit_credential(
        &self,
        requester: Requester,
        input: CredentialInput,
    ) -> BoxFuture<'_, Result<(), FacadeError>>;

    /// [`ChallengeIntake::get_challenge`].
    fn get_challenge(
        &self,
        requester: Requester,
        connection: ConnectionId,
    ) -> BoxFuture<'_, Result<Option<ChallengeView>, FacadeError>>;

    /// [`ChallengeIntake::answer_challenge`].
    fn answer_challenge(
        &self,
        requester: Requester,
        challenge_id: String,
        answer: SecretString,
    ) -> BoxFuture<'_, Result<(), FacadeError>>;

    /// [`ConnectionDirectory::connectors`].
    fn connectors(&self) -> Vec<ConnectorInfo>;

    /// [`ConnectionDirectory::aspsps`].
    fn aspsps(
        &self,
        connector_id: &str,
        credential: SecretString,
        country: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<AspspInfo>, FacadeError>>;

    /// [`ConnectionDirectory::aspsps_for_application`].
    fn aspsps_for_application(
        &self,
        requester: Requester,
        application: BankApplicationId,
        country: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<AspspInfo>, FacadeError>>;

    /// [`ConnectionDirectory::create_application`].
    fn create_application(
        &self,
        requester: Requester,
        input: NewApplicationInput,
    ) -> BoxFuture<'_, Result<BankApplicationId, FacadeError>>;

    /// [`ConnectionDirectory::replace_application_credential`].
    fn replace_application_credential(
        &self,
        requester: Requester,
        application: BankApplicationId,
        credential: SecretString,
    ) -> BoxFuture<'_, Result<(), FacadeError>>;

    /// [`ConnectionDirectory::create_connection`].
    fn create_connection(
        &self,
        requester: Requester,
        input: NewConnectionInput,
    ) -> BoxFuture<'_, Result<ConnectionId, FacadeError>>;

    /// [`ConnectionDirectory::source_status`].
    fn source_status(
        &self,
        requester: Requester,
        connection: ConnectionId,
    ) -> BoxFuture<'_, Result<SourceStatus, FacadeError>>;

    /// [`ConnectionDirectory::choose_source`].
    fn choose_source(
        &self,
        requester: Requester,
        connection: ConnectionId,
        source: SourceKind,
    ) -> BoxFuture<'_, Result<(), SourceChoiceError>>;

    /// [`SyncEvents::subscribe`].
    fn subscribe(&self, requester: Requester) -> Box<dyn EventStream>;
}

impl<T> SyncBackend for T
where
    T: SyncTrigger
        + InteractiveSync
        + CredentialIntake
        + ChallengeIntake
        + ConnectionDirectory
        + SyncEvents
        + 'static,
{
    fn request_interactive_sync(
        &self,
        requester: Requester,
        connection: ConnectionId,
    ) -> BoxFuture<'_, Result<SyncJobView, FacadeError>> {
        Box::pin(InteractiveSync::request_interactive_sync(
            self, requester, connection,
        ))
    }

    fn trigger_background_sync(
        &self,
        requester: Requester,
        connection: ConnectionId,
    ) -> BoxFuture<'_, Result<SyncJobView, FacadeError>> {
        Box::pin(SyncTrigger::trigger_background_sync(
            self, requester, connection,
        ))
    }

    fn submit_credential(
        &self,
        requester: Requester,
        input: CredentialInput,
    ) -> BoxFuture<'_, Result<(), FacadeError>> {
        Box::pin(CredentialIntake::submit_credential(self, requester, input))
    }

    fn get_challenge(
        &self,
        requester: Requester,
        connection: ConnectionId,
    ) -> BoxFuture<'_, Result<Option<ChallengeView>, FacadeError>> {
        Box::pin(ChallengeIntake::get_challenge(self, requester, connection))
    }

    fn answer_challenge(
        &self,
        requester: Requester,
        challenge_id: String,
        answer: SecretString,
    ) -> BoxFuture<'_, Result<(), FacadeError>> {
        Box::pin(async move {
            ChallengeIntake::answer_challenge(self, requester, &challenge_id, answer).await
        })
    }

    fn connectors(&self) -> Vec<ConnectorInfo> {
        ConnectionDirectory::connectors(self)
    }

    fn aspsps(
        &self,
        connector_id: &str,
        credential: SecretString,
        country: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<AspspInfo>, FacadeError>> {
        let connector_id = connector_id.to_owned();
        Box::pin(async move {
            ConnectionDirectory::aspsps(self, &connector_id, credential, country).await
        })
    }

    fn aspsps_for_application(
        &self,
        requester: Requester,
        application: BankApplicationId,
        country: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<AspspInfo>, FacadeError>> {
        Box::pin(ConnectionDirectory::aspsps_for_application(
            self,
            requester,
            application,
            country,
        ))
    }

    fn create_application(
        &self,
        requester: Requester,
        input: NewApplicationInput,
    ) -> BoxFuture<'_, Result<BankApplicationId, FacadeError>> {
        Box::pin(ConnectionDirectory::create_application(
            self, requester, input,
        ))
    }

    fn replace_application_credential(
        &self,
        requester: Requester,
        application: BankApplicationId,
        credential: SecretString,
    ) -> BoxFuture<'_, Result<(), FacadeError>> {
        Box::pin(ConnectionDirectory::replace_application_credential(
            self,
            requester,
            application,
            credential,
        ))
    }

    fn create_connection(
        &self,
        requester: Requester,
        input: NewConnectionInput,
    ) -> BoxFuture<'_, Result<ConnectionId, FacadeError>> {
        Box::pin(ConnectionDirectory::create_connection(
            self, requester, input,
        ))
    }

    fn source_status(
        &self,
        requester: Requester,
        connection: ConnectionId,
    ) -> BoxFuture<'_, Result<SourceStatus, FacadeError>> {
        Box::pin(ConnectionDirectory::source_status(
            self, requester, connection,
        ))
    }

    fn choose_source(
        &self,
        requester: Requester,
        connection: ConnectionId,
        source: SourceKind,
    ) -> BoxFuture<'_, Result<(), SourceChoiceError>> {
        Box::pin(ConnectionDirectory::choose_source(
            self, requester, connection, source,
        ))
    }

    fn subscribe(&self, requester: Requester) -> Box<dyn EventStream> {
        SyncEvents::subscribe(self, requester)
    }
}
