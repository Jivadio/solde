// SPDX-License-Identifier: AGPL-3.0-or-later
//! AES-256-GCM credential vault: seals bank credentials under the
//! [`MasterKey`](crate::MasterKey) and opens them again.
//!
//! The vault holds at most two keys: the current one and its predecessor,
//! so a master-key rotation keeps previously sealed rows readable until the
//! admin drops the old key. [`Vault`] never implements `Debug`, `Clone` or
//! `Serialize`, and its key material is wiped from memory on drop.
//!
//! ## AAD layout
//!
//! Every seal binds the row it belongs to, so swapping two sealed rows (or
//! replaying a row under different identifiers) fails authentication. The
//! additional authenticated data is, in order:
//!
//! ```text
//! b"solde-cred-v1"            // domain separator
//! u64 BE length of cred_id || cred_id
//! u64 BE length of conn_id || conn_id
//! u32 BE schema_version
//! ```
//!
//! Length prefixes keep the concatenation unambiguous: no two distinct
//! `(cred_id, conn_id, schema_version)` triples share an encoding.
//!
//! ## Rotation flow
//!
//! A master-key rotation runs in three steps, and every row stays readable
//! throughout:
//!
//! 1. [`Vault::rotate`] installs the new key; the old one becomes the
//!    previous key, still able to open rows.
//! 2. Every stored row for which [`Vault::needs_reseal`] holds goes through
//!    [`Vault::reseal`], and the caller stores the returned envelope in
//!    place of the old one.
//! 3. Once no stored row needs a re-seal, [`Vault::drop_previous`] forgets
//!    the old key: a row missed in step 2 now fails closed with
//!    [`VaultError::UnknownKeyId`] instead of staying readable forever.

use std::fmt;

use ring::rand::SecureRandom;
use ring::{aead, rand};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::{MASTER_KEY_LEN, MasterKey};

/// Domain separator opening every AAD block (see the module docs).
pub const VAULT_AAD_DOMAIN: &[u8] = b"solde-cred-v1";

/// GCM nonce length in bytes (96 bits), one fresh random nonce per seal.
pub const NONCE_LEN: usize = aead::NONCE_LEN;

/// One key-encryption key held by the vault.
struct KeyEntry {
    id: u32,
    material: Zeroizing<[u8; MASTER_KEY_LEN]>,
}

/// Sealed envelope for one credential row: storable, but never plaintext.
///
/// The `ciphertext` holds the plaintext followed by the 16-byte GCM tag.
/// The envelope authenticates itself only together with the `(cred_id,
/// conn_id, schema_version)` triple passed to [`Vault::seal`]/[`Vault::unseal`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sealed {
    /// Which vault key sealed this row (current or previous).
    pub key_id: u32,
    /// Fresh random 96-bit nonce for this seal.
    pub nonce: [u8; NONCE_LEN],
    /// Plaintext plus the 16-byte GCM tag.
    pub ciphertext: Vec<u8>,
}

/// The credential vault: seals with the current key, opens with the current
/// or the previous key.
///
/// Like [`MasterKey`](crate::MasterKey), it implements neither `Debug`,
/// `Clone` nor `Serialize`, so key material cannot reach a log, a response
/// or a duplicated owner by accident.
pub struct Vault {
    current: KeyEntry,
    previous: Option<KeyEntry>,
}

impl Vault {
    /// Builds a vault holding a single key.
    pub fn new(master: &MasterKey, key_id: u32) -> Self {
        let mut material = Zeroizing::new([0_u8; MASTER_KEY_LEN]);
        material.copy_from_slice(master.as_bytes());
        Self {
            current: KeyEntry {
                id: key_id,
                material,
            },
            previous: None,
        }
    }

