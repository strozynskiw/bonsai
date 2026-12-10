//! Currency amounts stored in integer minor units.

use std::fmt;

/// A currency amount, stored as a whole number of minor units (cents).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Money {
    minor: i64,
}

/// Everything that can go wrong while parsing a money string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MoneyError {
    /// The input was empty or whitespace only.
    Empty,
    /// The input was not a decimal amount with at most two fraction digits.
    Invalid(String),
    /// The amount does not fit in an `i64` number of minor units.
    Overflow,
}

impl fmt::Display for MoneyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MoneyError::Empty => f.write_str("empty amount"),
            MoneyError::Invalid(text) => write!(f, "invalid amount: {text}"),
            MoneyError::Overflow => f.write_str("amount out of range"),
        }
    }
}

impl std::error::Error for MoneyError {}

impl Money {
    /// Build an amount from a number of minor units.
    pub const fn from_minor(minor: i64) -> Self {
        Money { minor }
    }

    /// Build an amount from whole currency units.
    pub const fn from_units(units: i64) -> Self {
        Money { minor: units * 100 }
    }

    /// The amount as a number of minor units.
    pub const fn minor(self) -> i64 {
        self.minor
    }

    /// True when the amount is exactly zero.
    pub const fn is_zero(self) -> bool {
        self.minor == 0
    }

    /// Checked addition.
    pub fn checked_add(self, other: Money) -> Option<Money> {
        self.minor.checked_add(other.minor).map(Money::from_minor)
    }

    /// Checked subtraction.
    pub fn checked_sub(self, other: Money) -> Option<Money> {
        self.minor.checked_sub(other.minor).map(Money::from_minor)
    }

    /// Checked negation.
    pub fn checked_neg(self) -> Option<Money> {
        self.minor.checked_neg().map(Money::from_minor)
    }

    /// Parse `"-12.34"`, `"12.3"` or `"12"`.
    pub fn parse(text: &str) -> Result<Money, MoneyError> {
        let text = text.trim();
        if text.is_empty() {
            return Err(MoneyError::Empty);
        }
        let (negative, rest) = match text.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, text),
        };
        let (whole, fraction) = match rest.split_once('.') {
            Some((whole, fraction)) => (whole, fraction),
            None => (rest, ""),
        };
        if whole.is_empty() || !whole.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(MoneyError::Invalid(text.to_string()));
        }
        if fraction.len() > 2 || !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(MoneyError::Invalid(text.to_string()));
        }
        let units: i64 = whole.parse().map_err(|_| MoneyError::Overflow)?;
        let cents: i64 = match fraction.len() {
            0 => 0,
            1 => fraction.parse::<i64>().map_err(|_| MoneyError::Invalid(text.to_string()))? * 10,
            _ => fraction
                .parse::<i64>()
                .map_err(|_| MoneyError::Invalid(text.to_string()))?,
        };
        let minor = units
            .checked_mul(100)
            .and_then(|value| value.checked_add(cents))
            .ok_or(MoneyError::Overflow)?;
        Ok(Money::from_minor(if negative { -minor } else { minor }))
    }
}

impl fmt::Display for Money {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let magnitude = self.minor.unsigned_abs();
        if self.minor < 0 {
            f.write_str("-")?;
        }
        write!(f, "{}.{:02}", magnitude / 100, magnitude % 100)
    }
}
