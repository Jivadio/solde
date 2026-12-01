// SPDX-License-Identifier: AGPL-3.0-or-later
//! Tamper tests on a sealed row, through the public API: one flipped bit
//! anywhere (ciphertext, tag, nonce, key id, or any of the identifiers
//! bound in the AAD) must fail closed, with the generic error or, for a
//! key id the vault does not hold, `UnknownKeyId`. Never a plaintext.
//! Flips inside the AAD block itself (domain separator, length prefixes)
//! are covered by the `vault` unit tests. All data is fake.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use solde_secrets::{MasterKey, Sealed, Vault, VaultError};

const CRED: &[u8] = b"cred-tamper";
const CONN: &[u8] = b"conn-tamper";
const VERSION: u32 = 1;
const PLAINTEXT: &[u8] = b"fake bank password for the tamper test";
const TAG_LEN: usize = 16;

fn master(first_byte: u8) -> MasterKey {
    let bytes: Vec<u8> = (0..32).map(|i| first_byte.wrapping_add(i)).collect();
    MasterKey::from_base64(&STANDARD.encode(bytes)).expect("test key is valid")
}

fn sealed_row(vault: &Vault) -> Sealed {
    vault
        .seal(CRED, CONN, VERSION, PLAINTEXT)
        .expect("seal works")
}

fn assert_fails(
    vault: &Vault,
    sealed: &Sealed,
    cred: &[u8],
    conn: &[u8],
    version: u32,
    what: &str,
) {
    match vault.unseal(sealed, cred, conn, version) {
        Err(VaultError::OperationFailed) => {}
        Err(other) => panic!("{what}: expected the generic error, got {other:?}"),
        Ok(_) => panic!("{what}: a tampered row opened"),
    }
}

/// Every single-bit flip of `bytes`, as a fresh copy.
fn bit_flips(bytes: &[u8]) -> impl Iterator<Item = (usize, u8, Vec<u8>)> + '_ {
    (0..bytes.len()).flat_map(move |byte| {
        (0..8).map(move |bit| {
            let mut out = bytes.to_vec();
            out[byte] ^= 1 << bit;
            (byte, bit, out)
        })
    })
}

#[test]
fn the_untampered_row_opens() {
    let vault = Vault::new(&master(1), 1);
    let sealed = sealed_row(&vault);
    assert_eq!(sealed.ciphertext.len(), PLAINTEXT.len() + TAG_LEN);
    assert_eq!(
        vault
            .unseal(&sealed, CRED, CONN, VERSION)
            .expect("opens")
            .as_slice(),
        PLAINTEXT
    );
}

#[test]
fn every_flipped_ciphertext_bit_fails() {
    let vault = Vault::new(&master(1), 1);
    let sealed = sealed_row(&vault);
    let body = sealed.ciphertext.len() - TAG_LEN;
    for (byte, bit, flipped) in bit_flips(&sealed.ciphertext[..body]) {
        let mut tampered = sealed.clone();
        tampered.ciphertext[..body].copy_from_slice(&flipped);
        assert_fails(
            &vault,
            &tampered,
            CRED,
            CONN,
            VERSION,
            &format!("ciphertext byte={byte} bit={bit}"),
        );
    }
}

#[test]
fn every_flipped_tag_bit_fails() {
    let vault = Vault::new(&master(1), 1);
    let sealed = sealed_row(&vault);
    let body = sealed.ciphertext.len() - TAG_LEN;
    for (byte, bit, flipped) in bit_flips(&sealed.ciphertext[body..]) {
        let mut tampered = sealed.clone();
        tampered.ciphertext[body..].copy_from_slice(&flipped);
        assert_fails(
            &vault,
            &tampered,
            CRED,
            CONN,
            VERSION,
            &format!("tag byte={byte} bit={bit}"),
        );
    }
}