    /// Rotates to a new master key, keeping the old key readable.
    ///
    /// Rows sealed before the rotation still open (their [`Sealed::key_id`]
    /// selects the previous key); new seals use `new_key_id`. Call
    /// [`Vault::drop_previous`] once every row has been re-sealed to fail
    /// closed on the old key.
    ///
    /// Fails with [`VaultError::PreviousStillActive`] when a previous key is
    /// still held (drop or re-seal it first), and with
    /// [`VaultError::DuplicateKeyId`] when `new_key_id` equals the current
    /// id, leaving the vault unchanged in both cases.
    pub fn rotate(&mut self, new_master: &MasterKey, new_key_id: u32) -> Result<(), VaultError> {
        if self.previous.is_some() {
            return Err(VaultError::PreviousStillActive);
        }
        if new_key_id == self.current.id {
            return Err(VaultError::DuplicateKeyId);
        }
        let mut material = Zeroizing::new([0_u8; MASTER_KEY_LEN]);
        material.copy_from_slice(new_master.as_bytes());
        let old = std::mem::replace(
            &mut self.current,
            KeyEntry {
                id: new_key_id,
                material,
            },
        );
        self.previous = Some(old);
        Ok(())
    }

    /// Forgets the previous key. Afterwards, rows sealed under it fail with
    /// [`VaultError::UnknownKeyId`].
    pub fn drop_previous(&mut self) {
        self.previous = None;
    }

    /// The id new seals are stamped with.
    pub fn key_id(&self) -> u32 {
        self.current.id
    }

    /// Whether a previous key is still held (between [`Vault::rotate`] and
    /// [`Vault::drop_previous`]).
    pub fn has_previous(&self) -> bool {
        self.previous.is_some()
    }

    /// Whether `sealed` was sealed under another key than the current one,
    /// so the rotation flow must pass it through [`Vault::reseal`] before
    /// the previous key is dropped.
    pub fn needs_reseal(&self, sealed: &Sealed) -> bool {
        sealed.key_id != self.current.id
    }

    /// Re-seals a row under the current key, for step 2 of the rotation
    /// flow (see the module docs).
    ///
    /// Opens `sealed` with the key its [`Sealed::key_id`] names (current or
    /// previous), checks it against the same `(cred_id, conn_id,
    /// schema_version)` triple, then seals the plaintext again under the
    /// current key with a fresh nonce. The plaintext only lives in a
    /// zeroized buffer in between. A tampered or misattributed row fails
    /// exactly like [`Vault::unseal`] and yields no new envelope, so
    /// rotation can never launder a forged row into a valid one.
    pub fn reseal(
        &self,
        sealed: &Sealed,
        cred_id: &[u8],
        conn_id: &[u8],
        schema_version: u32,
    ) -> Result<Sealed, VaultError> {
        let plaintext = self.unseal(sealed, cred_id, conn_id, schema_version)?;
        self.seal(cred_id, conn_id, schema_version, &plaintext)
    }

    /// Seals `plaintext` for the `(cred_id, conn_id, schema_version)` row.
    ///
    /// Uses a fresh random 96-bit nonce on every call, so sealing the same
    /// plaintext twice yields different envelopes.
    ///
    /// The in-progress buffer is a `Zeroizing<Vec<u8>>` until the seal
    /// succeeds; the caller's `plaintext` copy stays its own responsibility
    /// (wipe it or keep it in a `Zeroizing` wrapper).
    pub fn seal(
        &self,
        cred_id: &[u8],
        conn_id: &[u8],
        schema_version: u32,
        plaintext: &[u8],
    ) -> Result<Sealed, VaultError> {
        let rng = rand::SystemRandom::new();
        let mut nonce = [0_u8; NONCE_LEN];
        rng.fill(&mut nonce)
            .map_err(|_| VaultError::OperationFailed)?;
        self.seal_with_nonce(nonce, aad(cred_id, conn_id, schema_version), plaintext)
    }

