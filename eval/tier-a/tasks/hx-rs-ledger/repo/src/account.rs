//! The chart of accounts.

use std::collections::BTreeMap;
use std::fmt;

/// The side of an entry an account is normally increased on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Debit,
    Credit,
}

/// What an account represents; drives the sign used by reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountKind {
    Asset,
    Liability,
    Equity,
    Income,
    Expense,
}

impl AccountKind {
    /// The side that increases this kind of account.
    pub fn normal_side(self) -> Side {
        match self {
            AccountKind::Asset | AccountKind::Expense => Side::Debit,
            AccountKind::Liability | AccountKind::Equity | AccountKind::Income => Side::Credit,
        }
    }
}

/// One named account in the chart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub code: String,
    pub name: String,
    pub kind: AccountKind,
}

impl Account {
    pub fn new(code: impl Into<String>, name: impl Into<String>, kind: AccountKind) -> Self {
        Account { code: code.into(), name: name.into(), kind }
    }
}

/// Problems registering accounts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AccountError {
    EmptyCode,
    Duplicate(String),
}

impl fmt::Display for AccountError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AccountError::EmptyCode => f.write_str("account code must not be empty"),
            AccountError::Duplicate(code) => write!(f, "account {code} already exists"),
        }
    }
}

impl std::error::Error for AccountError {}

/// The set of accounts known to a journal.
#[derive(Clone, Debug, Default)]
pub struct Chart {
    accounts: BTreeMap<String, Account>,
}

impl Chart {
    pub fn new() -> Self {
        Chart::default()
    }

    /// Register an account. Codes are unique.
    pub fn add(&mut self, account: Account) -> Result<(), AccountError> {
        if account.code.is_empty() {
            return Err(AccountError::EmptyCode);
        }
        if self.accounts.contains_key(&account.code) {
            return Err(AccountError::Duplicate(account.code));
        }
        self.accounts.insert(account.code.clone(), account);
        Ok(())
    }

    pub fn get(&self, code: &str) -> Option<&Account> {
        self.accounts.get(code)
    }

    pub fn len(&self) -> usize {
        self.accounts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.accounts.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Account> {
        self.accounts.values()
    }
}
