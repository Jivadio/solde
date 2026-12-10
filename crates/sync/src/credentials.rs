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

use solde_connector_sdk::{
    ConnectorManifest, CredentialField, CredentialKind, CredentialSet, RsaSigner,
};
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
    /// A value that does not fit the field's declared format or length.
    InvalidValue,
    /// A signing key that is not an RSA PKCS#8 PEM.
    InvalidSigningKey,
}

/// The largest blob [`parse`] accepts, in bytes. A credential is a few short
/// fields and at most a couple of PEM signing keys (a 4096-bit RSA key is
/// about 3.3 KiB), far below this.
pub(crate) const MAX_BLOB_LEN: usize = 64 * 1024;

/// Parses the blob into owned, zeroizing values.
///
/// The blob comes from the connection owner, so it is validated before and
/// while it is read: its size is capped at [`MAX_BLOB_LEN`], the only shape
/// accepted is one flat JSON object of strings (no nesting, no other types,
/// nothing after it), and the caller then checks the field names against the
/// connector's manifest ([`check`]).
///
/// The intermediate `String`s the deserializer allocates are moved straight
/// into [`Zeroizing`], so no unprotected copy survives the call.
pub(crate) fn parse(blob: &str) -> Result<Fields, CredentialError> {
    if blob.len() > MAX_BLOB_LEN {
        return Err(CredentialError::Malformed);
    }
    let mut values =
        serde_json::Deserializer::from_str(blob).into_iter::<BTreeMap<String, String>>();
    let Some(Ok(raw)) = values.next() else {
        return Err(CredentialError::Malformed);
    };
    // Trailing data (a second object, stray characters) is refused too.
    if values.next().is_some() {
        return Err(CredentialError::Malformed);
    }
    Ok(raw
        .into_iter()
        .map(|(name, value)| (name, Zeroizing::new(value)))
        .collect())
}

/// Checks the blob against the fields the connector declares: every required
/// one is present and filled, every value fits its declared format and
/// bounds, and no undeclared field is there.
///
/// A blank optional field is allowed (and dropped by [`normalize`] before the
/// blob is sealed); a filled optional field is checked like any other.
pub(crate) fn check(fields: &Fields, manifest: &ConnectorManifest) -> Result<(), CredentialError> {
    check_declared(fields, manifest, |_| true)?;
    check_known(fields, manifest)
}

/// Checks the values of the declared fields `in_scope` covers: required ones
/// are present and filled, and each value present fits its field.
fn check_declared(
    fields: &Fields,
    manifest: &ConnectorManifest,
    in_scope: impl Fn(&CredentialField) -> bool,
) -> Result<(), CredentialError> {
    for declared in &manifest.credential_fields {
        if !in_scope(declared) {
            continue;
        }
        match fields.get(declared.name) {
            Some(value) if value.trim().is_empty() => {
                if declared.required {
                    return Err(CredentialError::MissingField);
                }
            }
            Some(value) => {
                if !declared.accepts(value) {
                    return Err(CredentialError::InvalidValue);
                }
            }
            None => {
                if declared.required {
                    return Err(CredentialError::MissingField);
                }
            }
        }
    }
    Ok(())
}

/// Drops the declared optional fields that are blank, so the sealed blob only
/// holds what the member entered. Every dropped value is wiped.
pub(crate) fn normalize(mut fields: Fields, manifest: &ConnectorManifest) -> Fields {
    fields.retain(|name, value| {
        let declared = manifest
            .credential_fields
            .iter()
            .find(|field| field.name == name);
        !matches!(
            declared,
            Some(field) if !field.required && value.trim().is_empty()
        )
    });
    fields
}

/// Rejects a field the connector does not declare. A subset is allowed: a
/// lookup that runs before every field is known (the bank list) sends only
/// what it needs.
pub(crate) fn check_known(
    fields: &Fields,
    manifest: &ConnectorManifest,
) -> Result<(), CredentialError> {
    let unknown = fields
        .keys()
        .any(|name| !manifest.credential_fields.iter().any(|f| f.name == name));
    if unknown {
        return Err(CredentialError::UnknownField);
    }
    Ok(())
}