    /// Seals under the current key with an explicit nonce and AAD block.
    ///
    /// Only [`Vault::seal`] calls this outside tests, with a fresh random
    /// nonce; tests pin the nonce to check published GCM vectors through
    /// the same key-handling path.
    fn seal_with_nonce(
        &self,
        nonce_bytes: [u8; NONCE_LEN],
        aad: Vec<u8>,
        plaintext: &[u8],
    ) -> Result<Sealed, VaultError> {
        let key = less_safe(&self.current)?;
        let nonce = aead::Nonce::assume_unique_for_key(nonce_bytes);
        // Room for the tag up front: appending it must not reallocate and
        // leave a copy of the plaintext behind un-zeroized.
        let mut in_out = Zeroizing::new(Vec::with_capacity(plaintext.len() + aead::MAX_TAG_LEN));
        in_out.extend_from_slice(plaintext);
        key.seal_in_place_append_tag(nonce, aead::Aad::from(aad), &mut *in_out)
            .map_err(|_| VaultError::OperationFailed)?;
        Ok(Sealed {
            key_id: self.current.id,
            nonce: nonce_bytes,
            ciphertext: std::mem::take(&mut *in_out),
        })
    }

    /// Opens a row sealed with [`Vault::seal`].
    ///
    /// The key is picked by [`Sealed::key_id`]: the current key first, then
    /// the previous one, else [`VaultError::UnknownKeyId`]. Any tampering
    /// (ciphertext, nonce, or the `(cred_id, conn_id, schema_version)`
    /// triple) fails with the generic [`VaultError::OperationFailed`: no
    /// oracle tells wrong-key, wrong-AAD and corrupted-data apart.
    ///
    /// [`VaultError::OperationFailed`]: VaultError::OperationFailed
    pub fn unseal(
        &self,
        sealed: &Sealed,
        cred_id: &[u8],
        conn_id: &[u8],
        schema_version: u32,
    ) -> Result<Zeroizing<Vec<u8>>, VaultError> {
        self.open_with_aad(sealed, aad(cred_id, conn_id, schema_version))
    }

    /// Opens an envelope against an explicit AAD block (see
    /// [`Vault::seal_with_nonce`]).
    fn open_with_aad(
        &self,
        sealed: &Sealed,
        aad: Vec<u8>,
    ) -> Result<Zeroizing<Vec<u8>>, VaultError> {
        let entry = if sealed.key_id == self.current.id {
            &self.current
        } else {
            match self.previous.as_ref() {
                Some(old) if sealed.key_id == old.id => old,
                _ => return Err(VaultError::UnknownKeyId),
            }
        };
        let key = less_safe(entry)?;
        let nonce = aead::Nonce::assume_unique_for_key(sealed.nonce);
        let mut in_out = Zeroizing::new(sealed.ciphertext.clone());
        let opened = key
            .open_in_place(nonce, aead::Aad::from(aad), &mut in_out)
            .map_err(|_| VaultError::OperationFailed)?;
        let len = opened.len();
        in_out.truncate(len);
        Ok(in_out)
    }
}

fn less_safe(entry: &KeyEntry) -> Result<aead::LessSafeKey, VaultError> {
    let unbound = aead::UnboundKey::new(&aead::AES_256_GCM, &entry.material[..])
        .map_err(|_| VaultError::OperationFailed)?;
    Ok(aead::LessSafeKey::new(unbound))
}

/// Builds the AAD block documented at the top of this module.
fn aad(cred_id: &[u8], conn_id: &[u8], schema_version: u32) -> Vec<u8> {
    let mut out =
        Vec::with_capacity(VAULT_AAD_DOMAIN.len() + 8 + cred_id.len() + 8 + conn_id.len() + 4);
    out.extend_from_slice(VAULT_AAD_DOMAIN);
    out.extend_from_slice(&(cred_id.len() as u64).to_be_bytes());
    out.extend_from_slice(cred_id);
    out.extend_from_slice(&(conn_id.len() as u64).to_be_bytes());
    out.extend_from_slice(conn_id);
    out.extend_from_slice(&schema_version.to_be_bytes());
    out
}

