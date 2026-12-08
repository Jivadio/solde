// SPDX-License-Identifier: AGPL-3.0-or-later
//! Small cryptographic helpers a bank login needs: SHA-256, random values
//! from the system source, base64, a version 4 UUID and an OAuth 2.0 PKCE
//! pair (RFC 7636, S256).
//!
//! They live in the SDK so that connector crates need no crypto dependency of
//! their own (`crates/connectors/allowed-deps.toml`). Nothing here holds a
//! long-lived secret: the PKCE verifier is a [`SecretString`], wiped on drop.
//!
//! ```
//! use solde_connector_sdk::crypto::{Pkce, pkce_challenge};
//! // RFC 7636, appendix B.
//! assert_eq!(
//!     pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
//!     "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
//! );
//! let pair = Pkce::new().expect("system random source");
//! assert_eq!(pair.challenge, pkce_challenge(pair.verifier.expose()));
//! ```

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use ring::rand::{SecureRandom as _, SystemRandom};
use sha2::{Digest as _, Sha256};

use crate::connector::ConnectorError;
use crate::secret::SecretString;

/// SHA-256 of `bytes`.
pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Lower-case hexadecimal.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `n` bytes from the system's secure random source.
pub fn random_bytes(n: usize) -> Result<Vec<u8>, ConnectorError> {
    let mut buffer = vec![0_u8; n];
    SystemRandom::new()
        .fill(&mut buffer)
        .map_err(|_| ConnectorError::broken("the system random source failed"))?;
    Ok(buffer)
}

/// URL-safe random text (unpadded base64url) carrying `n` random bytes: a
/// `state`, a `nonce`, a PKCE verifier.
pub fn random_token(n: usize) -> Result<String, ConnectorError> {
    Ok(base64url_encode(&random_bytes(n)?))
}

/// A random version 4 UUID, lower case (`xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx`).
pub fn uuid_v4() -> Result<String, ConnectorError> {
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&random_bytes(16)?);
    Ok(format_uuid(bytes))
}

fn format_uuid(mut bytes: [u8; 16]) -> String {
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = hex(&bytes);
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// Unpadded base64url.
pub fn base64url_encode(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Decodes standard base64 (padding optional, surrounding whitespace
/// ignored), or `None`.
pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let text = text.trim();
    STANDARD.decode(text).ok().or_else(|| {
        base64::engine::general_purpose::STANDARD_NO_PAD
            .decode(text)
            .ok()
    })
}

/// Decodes unpadded base64url (a JWT segment, say), or `None`.
pub fn base64url_decode(text: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD
        .decode(text.trim().trim_end_matches('='))
        .ok()
}

/// The S256 challenge of a PKCE verifier: `base64url(SHA-256(verifier))`.
pub fn pkce_challenge(verifier: &str) -> String {
    base64url_encode(&sha256(verifier.as_bytes()))
}

/// A PKCE pair (RFC 7636, method `S256`). Send `challenge` with the
/// authorization request and `verifier` with the token request. No `Debug`
/// or `Clone`: the verifier redeems the code.
pub struct Pkce {
    pub verifier: SecretString,
    pub challenge: String,
}

impl Pkce {
    /// A fresh pair: a 43-character verifier from 32 random bytes.
    pub fn new() -> Result<Self, ConnectorError> {
        let verifier = random_token(32)?;
        Ok(Self {
            challenge: pkce_challenge(&verifier),
            verifier: SecretString::new(verifier),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_and_encodings() {
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(base64_decode("aGVsbG8="), Some(b"hello".to_vec()));
        assert_eq!(base64_decode(" aGVsbG8 "), Some(b"hello".to_vec()));
        assert_eq!(base64_decode("not base64!"), None);
        assert_eq!(base64url_decode("aGVsbG8"), Some(b"hello".to_vec()));
        assert_eq!(base64url_encode(&[0xfb, 0xff]), "-_8");
    }

    #[test]
    fn random_values_have_the_right_shape() {
        let a = random_token(16).expect("random");
        let b = random_token(16).expect("random");
        assert_eq!(a.len(), 22);
        assert_ne!(a, b);
        assert_eq!(
            format_uuid([0xff; 16]),
            "ffffffff-ffff-4fff-bfff-ffffffffffff"
        );
        let uuid = uuid_v4().expect("uuid");
        assert_eq!(uuid.len(), 36);
        assert_eq!(uuid.as_bytes()[14], b'4');
    }

    #[test]
    fn pkce_follows_rfc_7636() {
        let pair = Pkce::new().expect("pkce");
        assert_eq!(pair.verifier.expose().len(), 43);
        assert_eq!(pair.challenge, pkce_challenge(pair.verifier.expose()));
    }
}
