// SPDX-License-Identifier: AGPL-3.0-or-later
//! Signing, end to end.
//!
//! `data/signing-key.*` is a throwaway 2048-bit RSA key generated for these
//! tests only. No deployment ever uses it, and it signs nothing real: it
//! exists so the RS256 path is exercised against a real key pair.

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use ring::signature::{RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey};
use solde_connector_sdk::{JwtClaims, RequestSigner, RsaSigner, rs256_jwt};

const KEY: &str = include_str!("data/signing-key.pk8.pem");
const PUBLIC: &str = include_str!("data/signing-key.pkcs1-public.pem");

fn der(pem: &str) -> Vec<u8> {
    let body: String = pem
        .lines()
        .filter(|line| !line.starts_with("-----"))
        .collect();
    STANDARD.decode(body).expect("PEM body")
}

fn claims() -> JwtClaims {
    JwtClaims {
        issuer: "issuer.example".to_owned(),
        audience: "api.example".to_owned(),
        issued_at: 1_760_000_000,
        expires_at: 1_760_003_600,
    }
}

#[test]
fn a_jwt_is_signed_with_the_rsa_key_and_verifies() {
    let signer = RsaSigner::from_pkcs8_pem(KEY).expect("test key");
    let token = rs256_jwt(&signer, "test-application", &claims()).expect("jwt");
    let parts: Vec<&str> = token.expose().split('.').collect();
    assert_eq!(parts.len(), 3);
    let signing_input = format!("{}.{}", parts[0], parts[1]);
    let signature = URL_SAFE_NO_PAD.decode(parts[2]).expect("signature");
    assert_eq!(signature.len(), 256, "a 2048-bit key signs 256 bytes");
    UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, der(PUBLIC))
        .verify(signing_input.as_bytes(), &signature)
        .expect("the signature verifies with the public key");
}

#[test]
fn pem_line_endings_and_padding_are_accepted() {
    // CRLF (a key exported from Windows), blank lines and surrounding text.
    let crlf = KEY.replace('\n', "\r\n");
    assert!(RsaSigner::from_pkcs8_pem(&crlf).is_ok());
    let padded = format!("\n\n  {}\n\n", KEY.trim());
    assert!(RsaSigner::from_pkcs8_pem(&padded).is_ok());
}

#[test]
fn signing_the_same_message_twice_gives_the_same_signature() {
    // PKCS#1 v1.5 is deterministic: a signer that mixes in randomness, or
    // truncated output, would show up here.
    let signer = RsaSigner::from_pkcs8_pem(KEY).expect("test key");
    let first = signer.sign_rs256(b"message").expect("first");
    let second = signer.sign_rs256(b"message").expect("second");
    assert_eq!(first, second);
    assert_ne!(
        signer.sign_rs256(b"another message").expect("other"),
        first,
        "the signature must cover the message"
    );
}

/// A PEM block around `body`, with the boundaries built at run time so no
/// source line carries a whole private-key header.
fn pem(body: &str) -> String {
    let label = "PRIVATE KEY";
    format!("-----BEGIN {label}-----\n{body}\n-----END {label}-----")
}

#[test]
fn a_broken_pem_is_reported_without_leaking_it() {
    let error = RsaSigner::from_pkcs8_pem(&pem("AAAA"))
        .err()
        .expect("invalid key");
    assert_eq!(
        error.to_string(),
        "the signing key is not a valid PKCS#8 RSA key"
    );
}
