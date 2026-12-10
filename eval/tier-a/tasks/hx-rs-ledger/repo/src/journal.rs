//! Entries and the journal that stores them.

use std::fmt;

use crate::account::Chart;
use crate::allocate::{allocate, AllocError};
use crate::money::Money;
use crate::posting::Posting;

/// A recorded, balanced set of postings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: u64,
    pub reference: String,
    pub postings: Vec<Posting>,
}

impl Entry {
    /// The signed sum of every posting in the entry.
    pub fn total(&self) -> Money {
        let mut total = 0i64;
        for posting in &self.postings {
            total += posting.amount.minor();
        }
        Money::from_minor(total)
    }

    /// True when the postings sum to zero.
    pub fn is_balanced(&self) -> bool {
        self.total().is_zero()
    }
}

/// One line of a supplier invoice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvoiceLine {
    pub account: String,
    pub amount: Money,
}

/// A supplier invoice: net lines, one tax amount, one payable amount.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invoice {
    pub reference: String,
    pub lines: Vec<InvoiceLine>,
    pub tax: Money,
    pub tax_account: String,
    pub payable_account: String,
}

/// Problems raised while recording entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JournalError {
    /// An entry's postings do not sum to zero.
    Unbalanced { reference: String, by: Money },
    /// An entry carried no postings.
    NoLines,
    /// An invoice line carried a negative net amount.
    NegativeAmount(String),
    /// A weighted allocation failed.
    Allocation(AllocError),
}

impl fmt::Display for JournalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            JournalError::Unbalanced { reference, by } => {
                write!(f, "entry {reference} is out of balance by {by}")
            }
            JournalError::NoLines => f.write_str("entry has no postings"),
            JournalError::NegativeAmount(account) => {
                write!(f, "invoice line for {account} is negative")
            }
            JournalError::Allocation(error) => write!(f, "allocation failed: {error}"),
        }
    }
}

impl std::error::Error for JournalError {}

/// An in-memory double-entry journal.
#[derive(Clone, Debug)]
pub struct Journal {
    chart: Chart,
    entries: Vec<Entry>,
    next_id: u64,
}

impl Journal {
    pub fn new(chart: Chart) -> Self {
        Journal { chart, entries: Vec::new(), next_id: 1 }
    }

    pub fn chart(&self) -> &Chart {
        &self.chart
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Record a manually balanced entry.
    pub fn record(&mut self, reference: &str, postings: Vec<Posting>) -> Result<u64, JournalError> {
        if postings.is_empty() {
            return Err(JournalError::NoLines);
        }
        let mut total = 0i64;
        for posting in &postings {
            total += posting.amount.minor();
        }
        if total != 0 {
            return Err(JournalError::Unbalanced {
                reference: reference.to_string(),
                by: Money::from_minor(-total),
            });
        }
        let id = self.next_id;
        self.next_id += 1;
        self.entries.push(Entry { id, reference: reference.to_string(), postings });
        Ok(id)
    }

    /// Allocate `total` across `accounts` by `weights` and credit `offset`.
    pub fn record_split(
        &mut self,
        reference: &str,
        total: Money,
        weights: &[i64],
        accounts: &[String],
        offset: &str,
    ) -> Result<u64, JournalError> {
        if accounts.len() != weights.len() || accounts.is_empty() {
            return Err(JournalError::NoLines);
        }
        let shares = allocate(total, weights).map_err(JournalError::Allocation)?;
        let mut postings = Vec::with_capacity(shares.len() + 1);
        for (account, share) in accounts.iter().zip(shares.iter()) {
            postings.push(Posting::new(account.clone(), *share));
        }
        postings.push(Posting::new(offset, Money::from_minor(-total.minor())));
        let id = self.next_id;
        self.next_id += 1;
        self.entries.push(Entry { id, reference: reference.to_string(), postings });
        Ok(id)
    }

    /// Record a supplier invoice: net lines plus tax, credited to payables.
    pub fn record_invoice(&mut self, invoice: &Invoice) -> Result<u64, JournalError> {
        if invoice.lines.is_empty() {
            return Err(JournalError::NoLines);
        }
        let mut weights = Vec::with_capacity(invoice.lines.len());
        let mut net_total = 0i64;
        for line in &invoice.lines {
            if line.amount.minor() < 0 {
                return Err(JournalError::NegativeAmount(line.account.clone()));
            }
            weights.push(line.amount.minor());
            net_total += line.amount.minor();
        }
        let tax_shares = allocate(invoice.tax, &weights).map_err(JournalError::Allocation)?;
        let mut postings = Vec::with_capacity(invoice.lines.len() * 2 + 1);
        for (line, share) in invoice.lines.iter().zip(tax_shares.iter()) {
            postings.push(Posting::new(line.account.clone(), line.amount));
            postings.push(Posting::new(invoice.tax_account.clone(), *share));
        }
        let due = net_total + invoice.tax.minor();
        postings.push(Posting::new(invoice.payable_account.clone(), Money::from_minor(-due)));
        let id = self.next_id;
        self.next_id += 1;
        self.entries.push(Entry {
            id,
            reference: invoice.reference.clone(),
            postings,
        });
        Ok(id)
    }

    /// Check that every recorded entry keeps the `sum of postings == 0` invariant.
    pub fn validate(&self) -> Result<(), JournalError> {
        for entry in &self.entries {
            if !entry.is_balanced() {
                return Err(JournalError::Unbalanced {
                    reference: entry.reference.clone(),
                    by: Money::from_minor(-entry.total().minor()),
                });
            }
        }
        Ok(())
    }
}
