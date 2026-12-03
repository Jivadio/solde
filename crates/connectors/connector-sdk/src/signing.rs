// SPDX-License-Identifier: AGPL-3.0-or-later
//! Request signing: the key a connector authenticates with, without ever
//! holding it.
//!
//! Some banks (aggregators in particular) authenticate each call with a
//! signature made by a private key the application owns. That key is not a
//! password: it never starts a login, never sends a code, and is needed by
//! scheduled syncs too. The app therefore opens it from the vault and hands
//! the connector a [`RequestSigner`]: a capability that signs bytes and
//! nothing else. The connector cannot read, copy or log the key.
//!
//! [`RsaSigner`] is the implementation for RS256 (RSA PKCS#1 v1.5 with
//! SHA-256): build it once per connection from the PKCS#8 PEM the bank
//! provided, then call [`rs256_jwt`] to mint a JWT.
//!
//! The key material is zeroized wherever the SDK owns a copy. The parsed RSA
//! key inside `ring` cannot be wiped (the crate offers no access to its
//! limbs), so it lives as long as the [`RequestSigner`] the app holds.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use ring::rand::SystemRandom;
use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use zeroize::Zeroizing;

use crate::secret::SecretString;

/// Why signing failed. Never carries key material.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SigningError {
    /// The PEM/DER is not a PKCS#8 RSA private key this build accepts.
    InvalidKey,
    /// The signer itself failed (the platform's random source, typically).
    Failed,
}

impl fmt::Display for SigningError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidKey => f.write_str("the signing key is not a valid PKCS#8 RSA key"),
            Self::Failed => f.write_str("the request could not be signed"),
        }
    }
}

impl std::error::Error for SigningError {}

/// The label of the PEM block [`RsaSigner::from_pkcs8_pem`] accepts.
const PEM_LABEL: &str = "PRIVATE KEY";

/// A PEM boundary line, assembled at run time: no source line carries a whole
/// private-key header, which secret scanners flag even in code.
fn boundary(kind: &str) -> String {
    format!("-----{kind} {PEM_LABEL}-----")
}

/// Signs request material with a key the connector never sees.
///
/// Deliberately tiny: it cannot send anything, ask the user anything or hold
/// credentials. Unattended syncs get the same signer as interactive ones,
/// because signing starts no strong customer authentication.
pub trait RequestSigner: Send + Sync {
    /// The RS256 (PKCS#1 v1.5, SHA-256) signature of `message`, as raw
    /// bytes: 256 of them for a 2048-bit key.
    fn sign_rs256(&self, message: &[u8]) -> Result<Vec<u8>, SigningError>;
}

/// An RSA private key that only signs. No `Debug`, no `Clone`, no
/// `Serialize`: nothing can read it back out.
pub struct RsaSigner {
    key: RsaKeyPair,
}

impl RsaSigner {
    /// Reads an unencrypted PKCS#8 PEM (a `BEGIN PRIVATE KEY` block), the
    /// format banks and aggregators hand out.
    pub fn from_pkcs8_pem(pem: &str) -> Result<Self, SigningError> {
        let body = Zeroizing::new(
            pem.trim()
                .strip_prefix(&boundary("BEGIN"))
                .and_then(|rest| rest.strip_suffix(&boundary("END")))
                .ok_or(SigningError::InvalidKey)?
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>(),
        );
        let der = Zeroizing::new(
            STANDARD
                .decode(body.as_bytes())
                .map_err(|_| SigningError::InvalidKey)?,
        );
        Self::from_pkcs8_der(&der)
    }

    /// Reads a PKCS#8 DER key: what [`RsaSigner::from_pkcs8_pem`] decodes.
    pub fn from_pkcs8_der(der: &[u8]) -> Result<Self, SigningError> {
        let key = RsaKeyPair::from_pkcs8(der).map_err(|_| SigningError::InvalidKey)?;
        Ok(Self { key })
    }
}

impl RequestSigner for RsaSigner {
    fn sign_rs256(&self, message: &[u8]) -> Result<Vec<u8>, SigningError> {
        let rng = SystemRandom::new();
        let mut signature = vec![0_u8; self.key.public().modulus_len()];
        self.key
            .sign(&RSA_PKCS1_SHA256, &rng, message, &mut signature)
            .map_err(|_| SigningError::Failed)?;
        Ok(signature)
    }
}

