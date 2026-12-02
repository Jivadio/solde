// SPDX-License-Identifier: AGPL-3.0-or-later
//! The credential blob: what the intake accepts and the engine opens.
//!
//! It is one JSON object whose keys are the connector manifest's
//! `credential_fields` (the API collects them from the manifest), all
//! strings. The blob is sealed as is; nothing here ever logs a value.
//!
//! Values are owned and wrapped in [`Zeroizing`] as soon as they are parsed:
//! JSON escapes (`\"`, `\\`, `\u00e9`) force serde to build new strings, and
//! those must be wiped like the sealed blob itself. Keys are field names,
//! never secret.

use std::collections::BTreeMap;

use solde_connector_sdk::ConnectorManifest;
use zeroize::Zeroizing;

/// A parsed credential blob: field name to wrapped value.
pub(crate) type Fields = BTreeMap<String, Zeroizing<String>>;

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

/// Parses the blob into owned, zeroizing values.
///
/// The intermediate `String`s the deserializer allocates are moved straight
/// into [`Zeroizing`], so no unprotected copy survives the call.
pub(crate) fn parse(blob: &str) -> Result<Fields, CredentialError> {
    let raw: BTreeMap<String, String> =
        serde_json::from_str(blob).map_err(|_| CredentialError::Malformed)?;
    Ok(raw
        .into_iter()
        .map(|(name, value)| (name, Zeroizing::new(value)))
        .collect())
}

/// Checks the blob against the fields the connector declares: every one is
/// present and filled, and nothing else is.
pub(crate) fn check(fields: &Fields, manifest: &ConnectorManifest) -> Result<(), CredentialError> {
    for declared in &manifest.credential_fields {
        match fields.get(declared.name) {
            Some(value) if !value.trim().is_empty() => {}
            _ => return Err(CredentialError::MissingField),
        }
    }
    let unknown = fields
        .keys()
        .any(|name| !manifest.credential_fields.iter().any(|f| f.name == name));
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

    /// JSON escapes force owned strings; they must round-trip and still be
    /// accepted. A password like `pa"ss\word` is the case a borrowed parse
    /// used to reject.
    #[test]
    fn escaped_values_round_trip() {
        let blob = r#"{"username":"jane\"doe","password":"pa\"ss\\word"}"#;
        let fields = parse(blob).expect("escaped values parse");
        assert_eq!(fields["username"].as_str(), "jane\"doe");
        assert_eq!(fields["password"].as_str(), "pa\"ss\\word");
        assert_eq!(check(&fields, &manifest()), Ok(()));

        // A `\u` escape (`é`), which clients may produce too.
        let blob = r#"{"username":"jane.doe","password":"caf\u00e9-secret"}"#;
        let fields = parse(blob).expect("unicode escape parses");
        assert_eq!(fields["password"].as_str(), "caf\u{e9}-secret");
        assert_eq!(check(&fields, &manifest()), Ok(()));

        // A slash escape, valid JSON as well.
        let blob = r#"{"username":"jane.doe","password":"a\/b"}"#;
        let fields = parse(blob).expect("slash escape parses");
        assert_eq!(fields["password"].as_str(), "a/b");
    }

    #[test]
    fn malformed_and_incomplete_blobs_are_refused() {
        // Not a JSON object, a non-string value, an array: all malformed.
        for blob in ["not json", r#"["a"]"#, r#"{"password":123}"#] {
            assert_eq!(
                parse(blob).err(),
                Some(CredentialError::Malformed),
                "{blob}"
            );
        }
        assert_eq!(
            parse(r#"{"username":"jane.doe"}"#).map(|fields| check(&fields, &manifest())),
            Ok(Err(CredentialError::MissingField))
        );
        assert_eq!(
            parse(r#"{"username":"jane.doe","password":"   "}"#)
                .map(|fields| check(&fields, &manifest())),
            Ok(Err(CredentialError::MissingField))
        );
        assert_eq!(
            parse("{}").map(|fields| check(&fields, &manifest())),
            Ok(Err(CredentialError::MissingField))
        );
        assert_eq!(
            parse(r#"{"username":"jane.doe","password":"x","extra":"y"}"#)
                .map(|fields| check(&fields, &manifest())),
            Ok(Err(CredentialError::UnknownField))
        );
    }
}