/// Checks that every signing key parses now, when it is submitted: a typo
/// would otherwise fail every later sync with an opaque job error.
pub(crate) fn check_signing_keys(
    fields: &Fields,
    manifest: &ConnectorManifest,
) -> Result<(), CredentialError> {
    for field in manifest
        .credential_fields
        .iter()
        .filter(|field| field.kind == CredentialKind::SigningKey)
    {
        let Some(pem) = fields.get(field.name) else {
            if field.required {
                return Err(CredentialError::MissingField);
            }
            continue;
        };
        RsaSigner::from_pkcs8_pem(pem).map_err(|_| CredentialError::InvalidSigningKey)?;
    }
    Ok(())
}

/// The fields that choose one bank (ASPSP) under a shared application. They
/// belong to a connection, never to the application itself.
pub(crate) const ASPSP_FIELDS: [&str; 2] = ["aspsp_name", "aspsp_country"];

/// Checks an application blob: the fields shared by every connection.
///
/// It must hold every declared field except the ASPSP choice, and must not
/// hold those: an application is not tied to one bank.
pub(crate) fn check_application(
    fields: &Fields,
    manifest: &ConnectorManifest,
) -> Result<(), CredentialError> {
    if fields
        .keys()
        .any(|name| ASPSP_FIELDS.contains(&name.as_str()))
    {
        return Err(CredentialError::UnknownField);
    }
    check_declared(fields, manifest, |field| {
        !ASPSP_FIELDS.contains(&field.name)
    })?;
    check_known(fields, manifest)?;
    check_signing_keys(fields, manifest)
}

/// Merges one connection's fields with its application's: the application
/// wins, so a stale copy sent by a client never overrides the stored secret.
pub(crate) fn merge_application(mut connection: Fields, application: Fields) -> Fields {
    for (name, value) in application {
        connection.insert(name, value);
    }
    connection
}

/// Serializes fields back into the blob form the engine seals. The result is
/// zeroized: it holds the same secrets as the fields.
pub(crate) fn to_blob(fields: &Fields) -> Result<Zeroizing<String>, CredentialError> {
    let borrowed: BTreeMap<&str, &str> = fields
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    serde_json::to_string(&borrowed)
        .map(Zeroizing::new)
        .map_err(|_| CredentialError::Malformed)
}

/// The set an interactive login gets: every declared field except the signing
/// keys, which are never handed over as text.
pub(crate) fn into_set(fields: Fields, manifest: &ConnectorManifest) -> CredentialSet {
    let mut set = CredentialSet::new();
    for (name, mut value) in fields {
        let signing = manifest
            .credential_fields
            .iter()
            .any(|field| field.kind == CredentialKind::SigningKey && field.name == name);
        if signing {
            // Dropped here, so the wrapper wipes it.
            continue;
        }
        // Move the parsed buffer into the set instead of copying it: the set
        // wipes what it holds, and the emptied wrapper wipes nothing.
        let owned = std::mem::take(&mut *value);
        set = set.with(name, owned);
    }
    set
}

#[cfg(test)]
mod tests {
    use super::*;
    use solde_connector_sdk::{CredentialField, FieldConstraints, Stability};

