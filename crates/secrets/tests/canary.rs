// SPDX-License-Identifier: AGPL-3.0-or-later
//! Canary test: a credential holding the test canary `CANARY-7f3a9c` never
//! shows up outside the encrypted bytes. The sealed envelope is what M3b
//! will store in the credentials column, log identifiers from and dump in
//! backups, so none of its forms (Debug, JSON, hex, base64, raw bytes) and
//! none of the vault errors may carry the canary, raw or encoded. The
//! canary only comes back out of `unseal`.

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use solde_secrets::{MasterKey, Sealed, Vault, VaultError};

/// The repository's test canary (also allowlisted by `xtask
/// fixtures-scrub-check` and used by the connector testkit).
const CANARY: &str = "CANARY-7f3a9c";

fn master(first_byte: u8) -> MasterKey {
    let bytes: Vec<u8> = (0..32).map(|i| first_byte.wrapping_add(i)).collect();
    MasterKey::from_base64(&STANDARD.encode(bytes)).expect("test key is valid")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The canary in every encoding a careless log line or dump could use.
fn canary_forms() -> Vec<String> {
    vec![
        CANARY.to_owned(),
        CANARY.to_lowercase(),
        hex(CANARY.as_bytes()),
        STANDARD.encode(CANARY),
        URL_SAFE_NO_PAD.encode(CANARY),
        format!("{:?}", CANARY.as_bytes()),
    ]
}

/// Every textual form of an envelope that could reach a log, a response or
/// a database dump.
fn envelope_texts(sealed: &Sealed) -> Vec<String> {
    vec![
        format!("{sealed:?}"),
        format!("{sealed:#?}"),
        serde_json::to_string(sealed).expect("serializes"),
        hex(&sealed.ciphertext),
        STANDARD.encode(&sealed.ciphertext),
        URL_SAFE_NO_PAD.encode(&sealed.ciphertext),
        String::from_utf8_lossy(&sealed.ciphertext).into_owned(),
    ]
}

fn assert_no_canary(text: &str, what: &str) {
    for form in canary_forms() {
        assert!(
            !text.contains(&form),
            "{what} contains the canary (as {form:?})"
        );
    }
}

#[test]
fn the_canary_never_leaves_the_encrypted_bytes() {
    let mut vault = Vault::new(&master(1), 1);
    let secret = format!("password-{CANARY}");
    let mut rows = Vec::new();
    for i in 0..16 {
        rows.push(
            vault
                .seal(
                    format!("cred-{i}").as_bytes(),
                    b"conn-canary",
                    1,
                    secret.as_bytes(),
                )
                .expect("seal works"),
        );
    }
    vault.rotate(&master(2), 2).expect("rotation works");
    let resealed = vault
        .reseal(&rows[0], b"cred-0", b"conn-canary", 1)
        .expect("reseal works");
    rows.push(resealed);

    for (i, row) in rows.iter().enumerate() {
        for text in envelope_texts(row) {
            assert_no_canary(&text, &format!("envelope {i}"));
        }
        assert!(
            !row.ciphertext
                .windows(CANARY.len())
                .any(|w| w == CANARY.as_bytes()),
            "envelope {i}: raw ciphertext holds the canary"
        );
    }

    // It comes back out of `unseal`, and only there.
    let opened = vault
        .unseal(rows.last().expect("row"), b"cred-0", b"conn-canary", 1)
        .expect("opens");
    assert_eq!(opened.as_slice(), secret.as_bytes());
}

#[test]
fn vault_errors_never_carry_the_canary() {
    let vault = Vault::new(&master(1), 1);
    let sealed = vault
        .seal(b"cred", b"conn", 1, CANARY.as_bytes())
        .expect("seal works");
    let mut tampered = sealed.clone();
    tampered.ciphertext[0] ^= 1;
    let mut unknown = sealed.clone();
    unknown.key_id = 9;
    let errors = [
        vault.unseal(&tampered, b"cred", b"conn", 1).map(|_| ()),
        vault
            .unseal(&sealed, CANARY.as_bytes(), b"conn", 1)
            .map(|_| ()),
        vault.unseal(&unknown, b"cred", b"conn", 1).map(|_| ()),
        vault.reseal(&tampered, b"cred", b"conn", 1).map(|_| ()),
    ];
    for result in errors {
        let err: VaultError = result.expect_err("tampered rows fail");
        assert_no_canary(&err.to_string(), "error Display");
        assert_no_canary(&format!("{err:?}"), "error Debug");
    }
}
