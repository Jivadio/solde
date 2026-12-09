// SPDX-License-Identifier: AGPL-3.0-or-later
//! Conversion between the connector SDK's types and the household ledger.
//!
//! The two sides own separate copies of the ISO currency table and of the
//! civil date type (the SDK must not depend on `core-domain`), so every value
//! crosses here, with a typed failure rather than a default.

use chrono::{Datelike, NaiveDate};
use solde_connector_sdk::{
    AccountKind as BankAccountKind, Currency as BankCurrency, RemotePosition, RemoteQuote,
    RemoteTransaction, TransactionStatus as BankStatus,
};
use solde_core_domain::{AccountKind, Currency, Date, Money, TransactionStatus};
use solde_services::{IncomingPosition, IncomingQuote, IncomingTransaction};

/// A bank value that has no ledger equivalent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MappingError {
    Date,
    Currency,
}

/// A civil date, in the range the store keeps (Q-DATE).
pub(crate) fn date(day: NaiveDate) -> Result<Date, MappingError> {
    Date::from_ymd(
        day.year(),
        u8::try_from(day.month()).map_err(|_| MappingError::Date)?,
        u8::try_from(day.day()).map_err(|_| MappingError::Date)?,
    )
    .ok_or(MappingError::Date)
}

pub(crate) fn currency(bank: BankCurrency) -> Result<Currency, MappingError> {
    Currency::new(bank.as_str()).map_err(|_| MappingError::Currency)
}

pub(crate) fn account_kind(kind: BankAccountKind) -> AccountKind {
    match kind {
        BankAccountKind::Checking => AccountKind::Checking,
        BankAccountKind::Savings => AccountKind::Savings,
        BankAccountKind::Investment => AccountKind::Investment,
        BankAccountKind::LifeInsurance => AccountKind::LifeInsurance,
        BankAccountKind::Loan => AccountKind::Loan,
        BankAccountKind::Card => AccountKind::Card,
    }
}

pub(crate) fn status(status: BankStatus) -> TransactionStatus {
    match status {
        BankStatus::Pending => TransactionStatus::Pending,
        BankStatus::Booked => TransactionStatus::Booked,
    }
}

/// One fetched transaction, ready for the store's ingestion.
pub(crate) fn transaction(row: RemoteTransaction) -> Result<IncomingTransaction, MappingError> {
    let currency = currency(row.currency)?;
    Ok(IncomingTransaction {
        remote_id: row.remote_id,
        occurrence_index: row.occurrence_index,
        booking_date: date(row.booking_date)?,
        value_date: row.value_date.map(date).transpose()?,
        amount: Money::from_minor(row.amount_minor, currency),
        label: row.label,
        status: status(row.status),
    })
}

/// One fetched holding, ready for the store's snapshot replacement.
pub(crate) fn position(row: RemotePosition) -> Result<IncomingPosition, MappingError> {
    Ok(IncomingPosition {
        isin: row.isin,
        name: row.name,
        // Exact decimal text: the domain never takes a float.
        quantity: row.quantity.to_string(),
        unit_price: row.unit_price.map(|price| price.to_string()),
        unit_cost: row.unit_cost.map(|cost| cost.to_string()),
        market_value_minor: row.market_value_minor,
        currency: currency(row.currency)?,
    })
}

/// One fetched price, ready for the store's quote upsert.
pub(crate) fn quote(row: RemoteQuote) -> Result<IncomingQuote, MappingError> {
    Ok(IncomingQuote {
        isin: row.isin,
        price: row.price.to_string(),
        currency: currency(row.currency)?,
        quoted_at: row.quoted_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_and_statuses_map_one_to_one() {
        assert_eq!(
            account_kind(BankAccountKind::Checking),
            AccountKind::Checking
        );
        assert_eq!(
            account_kind(BankAccountKind::LifeInsurance),
            AccountKind::LifeInsurance
        );
        assert_eq!(status(BankStatus::Pending), TransactionStatus::Pending);
        assert_eq!(status(BankStatus::Booked), TransactionStatus::Booked);
    }

    #[test]
    fn dates_and_currencies_are_checked() {
        let day = NaiveDate::from_ymd_opt(2026, 1, 15).expect("valid");
        assert_eq!(date(day).map(|d| d.ymd()), Ok((2026, 1, 15)));
        let eur = BankCurrency::new("EUR").expect("valid");
        assert_eq!(currency(eur), Ok(Currency::EUR));
    }
}
