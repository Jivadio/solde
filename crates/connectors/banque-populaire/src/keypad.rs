// SPDX-License-Identifier: AGPL-3.0-or-later
//! The virtual keypad.
//!
//! The password step carries ten keys, each an opaque id and an image of one
//! digit, in an order that changes at every login. The bank never receives
//! the password: it receives the ids of the keys the user would click,
//! joined by one space. To type the password without the user, the connector
//! must therefore know which digit each image shows.
//!
//! It recognises images by the SHA-256 of their bytes, against a table of
//! known images ([`KeypadDigits`]). That only works if the bank draws each
//! digit with the same image at every login, which is fact 2 of the S2
//! study's conditional go (`docs/spikes/S2-banque-populaire.md` § 7), still
//! to be measured. Until the maintainer records the table from the probe's
//! keypad images ([`KNOWN_KEYS`] is empty), every login stops at the keypad,
//! **before** the password is sent: a keypad the connector cannot read never
//! costs a password attempt.

use std::collections::BTreeMap;

use solde_connector_sdk::SecretString;

use crate::protocol::Key;

/// The images the connector recognises: `(SHA-256 of the image bytes, digit)`.
///
/// Empty until S2 § 7 fact 2 is measured on a real account: the probe's
/// `precheck` keeps the ten images of each keypad, the maintainer reads the
/// digit on each and records its hash here (hashes only, no image).
pub const KNOWN_KEYS: &[(&str, u8)] = &[];

/// Which digit each known keypad image shows.
#[derive(Clone, Default)]
pub struct KeypadDigits {
    by_fingerprint: BTreeMap<String, u8>,
}

/// Why the password cannot be typed. Never carries a digit or a key id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeypadError {
    /// A key image is not in the table, or the ten keys are not the ten
    /// digits: the keypad changed, or the table is not recorded yet.
    Unrecognised,
    /// The stored password is not made of digits only.
    NotDigits,
    /// The stored password does not have the length the bank announced.
    Length,
}

impl KeypadDigits {
    /// The table compiled into the connector ([`KNOWN_KEYS`]).
    pub fn known() -> Self {
        Self::from_pairs(
            KNOWN_KEYS
                .iter()
                .map(|(fingerprint, digit)| ((*fingerprint).to_owned(), *digit)),
        )
    }

    /// A table from `(SHA-256 hex of the image bytes, digit)` pairs (tests,
    /// and the table recorded from the study). Digits above 9 are ignored.
    pub fn from_pairs(pairs: impl IntoIterator<Item = (String, u8)>) -> Self {
        Self {
            by_fingerprint: pairs
                .into_iter()
                .filter(|(_, digit)| *digit <= 9)
                .map(|(fingerprint, digit)| (fingerprint.to_ascii_lowercase(), digit))
                .collect(),
        }
    }

