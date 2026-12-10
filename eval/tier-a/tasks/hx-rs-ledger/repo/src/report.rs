//! Trial balance and income statement reports.

use crate::account::AccountKind;
use crate::balance::Balance;
use crate::journal::Journal;
use crate::money::Money;

/// One line of a trial balance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrialRow {
    pub account: String,
    pub debit: Money,
    pub credit: Money,
}

/// A trial balance: every account posted to, on its debit or credit side.
#[derive(Clone, Debug, Default)]
pub struct TrialBalance {
    pub rows: Vec<TrialRow>,
    pub debit_total: Money,
    pub credit_total: Money,
}

impl TrialBalance {
    pub fn from_journal(journal: &Journal) -> Self {
        let balance = Balance::from_journal(journal);
        let mut rows = Vec::new();
        let mut debit_total = 0i64;
        let mut credit_total = 0i64;
        for (account, amount) in balance.iter() {
            let (debit, credit) = if amount.minor() >= 0 {
                (*amount, Money::from_minor(0))
            } else {
                (Money::from_minor(0), Money::from_minor(-amount.minor()))
            };
            debit_total += debit.minor();
            credit_total += credit.minor();
            rows.push(TrialRow { account: account.clone(), debit, credit });
        }
        TrialBalance {
            rows,
            debit_total: Money::from_minor(debit_total),
            credit_total: Money::from_minor(credit_total),
        }
    }

    /// Debits minus credits across the whole report; zero for a sound ledger.
    pub fn imbalance(&self) -> Money {
        Money::from_minor(self.debit_total.minor() - self.credit_total.minor())
    }

    pub fn is_balanced(&self) -> bool {
        self.imbalance().is_zero()
    }

    pub fn get(&self, account: &str) -> Option<&TrialRow> {
        self.rows.iter().find(|row| row.account == account)
    }
}

/// Totals for income and expense accounts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IncomeStatement {
    pub income: Money,
    pub expenses: Money,
}

impl IncomeStatement {
    pub fn from_journal(journal: &Journal) -> Self {
        let balance = Balance::from_journal(journal);
        let mut income = 0i64;
        let mut expenses = 0i64;
        for account in journal.chart().iter() {
            let amount = balance.get(&account.code);
            match account.kind {
                AccountKind::Income => income += -amount.minor(),
                AccountKind::Expense => expenses += amount.minor(),
                _ => {}
            }
        }
        IncomeStatement { income: Money::from_minor(income), expenses: Money::from_minor(expenses) }
    }

    /// Income minus expenses.
    pub fn net(&self) -> Money {
        Money::from_minor(self.income.minor() - self.expenses.minor())
    }
}