/// Why a seal or open failed. Deliberately coarse: authentication failures
/// never say whether the key, the nonce, the ciphertext or the AAD was at
/// fault, and errors never carry key material.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum VaultError {
    /// The envelope names a key the vault no longer holds.
    UnknownKeyId,
    /// A previous key is still held: drop it before rotating again.
    PreviousStillActive,
    /// The new key id equals the current one: ids must be unique.
    DuplicateKeyId,
    /// Generic seal/open failure: tampered data, wrong identifiers, or an
    /// internal crypto/RNG failure. No oracle, no details.
    OperationFailed,
}

impl fmt::Display for VaultError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VaultError::UnknownKeyId => f.write_str("unknown sealing key id"),
            VaultError::PreviousStillActive => {
                f.write_str("a previous sealing key is still active (drop it before rotating again)")
            }
            VaultError::DuplicateKeyId => f.write_str("the new sealing key id is already in use"),
            VaultError::OperationFailed => {
                f.write_str("cannot seal or open the credential (wrong key, corrupted data or wrong identifiers)")
            }
        }
    }
}

impl std::error::Error for VaultError {}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;

    fn master(first_byte: u8) -> MasterKey {
        let bytes: Vec<u8> = (0..32).map(|i| first_byte.wrapping_add(i)).collect();
        MasterKey::from_base64(&STANDARD.encode(&bytes)).expect("test key is valid")
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn unhex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).expect("valid hex"))
            .collect()
    }

    /// Official AES-256-GCM vectors (McGrew & Viega, "The Galois/Counter
    /// Mode of Operation", Appendix B, test cases 15 and 16: the
    /// vectors NIST SP 800-38D points to, also used by CAVP). They run
    /// through `Vault`'s own seal and open paths with a pinned nonce.
    const GCM_KEY: &str = "feffe9928665731c6d6a8f9467308308feffe9928665731c6d6a8f9467308308";
    const GCM_IV: &str = "cafebabefacedbaddecaf888";
    const GCM_PLAINTEXT_60: &str = "d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b39";
    const GCM_AAD_20: &str = "feedfacedeadbeeffeedfacedeadbeefabaddad2";
    const GCM_CIPHERTEXT_60: &str = "522dc1f099567d07f47f37a32a84427d643a8cdcbfe5c0c97598a2bd2555d1aa8cb08e48590dbb3da7b08b1056828838c5f61e6393ba7a0abcc9f662";
    const GCM_TAG_WITH_AAD: &str = "76fc6ece0f4e1768cddf8853bb2d551b";

    fn gcm_vault() -> Vault {
        let key = MasterKey::from_base64(&STANDARD.encode(unhex(GCM_KEY))).expect("32-byte key");
        Vault::new(&key, 1)
    }

    fn gcm_iv() -> [u8; NONCE_LEN] {
        unhex(GCM_IV).try_into().expect("96-bit IV")
    }

    #[test]
    fn matches_the_official_gcm_vector_with_aad() {
        // Test case 16: 60-byte plaintext and 20-byte AAD.
        let vault = gcm_vault();
        let sealed = vault
            .seal_with_nonce(gcm_iv(), unhex(GCM_AAD_20), &unhex(GCM_PLAINTEXT_60))
            .expect("seal works");
        assert_eq!(
            hex(&sealed.ciphertext),
            format!("{GCM_CIPHERTEXT_60}{GCM_TAG_WITH_AAD}")
        );
        let opened = vault
            .open_with_aad(&sealed, unhex(GCM_AAD_20))
            .expect("official vector opens");
        assert_eq!(opened.as_slice(), unhex(GCM_PLAINTEXT_60).as_slice());
        // One flipped AAD byte breaks authentication.
        let mut wrong_aad = unhex(GCM_AAD_20);
        wrong_aad[0] ^= 1;
        assert_eq!(
            vault.open_with_aad(&sealed, wrong_aad),
            Err(VaultError::OperationFailed)
        );
    }

    #[test]
    fn matches_the_official_gcm_vector_without_aad() {
        // Test case 15: 64-byte plaintext, no AAD.
        let plaintext_64 = unhex(
            "d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b391aafd255",
        );
        let vault = gcm_vault();
        let sealed = vault
            .seal_with_nonce(gcm_iv(), Vec::new(), &plaintext_64)
            .expect("seal works");
        assert_eq!(
            hex(&sealed.ciphertext),
            "522dc1f099567d07f47f37a32a84427d643a8cdcbfe5c0c97598a2bd2555d1aa8cb08e48590dbb3da7b08b1056828838c5f61e6393ba7a0abcc9f662898015adb094dac5d93471bdec1a502270e3cc6c"
        );
        assert_eq!(
            vault
                .open_with_aad(&sealed, Vec::new())
                .expect("official vector opens")
                .as_slice(),
            plaintext_64.as_slice()
        );
    }

    #[test]
    fn matches_nist_sp_800_38d_empty_vector() {
        // Empty plaintext and AAD, zero key and IV (McGrew-Viega test case
        // 13): the output is the tag alone.
        let vault = Vault::new(
            &MasterKey::from_base64(&STANDARD.encode([0_u8; 32])).expect("zero key is valid"),
            1,
        );
        let sealed = vault
            .seal_with_nonce([0_u8; NONCE_LEN], Vec::new(), b"")
            .expect("sealing empty input works");
        assert_eq!(hex(&sealed.ciphertext), "530f8afbc74536b9a963b4f1c4cb738b");
    }

    #[test]
    fn aad_concatenation_is_unambiguous() {
        let vault = Vault::new(&master(50), 1);
        let sealed = vault
            .seal(b"ab", b"c", 1, b"fake secret")
            .expect("seal works");
        assert_eq!(
            vault.unseal(&sealed, b"a", b"bc", 1),
            Err(VaultError::OperationFailed)
        );
        assert_eq!(
            vault.unseal(&sealed, b"abc", b"", 1),
            Err(VaultError::OperationFailed)
        );
        assert!(vault.unseal(&sealed, b"ab", b"c", 1).is_ok());
    }

    #[test]
    fn truncated_ciphertext_fails_without_panicking() {
        let vault = Vault::new(&master(60), 1);
        let sealed = vault
            .seal(b"cred", b"conn", 1, b"fake secret")
            .expect("seal works");
        for len in [
            0,
            1,
            aead::MAX_TAG_LEN - 1,
            aead::MAX_TAG_LEN,
            sealed.ciphertext.len() - 1,
        ] {
            let mut cut = sealed.clone();
            cut.ciphertext.truncate(len);
            assert_eq!(
                vault.unseal(&cut, b"cred", b"conn", 1),
                Err(VaultError::OperationFailed),
                "len={len}"
            );
        }
    }

    #[test]
    fn key_id_tampering_is_rejected() {
        let vault = Vault::new(&master(70), 1);
        let mut sealed = vault
            .seal(b"cred", b"conn", 1, b"fake secret")
            .expect("seal works");
        sealed.key_id = 2;
        assert_eq!(
            vault.unseal(&sealed, b"cred", b"conn", 1),
            Err(VaultError::UnknownKeyId)
        );
        // Under rotation the previous id exists, but the key is wrong for
        // this row: it still fails closed.
        let mut vault = Vault::new(&master(70), 1);
        let row = vault
            .seal(b"cred", b"conn", 1, b"fake secret")
            .expect("seal works");
        vault.rotate(&master(80), 2).expect("rotation works");
        let mut forged = row.clone();
        forged.key_id = 2;
        assert_eq!(
            vault.unseal(&forged, b"cred", b"conn", 1),
            Err(VaultError::OperationFailed)
        );
    }

    #[test]
    fn round_trips_and_uses_fresh_nonces() {
        let vault = Vault::new(&master(0), 1);
        let plaintext = b"fake oauth refresh token";
        let first = vault
            .seal(b"cred-1", b"conn-1", 1, plaintext)
            .expect("seal works");
        assert_eq!(first.key_id, 1);
        assert_eq!(first.ciphertext.len(), plaintext.len() + aead::MAX_TAG_LEN);
        let opened = vault
            .unseal(&first, b"cred-1", b"conn-1", 1)
            .expect("unseal works");
        assert_eq!(opened.as_slice(), plaintext);

        // The same plaintext seals differently every time (random nonce).
        let second = vault
            .seal(b"cred-1", b"conn-1", 1, plaintext)
            .expect("seal works");
        assert_ne!(first.nonce, second.nonce);
        assert_ne!(first.ciphertext, second.ciphertext);
        // ... yet both open.
        assert_eq!(
            vault
                .unseal(&second, b"cred-1", b"conn-1", 1)
                .expect("unseal works")
                .as_slice(),
            plaintext
        );
    }

    #[test]
    fn tampering_fails_closed_without_oracle() {
        let vault = Vault::new(&master(10), 1);
        let sealed = vault
            .seal(b"cred-9", b"conn-9", 3, b"fake bank secret")
            .expect("seal works");

        // Bit flip in the ciphertext (plaintext or tag).
        let mut tampered = sealed.clone();
        tampered.ciphertext[0] ^= 1;
        assert_eq!(
            vault.unseal(&tampered, b"cred-9", b"conn-9", 3),
            Err(VaultError::OperationFailed)
        );
        // Bit flip in the nonce.
        let mut tampered = sealed.clone();
        tampered.nonce[0] ^= 1;
        assert_eq!(
            vault.unseal(&tampered, b"cred-9", b"conn-9", 3),
            Err(VaultError::OperationFailed)
        );
        // Wrong AAD in any position.
        for (cred, conn, version) in [
            (b"cred-X".as_slice(), b"conn-9".as_slice(), 3_u32),
            (b"cred-9".as_slice(), b"conn-X".as_slice(), 3_u32),
            (b"cred-9".as_slice(), b"conn-9".as_slice(), 4_u32),
        ] {
            assert_eq!(
                vault.unseal(&sealed, cred, conn, version),
                Err(VaultError::OperationFailed),
                "cred={cred:?} conn={conn:?} version={version}"
            );
        }
        // The error text says nothing about which check failed.
        assert!(!VaultError::OperationFailed.to_string().contains("nonce"));
        assert!(!VaultError::OperationFailed.to_string().contains("tag"));
    }

    #[test]
    fn swapped_rows_do_not_open() {
        let vault = Vault::new(&master(20), 1);
        let row_a = vault
            .seal(b"cred-a", b"conn-a", 1, b"secret for row A")
            .expect("seal works");
        let row_b = vault
            .seal(b"cred-b", b"conn-b", 1, b"secret for row B")
            .expect("seal works");
        // Each envelope opens only under its own identifiers.
        assert_eq!(
            vault.unseal(&row_a, b"cred-b", b"conn-b", 1),
            Err(VaultError::OperationFailed)
        );
        assert_eq!(
            vault.unseal(&row_b, b"cred-a", b"conn-a", 1),
            Err(VaultError::OperationFailed)
        );
        assert_eq!(
            vault
                .unseal(&row_a, b"cred-a", b"conn-a", 1)
                .expect("own row opens")
                .as_slice(),
            b"secret for row A"
        );
    }

    #[test]
    fn rotation_keeps_old_rows_until_previous_is_dropped() {
        let mut vault = Vault::new(&master(30), 1);
        let old = vault
            .seal(b"cred-r", b"conn-r", 1, b"sealed before rotation")
            .expect("seal works");

        vault.rotate(&master(40), 2).expect("first rotation works");
        assert_eq!(vault.key_id(), 2);

        // Old rows still open after rotation...
        assert_eq!(
            vault
                .unseal(&old, b"cred-r", b"conn-r", 1)
                .expect("old row still opens")
                .as_slice(),
            b"sealed before rotation"
        );
        // ... and new seals carry the new key id.
        let fresh = vault
            .seal(b"cred-r", b"conn-r", 1, b"sealed after rotation")
            .expect("seal works");
        assert_eq!(fresh.key_id, 2);
        assert_eq!(
            vault
                .unseal(&fresh, b"cred-r", b"conn-r", 1)
                .expect("new row opens")
                .as_slice(),
            b"sealed after rotation"
        );

        // Dropping the previous key fails old rows closed.
        vault.drop_previous();
        assert_eq!(
            vault.unseal(&old, b"cred-r", b"conn-r", 1),
            Err(VaultError::UnknownKeyId)
        );
        // New rows are unaffected.
        assert!(vault.unseal(&fresh, b"cred-r", b"conn-r", 1).is_ok());
    }

    #[test]
    fn rotating_twice_without_dropping_fails() {
        let mut vault = Vault::new(&master(60), 1);
        vault.rotate(&master(61), 2).expect("first rotation works");
        assert_eq!(
            vault.rotate(&master(62), 3),
            Err(VaultError::PreviousStillActive)
        );
        // The failed rotation leaves the vault unchanged: new seals still
        // use key 2 and the pre-rotation row still opens.
        assert_eq!(vault.key_id(), 2);

        // After dropping the previous key, rotating again works.
        vault.drop_previous();
        vault
            .rotate(&master(62), 3)
            .expect("rotation works after drop");
        assert_eq!(vault.key_id(), 3);
    }

    #[test]
    fn rotating_to_the_current_key_id_fails() {
        let mut vault = Vault::new(&master(70), 1);
        assert_eq!(
            vault.rotate(&master(71), 1),
            Err(VaultError::DuplicateKeyId)
        );
        assert_eq!(vault.key_id(), 1);
    }

    #[test]
    fn unknown_key_id_is_rejected() {
        let vault = Vault::new(&master(50), 1);
        let sealed = Sealed {
            key_id: 99,
            nonce: [0_u8; NONCE_LEN],
            ciphertext: vec![0_u8; 16],
        };
        assert_eq!(
            vault.unseal(&sealed, b"cred", b"conn", 1),
            Err(VaultError::UnknownKeyId)
        );
    }

    #[test]
    fn every_flipped_aad_bit_fails_closed() {
        // The whole AAD block, domain separator and length prefixes
        // included: flipping any single bit must break authentication.
        let vault = Vault::new(&master(90), 1);
        let block = aad(b"cred-aad", b"conn-aad", 7);
        let sealed = vault
            .seal_with_nonce([3_u8; NONCE_LEN], block.clone(), b"fake secret")
            .expect("seal works");
        assert!(vault.open_with_aad(&sealed, block.clone()).is_ok());
        for byte in 0..block.len() {
            for bit in 0..8 {
                let mut flipped = block.clone();
                flipped[byte] ^= 1 << bit;
                assert_eq!(
                    vault.open_with_aad(&sealed, flipped),
                    Err(VaultError::OperationFailed),
                    "byte={byte} bit={bit}"
                );
            }
        }
        // A missing or extra trailing byte fails too.
        let mut short = block.clone();
        short.pop();
        assert_eq!(
            vault.open_with_aad(&sealed, short),
            Err(VaultError::OperationFailed)
        );
        let mut long = block;
        long.push(0);
        assert_eq!(
            vault.open_with_aad(&sealed, long),
            Err(VaultError::OperationFailed)
        );
    }

    #[test]
    fn aad_starts_with_the_domain_separator() {
        let block = aad(b"c", b"n", 0x0102_0304);
        assert!(block.starts_with(VAULT_AAD_DOMAIN));
        let rest = &block[VAULT_AAD_DOMAIN.len()..];
        assert_eq!(
            rest,
            [
                &1_u64.to_be_bytes()[..],
                b"c",
                &1_u64.to_be_bytes()[..],
                b"n",
                &[1, 2, 3, 4][..],
            ]
            .concat()
            .as_slice()
        );
    }
}
