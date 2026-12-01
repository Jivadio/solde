// SPDX-License-Identifier: AGPL-3.0-or-later
//! The master-key rotation flow, end to end through the public API:
//! rotate, re-seal every old row, drop the previous key (see the `vault`
//! module docs and `docs/adr/0002-crypto-rotation.md`). All data is fake.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use solde_secrets::{MasterKey, Sealed, Vault, VaultError};

fn master(first_byte: u8) -> MasterKey {
    let bytes: Vec<u8> = (0..32).map(|i| first_byte.wrapping_add(i)).collect();
    MasterKey::from_base64(&STANDARD.encode(bytes)).expect("test key is valid")
}

/// One stored credential row: its identifiers and its envelope.
struct Row {
    cred_id: Vec<u8>,
    conn_id: Vec<u8>,
    schema_version: u32,
    plaintext: Vec<u8>,
    sealed: Sealed,
}

fn rows(vault: &Vault, count: u8) -> Vec<Row> {
    (0..count)
        .map(|i| {
            let cred_id = format!("cred-{i}").into_bytes();
            let conn_id = format!("conn-{}", i % 3).into_bytes();
            let plaintext = format!("fake secret number {i}").into_bytes();
            let sealed = vault
                .seal(&cred_id, &conn_id, 1, &plaintext)
                .expect("seal works");
            Row {
                cred_id,
                conn_id,
                schema_version: 1,
                plaintext,
                sealed,
            }
        })
        .collect()
}

fn opens(vault: &Vault, row: &Row) -> Result<Vec<u8>, VaultError> {
    vault
        .unseal(&row.sealed, &row.cred_id, &row.conn_id, row.schema_version)
        .map(|plain| plain.to_vec())
}

#[test]
fn full_rotation_flow_keeps_every_row_readable() {
    let mut vault = Vault::new(&master(1), 1);
    let mut stored = rows(&vault, 8);
    assert!(!vault.has_previous());
    assert!(stored.iter().all(|row| !vault.needs_reseal(&row.sealed)));

    // Step 1: rotate. Old rows still open and now need a re-seal.
    vault.rotate(&master(100), 2).expect("rotation works");
    assert!(vault.has_previous());
    for row in &stored {
        assert!(vault.needs_reseal(&row.sealed));
        assert_eq!(opens(&vault, row).expect("old row opens"), row.plaintext);
    }

    // Step 2: re-seal every row that needs it, storing the new envelope.
    for row in &mut stored {
        let old = row.sealed.clone();
        row.sealed = vault
            .reseal(&old, &row.cred_id, &row.conn_id, row.schema_version)
            .expect("reseal works");
        assert_eq!(row.sealed.key_id, 2);
        assert_ne!(row.sealed.nonce, old.nonce, "fresh nonce on reseal");
        assert!(!vault.needs_reseal(&row.sealed));
    }

    // Step 3: drop the previous key. Every re-sealed row still opens.
    vault.drop_previous();
    assert!(!vault.has_previous());
    for row in &stored {
        assert_eq!(
            opens(&vault, row).expect("resealed row opens"),
            row.plaintext
        );
    }

    // And a second rotation runs the same way.
    vault
        .rotate(&master(200), 3)
        .expect("second rotation works");
    for row in &mut stored {
        row.sealed = vault
            .reseal(&row.sealed, &row.cred_id, &row.conn_id, row.schema_version)
            .expect("reseal works");
    }
    vault.drop_previous();
    for row in &stored {
        assert_eq!(row.sealed.key_id, 3);
        assert_eq!(opens(&vault, row).expect("row opens"), row.plaintext);
    }
}

#[test]
fn a_row_missed_by_the_reseal_fails_closed_after_the_drop() {
    let mut vault = Vault::new(&master(1), 1);
    let mut stored = rows(&vault, 3);
    vault.rotate(&master(100), 2).expect("rotation works");
    // Only the first two rows get re-sealed.
    for row in stored.iter_mut().take(2) {
        row.sealed = vault
            .reseal(&row.sealed, &row.cred_id, &row.conn_id, row.schema_version)
            .expect("reseal works");
    }
    vault.drop_previous();
    assert!(opens(&vault, &stored[0]).is_ok());
    assert!(opens(&vault, &stored[1]).is_ok());
    assert_eq!(opens(&vault, &stored[2]), Err(VaultError::UnknownKeyId));
    assert_eq!(
        vault.reseal(
            &stored[2].sealed,
            &stored[2].cred_id,
            &stored[2].conn_id,
            stored[2].schema_version
        ),
        Err(VaultError::UnknownKeyId)
    );
}

#[test]
fn reseal_never_launders_a_tampered_or_misattributed_row() {
    let mut vault = Vault::new(&master(1), 1);
    let stored = rows(&vault, 2);
    vault.rotate(&master(100), 2).expect("rotation works");

    // A flipped ciphertext bit.
    let mut tampered = stored[0].sealed.clone();
    tampered.ciphertext[0] ^= 1;
    assert_eq!(
        vault.reseal(&tampered, &stored[0].cred_id, &stored[0].conn_id, 1),
        Err(VaultError::OperationFailed)
    );
    // Row B's envelope re-sealed under row A's identifiers.
    assert_eq!(
        vault.reseal(&stored[1].sealed, &stored[0].cred_id, &stored[0].conn_id, 1),
        Err(VaultError::OperationFailed)
    );
    // A forged key id that points at the new key.
    let mut forged = stored[0].sealed.clone();
    forged.key_id = 2;
    assert_eq!(
        vault.reseal(&forged, &stored[0].cred_id, &stored[0].conn_id, 1),
        Err(VaultError::OperationFailed)
    );
}

#[test]
fn reseal_of_a_current_row_refreshes_its_nonce() {
    let vault = Vault::new(&master(1), 1);
    let stored = rows(&vault, 1);
    let row = &stored[0];
    let again = vault
        .reseal(&row.sealed, &row.cred_id, &row.conn_id, row.schema_version)
        .expect("reseal works");
    assert_eq!(again.key_id, 1);
    assert_ne!(again.nonce, row.sealed.nonce);
    assert_eq!(
        vault
            .unseal(&again, &row.cred_id, &row.conn_id, row.schema_version)
            .expect("opens")
            .as_slice(),
        row.plaintext.as_slice()
    );
}

#[test]
fn rotation_refusals_leave_old_rows_readable() {
    let mut vault = Vault::new(&master(1), 1);
    let stored = rows(&vault, 1);
    assert_eq!(vault.rotate(&master(2), 1), Err(VaultError::DuplicateKeyId));
    vault.rotate(&master(3), 2).expect("rotation works");
    assert_eq!(
        vault.rotate(&master(4), 3),
        Err(VaultError::PreviousStillActive)
    );
    assert_eq!(vault.key_id(), 2);
    assert_eq!(
        opens(&vault, &stored[0]).expect("opens"),
        stored[0].plaintext
    );
}
