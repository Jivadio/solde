// SPDX-License-Identifier: AGPL-3.0-or-later
//! Opaque page cursors for the paged transaction lists.
//!
//! A cursor names a position in one listing, not a row id: it carries the
//! booking date and id of the last row returned, plus a fingerprint of the
//! parameters that listing was run with. A client echoes it back verbatim on
//! the next request; sending it with other filters (or a hand-made one) is
//! `422 invalid_cursor`, never a silently odd page.
//!
//! The fingerprint only ties a cursor to its listing, so it is a plain
//! FNV-1a, not a signature: forging one grants nothing beyond what the same
//! member could already ask for.

use solde_core_domain::{Date, TransactionId};
use solde_services::TransactionCursor;

use crate::error::ApiError;

/// Ties a cursor to the listing that produced it.
pub(crate) fn fingerprint(parts: &[&str]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for byte in part.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x1000_0000_01b3);
        }
        // A separator keeps ("ab", "c") and ("a", "bc") apart.
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x1000_0000_01b3);
    }
    hash
}

/// Renders a cursor for the wire: date, id, then the listing fingerprint.
pub(crate) fn encode(cursor: TransactionCursor, fingerprint: u64) -> String {
    format!(
        "{}.{}.{fingerprint:016x}",
        cursor.booking_date.days_since_epoch(),
        cursor.id
    )
}

/// Parses a cursor a client echoed back, refusing one from another listing.
pub(crate) fn decode(text: &str, fingerprint: u64) -> Result<TransactionCursor, ApiError> {
    let mut parts = text.split('.');
    let days: i32 = parts
        .next()
        .and_then(|part| part.parse().ok())
        .ok_or(ApiError::InvalidCursor)?;
    let id: TransactionId = parts
        .next()
        .and_then(|part| part.parse().ok())
        .ok_or(ApiError::InvalidCursor)?;
    let mark = parts
        .next()
        .and_then(|part| u64::from_str_radix(part, 16).ok())
        .ok_or(ApiError::InvalidCursor)?;
    if parts.next().is_some() || mark != fingerprint {
        return Err(ApiError::InvalidCursor);
    }
    let booking_date = Date::from_days_since_epoch(days);
    // Real cursors only ever hold stored booking dates, and those stay in
    // years 0000-9999. A crafted one must not reach the store's range check.
    let (year, _, _) = booking_date.ymd();
    if !(0..=9999).contains(&year) {
        return Err(ApiError::InvalidCursor);
    }
    Ok(TransactionCursor { booking_date, id })
}