    fn manifest() -> ConnectorManifest {
        ConnectorManifest {
            id: "fake-bank",
            display_name: "Fake Bank",
            capabilities: solde_connector_sdk::Capabilities::none(),
            credential_fields: vec![
                CredentialField::text("username", "Username"),
                CredentialField::secret("password", "Password"),
            ],
            setup_flow: "generic",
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
    fn an_oversized_blob_is_refused_before_it_is_read() {
        let padding = "a".repeat(MAX_BLOB_LEN);
        let blob = format!(r#"{{"username":"jane.doe","password":"{padding}"}}"#);
        assert_eq!(parse(&blob).err(), Some(CredentialError::Malformed));
        // Surrounding whitespace is fine.
        let fields = parse(" {\"username\":\"jane.doe\",\"password\":\"x\"}\n").expect("parses");
        assert_eq!(fields.len(), 2);
    }

    #[test]
    fn a_subset_is_known_but_undeclared_fields_are_refused() {
        let fields = parse(r#"{"username":"jane.doe"}"#).expect("parses");
        assert_eq!(check_known(&fields, &manifest()), Ok(()));
        let fields = parse(r#"{"username":"jane.doe","extra":"x"}"#).expect("parses");
        assert_eq!(
            check_known(&fields, &manifest()),
            Err(CredentialError::UnknownField)
        );
    }

    #[test]
    fn malformed_and_incomplete_blobs_are_refused() {
        // Not a JSON object, a non-string value, an array: all malformed.
        for blob in [
            "not json",
            "",
            r#"["a"]"#,
            r#"{"password":123}"#,
            r#"{"password":{"nested":"x"}}"#,
            r#"{"username":"jane.doe"} {"password":"x"}"#,
            r#"{"username":"jane.doe"}x"#,
        ] {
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

    /// A bank that asks for a login and a six-digit code, plus an optional
    /// label the member may leave blank.
    fn code_manifest() -> ConnectorManifest {
        ConnectorManifest {
            id: "code-bank",
            display_name: "Code Bank",
            capabilities: solde_connector_sdk::Capabilities::none(),
            credential_fields: vec![
                CredentialField::text("username", "Username"),
                CredentialField::digits("code", "Code", 6),
                CredentialField::text("label", "Label")
                    .optional()
                    .constraints(FieldConstraints::between(2, 8)),
            ],
            setup_flow: "generic",
            stability: Stability::Experimental,
        }
    }

    #[test]
    fn a_digits_field_accepts_its_exact_length_only() {
        let manifest = code_manifest();
        let accepted = parse(r#"{"username":"jane.doe","code":"123456"}"#).expect("parses");
        assert_eq!(check(&accepted, &manifest), Ok(()));
        for code in ["12345", "1234567", "12345a", "abcdef"] {
            let fields = serde_json::json!({ "username": "jane.doe", "code": code }).to_string();
            let fields = parse(&fields).expect("parses");
            assert_eq!(
                check(&fields, &manifest),
                Err(CredentialError::InvalidValue),
                "{code}"
            );
        }
    }

    #[test]
    fn an_optional_field_may_be_left_out_and_is_dropped_when_blank() {
        let manifest = code_manifest();
        let absent = parse(r#"{"username":"jane.doe","code":"123456"}"#).expect("parses");
        assert_eq!(check(&absent, &manifest), Ok(()));

        let blank =
            parse(r#"{"username":"jane.doe","code":"123456","label":"  "}"#).expect("parses");
        assert_eq!(check(&blank, &manifest), Ok(()));
        let normalized = normalize(blank, &manifest);
        assert!(!normalized.contains_key("label"));
        assert_eq!(normalized.len(), 2);

        // A filled optional field is checked like any other.
        let too_short =
            parse(r#"{"username":"jane.doe","code":"123456","label":"a"}"#).expect("parses");
        assert_eq!(
            check(&too_short, &manifest),
            Err(CredentialError::InvalidValue)
        );
    }

    #[test]
    fn a_blank_optional_signing_key_is_dropped_before_it_is_parsed() {
        let manifest = ConnectorManifest {
            id: "signing-bank",
            display_name: "Signing Bank",
            capabilities: solde_connector_sdk::Capabilities::none(),
            credential_fields: vec![
                CredentialField::secret("password", "Password"),
                CredentialField::signing_key("private_key", "Private key").optional(),
            ],
            setup_flow: "generic",
            stability: Stability::Experimental,
        };
        for blob in [
            r#"{"password":"x"}"#,
            r#"{"password":"x","private_key":"  "}"#,
        ] {
            let fields = parse(blob).expect("parses");
            assert_eq!(check(&fields, &manifest), Ok(()));
            // The order the engine uses: normalize first, then the key check.
            let fields = normalize(fields, &manifest);
            assert_eq!(check_signing_keys(&fields, &manifest), Ok(()));
            assert!(!fields.contains_key("private_key"));
        }
        // A filled one is still validated for real.
        let fields = parse(r#"{"password":"x","private_key":"not a key"}"#).expect("parses");
        let fields = normalize(fields, &manifest);
        assert_eq!(
            check_signing_keys(&fields, &manifest),
            Err(CredentialError::InvalidSigningKey)
        );
    }

    fn signing_manifest() -> ConnectorManifest {
        ConnectorManifest {
            id: "signing-bank",
            display_name: "Signing Bank",
            capabilities: solde_connector_sdk::Capabilities::none(),
            credential_fields: vec![
                CredentialField::text("application_id", "Application id"),
                CredentialField::signing_key("private_key", "Private key"),
            ],
            setup_flow: "generic",
            stability: Stability::Experimental,
        }
    }

    #[test]
    fn a_signing_key_never_reaches_the_credential_set() {
        let blob = serde_json::json!({
            "application_id": "app-1",
            "private_key": "not-a-real-key",
        })
        .to_string();
        let fields = parse(&blob).expect("parses");
        // It is a declared field, so the blob is complete...
        assert_eq!(check(&fields, &signing_manifest()), Ok(()));
        // ...but it never travels as text, even to an interactive login.
        let set = into_set(fields, &signing_manifest());
        assert_eq!(set.expose("application_id"), Some("app-1"));
        assert_eq!(
            set.expose("private_key"),
            None,
            "the key stays out of the set"
        );
    }

    #[test]
    fn a_signing_key_that_is_not_rsa_is_refused_at_intake() {
        let blob = serde_json::json!({
            "application_id": "app-1",
            "private_key": "not a PKCS#8 key",
        })
        .to_string();
        let fields = parse(&blob).expect("parses");
        assert_eq!(
            check_signing_keys(&fields, &signing_manifest()),
            Err(CredentialError::InvalidSigningKey)
        );
        // A connector without a signing key is unaffected.
        assert_eq!(check_signing_keys(&fields, &manifest()), Ok(()));
    }

    fn application_manifest() -> ConnectorManifest {
        let mut manifest = signing_manifest();
        manifest.credential_fields.extend([
            CredentialField::text("aspsp_name", "Bank name"),
            CredentialField::text("aspsp_country", "Bank country"),
        ]);
        manifest
    }

    #[test]
    fn an_application_holds_the_shared_fields_only() {
        let manifest = application_manifest();
        let fields = parse(
            r#"{"application_id":"app-1","private_key":"not-a-real-key","aspsp_name":"Fake Bank"}"#,
        )
        .expect("parses");
        // A bank choice belongs to a connection, not to the application.
        assert_eq!(
            check_application(&fields, &manifest),
            Err(CredentialError::UnknownField)
        );

        let fields = parse(r#"{"application_id":"app-1"}"#).expect("parses");
        // Every shared field is required.
        assert_eq!(
            check_application(&fields, &manifest),
            Err(CredentialError::MissingField)
        );

        let fields =
            parse(r#"{"application_id":"app-1","private_key":"not-a-real-key"}"#).expect("parses");
        // The signing key is still validated for real.
        assert_eq!(
            check_application(&fields, &manifest),
            Err(CredentialError::InvalidSigningKey)
        );
    }

    #[test]
    fn merging_an_application_overrides_the_client_copy() {
        let connection = parse(
            r#"{"application_id":"client-copy","aspsp_name":"Fake Bank","aspsp_country":"FR"}"#,
        )
        .expect("parses");
        let application =
            parse(r#"{"application_id":"stored-app","private_key":"not-a-real-key"}"#)
                .expect("parses");
        let merged = merge_application(connection, application);
        assert_eq!(merged["application_id"].as_str(), "stored-app");
        assert_eq!(merged["aspsp_name"].as_str(), "Fake Bank");
        // A round trip through the blob keeps every field.
        let blob = to_blob(&merged).expect("serializes");
        let reparsed = parse(&blob).expect("parses");
        assert_eq!(reparsed.len(), merged.len());
        assert_eq!(reparsed["application_id"].as_str(), "stored-app");
    }
}
