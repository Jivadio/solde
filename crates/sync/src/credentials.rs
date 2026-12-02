// SPDX-License-Identifier: AGPL-3.0-or-later
//! The credential blob: what the intake accepts and the engine opens.
//!
//! It is one JSON object whose keys are the connector manifest's
//! `credential_fields` (the API collects them from the manifest), all
//! strings. The blob is sealed as is; nothing here ever logs a value.

use std::collections::BTreeMap;

use solde_connector_sdk::ConnectorManifest;

/// Why a credential blob cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CredentialError {
    /// Not a JSON object of strings.
    Malformed,
    /// A field the connector declares is missing or blank.
    MissingField,
    /// A field the connector does not declare.
    UnknownField,
}

/// Parses the blob, borrowing from it: the caller keeps the plaintext in a
/// zeroizing buffer, so nothing here allocates a second copy of a secret.
pub(crate) fn parse(blob: &str) -> Result<BTreeMap<&str, &str>, CredentialError> {
    serde_json::from_str(blob).map_err(|_| CredentialError::Malformed)
}

/// Checks the blob against the fields the connector declares: every one is
/// present and filled, and nothing else is.
pub(crate) fn check(
    fields: &BTreeMap<&str, &str>,
    manifest: &ConnectorManifest,
) -> Result<(), CredentialError> {
    for declared in &manifest.credential_fields {
        match fields.get(declared.name) {
            Some(value) if !value.trim().is_empty() => {}
            _ => return Err(CredentialError::MissingField),
        }
    }
    let unknown = fields
        .keys()
        .any(|name| !manifest.credential_fields.iter().any(|f| f.name == *name));
    if unknown {
        return Err(CredentialError::UnknownField);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use solde_connector_sdk::{CredentialField, Stability};

    fn manifest() -> ConnectorManifest {
        ConnectorManifest {
            id: "fake-bank",
            display_name: "Fake Bank",
            capabilities: solde_connector_sdk::Capabilities::none(),
            credential_fields: vec![
                CredentialField {
                    name: "username",
                    label: "Username",
                    secret: false,
                },
                CredentialField {
                    name: "password",
                    label: "Password",
                    secret: true,
                },
            ],
            stability: Stability::Experimental,
        }
    }

    #[test]
    fn a_complete_blob_is_accepted() {
        let blob = r#"{"username":"jane.doe","password":"not-a-real-password"}"#;
        let fields = parse(blob).expect("parses");
        assert_eq!(check(&fields, &manifest()), Ok(()));
    }

    #[test]
    fn malformed_and_incomplete_blobs_are_refused() {
        for blob in [
            "not json",
            r#"{"username":"jane.doe"}"#,
            r#"{"username":"jane.doe","password":"   "}"#,
            r#"{"username":"jane.doe","password":"x","extra":"y"}"#,
        ] {
            let result = parse(blob).and_then(|fields| check(&fields, &manifest()));
            assert!(result.is_err(), "{blob}");
        }
    }
}