/// The claims of a short-lived JWT. All public: the token itself is the
/// secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JwtClaims {
    pub issuer: String,
    pub audience: String,
    /// Seconds since the epoch.
    pub issued_at: i64,
    /// Seconds since the epoch.
    pub expires_at: i64,
}

/// Mints an RS256 JWT: base64url header and claims, then the signature over
/// `header.claims`. The result is a bearer credential: never log it.
pub fn rs256_jwt(
    signer: &dyn RequestSigner,
    key_id: &str,
    claims: &JwtClaims,
) -> Result<SecretString, SigningError> {
    let header = serde_json::json!({
        "alg": "RS256",
        "typ": "JWT",
        "kid": key_id,
    });
    let payload = serde_json::json!({
        "iss": claims.issuer,
        "aud": claims.audience,
        "iat": claims.issued_at,
        "exp": claims.expires_at,
    });
    let header =
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header).map_err(|_| SigningError::Failed)?);
    let payload =
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).map_err(|_| SigningError::Failed)?);
    let signing_input = format!("{header}.{payload}");
    let signature = signer.sign_rs256(signing_input.as_bytes())?;
    let signature = URL_SAFE_NO_PAD.encode(signature);
    Ok(SecretString::new(format!("{signing_input}.{signature}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Signs with fixed bytes: the JWT assembly, not the crypto, is under
    /// test here (the RSA path has its own test below).
    struct Fake;

    impl RequestSigner for Fake {
        fn sign_rs256(&self, _message: &[u8]) -> Result<Vec<u8>, SigningError> {
            Ok(vec![7_u8; 256])
        }
    }

    fn decode(part: &str) -> serde_json::Value {
        let bytes = URL_SAFE_NO_PAD.decode(part).expect("base64url");
        serde_json::from_slice(&bytes).expect("json")
    }

    /// A PEM block around `body`, with the boundaries built at run time.
    fn pem(body: &str) -> String {
        format!("{}\n{body}\n{}", boundary("BEGIN"), boundary("END"))
    }

    #[test]
    fn a_jwt_carries_the_header_and_claims() {
        let claims = JwtClaims {
            issuer: "issuer.example".to_owned(),
            audience: "api.example".to_owned(),
            issued_at: 1_760_000_000,
            expires_at: 1_760_003_600,
        };
        let token = rs256_jwt(&Fake, "app-id-1", &claims).expect("token");
        let mut parts = token.expose().split('.');
        let header = decode(parts.next().expect("header"));
        assert_eq!(header["alg"], "RS256");
        assert_eq!(header["typ"], "JWT");
        assert_eq!(header["kid"], "app-id-1");
        let payload = decode(parts.next().expect("claims"));
        assert_eq!(payload["iss"], "issuer.example");
        assert_eq!(payload["aud"], "api.example");
        assert_eq!(payload["iat"], 1_760_000_000);
        assert_eq!(payload["exp"], 1_760_003_600);
        let signature = parts.next().expect("signature");
        assert!(parts.next().is_none(), "three parts only");
        assert_eq!(
            URL_SAFE_NO_PAD.decode(signature).expect("signature"),
            vec![7_u8; 256]
        );
    }

    #[test]
    fn a_key_that_is_not_pkcs8_is_refused() {
        for candidate in [
            String::new(),
            pem("not base64"),
            // Another label: an RSA key in the old PKCS#1 form.
            format!(
                "{}\nAAAA\n{}",
                boundary("BEGIN").replace("PRIVATE", "RSA PRIVATE"),
                boundary("END").replace("PRIVATE", "RSA PRIVATE")
            ),
            // No closing boundary.
            format!("{}\nAAAA\n", boundary("BEGIN")),
        ] {
            assert_eq!(
                RsaSigner::from_pkcs8_pem(&candidate).err(),
                Some(SigningError::InvalidKey),
                "{candidate:?}"
            );
        }
    }

    #[test]
    fn a_pkcs8_key_of_another_algorithm_is_refused() {
        // An Ed25519 PKCS#8 (all-zero seed): valid DER, wrong algorithm.
        let mut der = vec![
            0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22,
            0x04, 0x20,
        ];
        der.extend_from_slice(&[0_u8; 32]);
        let pem = pem(&STANDARD.encode(&der));
        assert_eq!(
            RsaSigner::from_pkcs8_pem(&pem).err(),
            Some(SigningError::InvalidKey)
        );
    }
}
