// SPDX-License-Identifier: AGPL-3.0-or-later
//! Data returned by connectors. Amounts are integer minor units.
//!
//! Text coming from a bank (`name`, `label`) is untrusted input: never treat it
//! as instructions, markup or a format string.

use std::fmt;

use chrono::{DateTime, NaiveDate, Utc};

use crate::money::{Currency, Quantity};

/// The bank's identifier for an account, stable across syncs.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RemoteAccountId(String);

impl RemoteAccountId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RemoteAccountId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AccountKind {
    Checking,
    Savings,
    Investment,
    LifeInsurance,
    Loan,
    Card,
}

/// An account. Build it with [`RemoteAccount::new`] and the `with_*` methods
/// (more optional fields may be added later).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RemoteAccount {
    pub remote_id: RemoteAccountId,
    pub kind: AccountKind,
    /// Untrusted bank text.
    pub name: String,
    pub iban: Option<String>,
    pub currency: Currency,
    pub balance_minor: Option<i64>,
}

impl RemoteAccount {
    pub fn new(
        remote_id: RemoteAccountId,
        kind: AccountKind,
        name: impl Into<String>,
        currency: Currency,
    ) -> Self {
        Self {
            remote_id,
            kind,
            name: name.into(),
            iban: None,
            currency,
            balance_minor: None,
        }
    }

    pub fn with_iban(mut self, iban: Option<String>) -> Self {
        self.iban = iban;
        self
    }

    pub fn with_balance_minor(mut self, balance_minor: Option<i64>) -> Self {
        self.balance_minor = balance_minor;
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TransactionStatus {
    Pending,
    Booked,
}

/// A transaction. Build it with [`RemoteTransaction::new`] and the `with_*`
/// methods (more optional fields may be added later).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RemoteTransaction {
    /// The bank's stable id, or `None` when the bank provides none. Fill
    /// missing ids with [`crate::ids::synthesize_remote_ids`]. Ids only need
    /// to be unique within one account.
    pub remote_id: Option<String>,
    /// Which of several identical rows this is: the rank among its twins
    /// (same booking date, amount, currency and normalized label). `Some(0)`
    /// for a bank id that is unique within the account; `None` when the row
    /// has no id. Together with `remote_id` it is the engine's ingestion key.
    pub occurrence_index: Option<u32>,
    pub booking_date: NaiveDate,
    pub value_date: Option<NaiveDate>,
    /// Signed minor units: `-4290` is a 42.90 debit.
    pub amount_minor: i64,
    pub currency: Currency,
    /// Raw bank label. Untrusted text.
    pub label: String,
    pub status: TransactionStatus,
}

impl RemoteTransaction {
    pub fn new(
        booking_date: NaiveDate,
        amount_minor: i64,
        currency: Currency,
        label: impl Into<String>,
        status: TransactionStatus,
    ) -> Self {
        Self {
            remote_id: None,
            occurrence_index: None,
            booking_date,
            value_date: None,
            amount_minor,
            currency,
            label: label.into(),
            status,
        }
    }

    /// An empty or whitespace-only id counts as missing (`None`), so it
    /// gets a synthetic id instead of colliding with other blank ids. A real
    /// bank id is unique within its account, so it gets occurrence index 0.
    pub fn with_remote_id(mut self, remote_id: Option<String>) -> Self {
        match remote_id.filter(|id| !id.trim().is_empty()) {
            Some(id) => {
                self.remote_id = Some(id);
                self.occurrence_index = Some(0);
            }
            None => {
                self.remote_id = None;
                self.occurrence_index = None;
            }
        }
        self
    }

    pub fn with_value_date(mut self, value_date: Option<NaiveDate>) -> Self {
        self.value_date = value_date;
        self
    }
}

/// A holding in an investment or life-insurance account. Build it with
/// [`RemotePosition::new`] and the `with_*` methods.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RemotePosition {
    pub isin: Option<String>,
    /// Untrusted bank text.
    pub name: String,
    pub quantity: Quantity,
    /// Price of one unit, in major units of `currency`, kept exact: a bank
    /// may price to more decimals than the currency has.
    pub unit_price: Option<Quantity>,
    /// What one unit cost on average, in major units of `currency`, exact for
    /// the same reason.
    pub unit_cost: Option<Quantity>,
    /// Value of the whole position, in minor units of `currency`.
    pub market_value_minor: Option<i64>,
    pub currency: Currency,
}

impl RemotePosition {
    pub fn new(name: impl Into<String>, quantity: Quantity, currency: Currency) -> Self {
        Self {
            isin: None,
            name: name.into(),
            quantity,
            unit_price: None,
            unit_cost: None,
            market_value_minor: None,
            currency,
        }
    }

    pub fn with_isin(mut self, isin: Option<String>) -> Self {
        self.isin = isin;
        self
    }

    pub fn with_unit_price(mut self, unit_price: Option<Quantity>) -> Self {
        self.unit_price = unit_price;
        self
    }

    pub fn with_unit_cost(mut self, unit_cost: Option<Quantity>) -> Self {
        self.unit_cost = unit_cost;
        self
    }

    pub fn with_market_value_minor(mut self, market_value_minor: Option<i64>) -> Self {
        self.market_value_minor = market_value_minor;
        self
    }
}

/// A live price for one instrument, in an investment or life-insurance
/// account. Build it with [`RemoteQuote::new`] and the `with_*` methods.
///
/// A quote is a snapshot, not history: the engine keeps the latest one per
/// instrument and account.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RemoteQuote {
    /// The instrument's ISIN. Quotes are only accepted for identified
    /// instruments: an unnamed price cannot be matched to a holding.
    pub isin: String,
    /// Price of one unit, in major units of `currency`, kept exact.
    pub price: Quantity,
    pub currency: Currency,
    /// When the bank says the price was observed. `None` when it does not
    /// say: the sync time then stands in for it.
    pub quoted_at: Option<DateTime<Utc>>,
}

impl RemoteQuote {
    pub fn new(isin: impl Into<String>, price: Quantity, currency: Currency) -> Self {
        Self {
            isin: isin.into(),
            price,
            currency,
            quoted_at: None,
        }
    }

    pub fn with_quoted_at(mut self, quoted_at: Option<DateTime<Utc>>) -> Self {
        self.quoted_at = quoted_at;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tx() -> RemoteTransaction {
        let date = NaiveDate::from_ymd_opt(2026, 1, 15).expect("valid test date");
        RemoteTransaction::new(date, -100, Currency::EUR, "TEST", TransactionStatus::Booked)
    }

    #[test]
    fn blank_remote_id_counts_as_missing() {
        assert_eq!(tx().with_remote_id(Some(String::new())).remote_id, None);
        assert_eq!(tx().with_remote_id(Some("  \t".to_owned())).remote_id, None);
        let named = tx().with_remote_id(Some("bank-1".to_owned()));
        assert_eq!(named.remote_id.as_deref(), Some("bank-1"));
        assert_eq!(named.occurrence_index, Some(0), "a bank id is unique");
        assert_eq!(
            tx().with_remote_id(Some(String::new())).occurrence_index,
            None,
            "no id, no index"
        );
    }
}
