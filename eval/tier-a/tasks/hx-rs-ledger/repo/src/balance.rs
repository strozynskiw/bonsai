//! Signed balances derived from journal postings.

use std::collections::BTreeMap;

use crate::account::{Chart, Side};
use crate::journal::Journal;
use crate::money::Money;

/// The signed running total for each account that has been posted to.
#[derive(Clone, Debug, Default)]
pub struct Balance {
    totals: BTreeMap<String, Money>,
}

impl Balance {
    pub fn new() -> Self {
        Balance::default()
    }

    /// Accumulate every posting of every entry.
    pub fn from_journal(journal: &Journal) -> Self {
        let mut balance = Balance::new();
        for entry in journal.entries() {
            for posting in &entry.postings {
                let total = balance
                    .totals
                    .entry(posting.account.clone())
                    .or_insert_with(|| Money::from_minor(0));
                *total = Money::from_minor(total.minor() + posting.amount.minor());
            }
        }
        balance
    }

    pub fn get(&self, account: &str) -> Money {
        self.totals.get(account).copied().unwrap_or_default()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &Money)> {
        self.totals.iter()
    }

    /// The signed sum of every account balance.
    pub fn total(&self) -> Money {
        let mut total = 0i64;
        for amount in self.totals.values() {
            total += amount.minor();
        }
        Money::from_minor(total)
    }

    /// The balance on the account's natural side (credit-normal accounts are sign flipped).
    pub fn natural(&self, chart: &Chart, account: &str) -> Money {
        let amount = self.get(account);
        match chart.get(account).map(|entry| entry.kind.normal_side()) {
            Some(Side::Credit) => Money::from_minor(-amount.minor()),
            _ => amount,
        }
    }
}