    /// The `IDToken1` value for `password`: the ids of the keys showing its
    /// digits, in order, joined by one space.
    ///
    /// All ten keys must be recognised and show the ten digits exactly once
    /// before anything is typed: a keypad that drifted even by one image is
    /// refused as a whole, so a wrong mapping can never send a wrong password.
    pub(crate) fn type_password(
        &self,
        keys: &[Key],
        password: &str,
        size: (Option<u64>, Option<u64>),
    ) -> Result<SecretString, KeypadError> {
        let mut by_digit: [Option<&str>; 10] = [None; 10];
        for key in keys {
            let digit = key
                .fingerprint
                .as_ref()
                .and_then(|fingerprint| self.by_fingerprint.get(fingerprint))
                .ok_or(KeypadError::Unrecognised)?;
            let slot = by_digit
                .get_mut(usize::from(*digit))
                .ok_or(KeypadError::Unrecognised)?;
            if slot.is_some() {
                return Err(KeypadError::Unrecognised);
            }
            *slot = Some(key.id.as_str());
        }
        if keys.len() != 10 || by_digit.iter().any(Option::is_none) {
            return Err(KeypadError::Unrecognised);
        }
        if password.is_empty() || !password.bytes().all(|b| b.is_ascii_digit()) {
            return Err(KeypadError::NotDigits);
        }
        let length = password.len() as u64;
        let (min, max) = size;
        if min.is_some_and(|min| length < min) || max.is_some_and(|max| length > max) {
            return Err(KeypadError::Length);
        }
        let mut ids = Vec::with_capacity(password.len());
        for byte in password.bytes() {
            let id = by_digit
                .get(usize::from(byte - b'0'))
                .copied()
                .flatten()
                .ok_or(KeypadError::Unrecognised)?;
            ids.push(id);
        }
        Ok(SecretString::new(ids.join(" ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(id: &str, fingerprint: &str) -> Key {
        Key {
            id: id.to_owned(),
            fingerprint: Some(fingerprint.to_owned()),
        }
    }

    /// Keys in a shuffled order: key `k{n}` shows digit `(n * 3) % 10`.
    fn keypad() -> (Vec<Key>, KeypadDigits) {
        let keys = (0..10).map(|n| key(&format!("k{n}"), &format!("img{n}")));
        let table = (0..10).map(|n| (format!("img{n}"), (n * 3) % 10));
        (keys.collect(), KeypadDigits::from_pairs(table))
    }

    /// A fake password of `len` random digits: no literal credentials in the
    /// code. The length only bounds the loop and never flows into the value
    /// (CodeQL reads a literal reaching a password as a hard-coded one).
    fn fake_digits(len: usize) -> String {
        let mut digits = String::new();
        while digits.len() < len {
            let random = solde_connector_sdk::crypto::uuid_v4().expect("random");
            for digit in random.chars().filter(char::is_ascii_digit) {
                if digits.len() >= len {
                    break;
                }
                digits.push(digit);
            }
        }
        digits
    }

    #[test]
    fn types_the_key_ids_of_the_digits() {
        let (keys, table) = keypad();
        let password = fake_digits(6);
        let typed = table
            .type_password(&keys, &password, (Some(4), Some(8)))
            .expect("typed");
        // Digit `d` is on key `k{n}` with `(n * 3) % 10 == d`, so `n = (d * 7) % 10`.
        let expected: Vec<String> = password
            .chars()
            .filter_map(|c| c.to_digit(10))
            .map(|d| format!("k{}", (d * 7) % 10))
            .collect();
        assert_eq!(typed.expose(), expected.join(" "));
    }

    #[test]
    fn refuses_a_keypad_it_does_not_fully_recognise() {
        let (mut keys, table) = keypad();
        let password = fake_digits(4);
        assert_eq!(
            KeypadDigits::known()
                .type_password(&keys, &password, (None, None))
                .err(),
            Some(KeypadError::Unrecognised),
            "the compiled table is empty until fact 2 is measured"
        );
        keys[4] = key("k4", "a-new-image");
        assert_eq!(
            table.type_password(&keys, &password, (None, None)).err(),
            Some(KeypadError::Unrecognised)
        );
        keys[4] = key("k4", "img0");
        assert_eq!(
            table.type_password(&keys, &password, (None, None)).err(),
            Some(KeypadError::Unrecognised),
            "two keys showing the same digit"
        );
        keys.truncate(9);
        assert!(table.type_password(&keys, &password, (None, None)).is_err());
    }

    #[test]
    fn refuses_a_password_the_keypad_cannot_type() {
        let (keys, table) = keypad();
        // A UUID holds hyphens, which no keypad key shows.
        let not_digits = solde_connector_sdk::crypto::uuid_v4().expect("random");
        assert_eq!(
            table.type_password(&keys, &not_digits, (None, None)).err(),
            Some(KeypadError::NotDigits)
        );
        assert_eq!(
            table
                .type_password(&keys, &fake_digits(0), (None, None))
                .err(),
            Some(KeypadError::NotDigits)
        );
        assert_eq!(
            table
                .type_password(&keys, &fake_digits(3), (Some(8), Some(8)))
                .err(),
            Some(KeypadError::Length)
        );
    }
}