#[test]
fn every_flipped_nonce_bit_fails() {
    let vault = Vault::new(&master(1), 1);
    let sealed = sealed_row(&vault);
    for (byte, bit, flipped) in bit_flips(&sealed.nonce) {
        let mut tampered = sealed.clone();
        tampered.nonce.copy_from_slice(&flipped);
        assert_fails(
            &vault,
            &tampered,
            CRED,
            CONN,
            VERSION,
            &format!("nonce byte={byte} bit={bit}"),
        );
    }
}

#[test]
fn every_flipped_key_id_bit_fails() {
    // Without rotation: every other id is unknown.
    let vault = Vault::new(&master(1), 1);
    let sealed = sealed_row(&vault);
    for bit in 0..32 {
        let mut tampered = sealed.clone();
        tampered.key_id ^= 1 << bit;
        assert_eq!(
            vault.unseal(&tampered, CRED, CONN, VERSION).map(|_| ()),
            Err(VaultError::UnknownKeyId),
            "key id bit={bit}"
        );
    }

    // With rotation: a flip that lands on the other held key id selects a
    // real key, which is the wrong one for this row, and still fails.
    let mut vault = Vault::new(&master(1), 2);
    let old = sealed_row(&vault);
    vault.rotate(&master(50), 3).expect("rotation works");
    let new = sealed_row(&vault);
    for (row, name) in [(&old, "old row"), (&new, "new row")] {
        for bit in 0..32 {
            let mut tampered = row.clone();
            tampered.key_id ^= 1 << bit;
            let result = vault.unseal(&tampered, CRED, CONN, VERSION).map(|_| ());
            if tampered.key_id == 2 || tampered.key_id == 3 {
                // 2 ^ 1 == 3 and 3 ^ 1 == 2: the other held key.
                assert_eq!(result, Err(VaultError::OperationFailed), "{name} bit={bit}");
            } else {
                assert_eq!(result, Err(VaultError::UnknownKeyId), "{name} bit={bit}");
            }
        }
    }
}

#[test]
fn every_flipped_identifier_bit_fails() {
    let vault = Vault::new(&master(1), 1);
    let sealed = sealed_row(&vault);
    for (byte, bit, cred) in bit_flips(CRED) {
        assert_fails(
            &vault,
            &sealed,
            &cred,
            CONN,
            VERSION,
            &format!("cred_id byte={byte} bit={bit}"),
        );
    }
    for (byte, bit, conn) in bit_flips(CONN) {
        assert_fails(
            &vault,
            &sealed,
            CRED,
            &conn,
            VERSION,
            &format!("conn_id byte={byte} bit={bit}"),
        );
    }
    for bit in 0..32 {
        assert_fails(
            &vault,
            &sealed,
            CRED,
            CONN,
            VERSION ^ (1 << bit),
            &format!("schema_version bit={bit}"),
        );
    }
}

#[test]
fn appended_or_dropped_bytes_fail() {
    let vault = Vault::new(&master(1), 1);
    let sealed = sealed_row(&vault);
    let mut longer = sealed.clone();
    longer.ciphertext.push(0);
    assert_fails(
        &vault,
        &longer,
        CRED,
        CONN,
        VERSION,
        "appended ciphertext byte",
    );
    let mut shorter = sealed.clone();
    shorter.ciphertext.pop();
    assert_fails(&vault, &shorter, CRED, CONN, VERSION, "dropped tag byte");
    let mut no_tag = sealed.clone();
    no_tag.ciphertext.truncate(PLAINTEXT.len());
    assert_fails(&vault, &no_tag, CRED, CONN, VERSION, "stripped tag");
}

#[test]
fn a_row_sealed_under_another_master_key_fails() {
    // Same key id, different key material: an attacker cannot mint rows.
    let vault = Vault::new(&master(1), 1);
    let other = Vault::new(&master(2), 1);
    assert_fails(
        &vault,
        &sealed_row(&other),
        CRED,
        CONN,
        VERSION,
        "foreign key",
    );
}
