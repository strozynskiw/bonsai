//! A single line of an entry.

use crate::money::Money;

/// A debit (positive) or credit (negative) amount against one account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Posting {
    pub account: String,
    pub amount: Money,
}

impl Posting {
    pub fn new(account: impl Into<String>, amount: Money) -> Self {
        Posting { account: account.into(), amount }
    }
}
