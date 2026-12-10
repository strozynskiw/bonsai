//! Splitting one amount across several weighted shares.

use std::fmt;

use crate::money::Money;

/// Errors raised while allocating an amount.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AllocError {
    /// No weights were supplied.
    NoWeights,
    /// The weight at this index was negative.
    NegativeWeight(usize),
    /// All weights were zero.
    ZeroWeightTotal,
}

impl fmt::Display for AllocError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AllocError::NoWeights => f.write_str("no weights to allocate across"),
            AllocError::NegativeWeight(index) => write!(f, "weight {index} is negative"),
            AllocError::ZeroWeightTotal => f.write_str("weights sum to zero"),
        }
    }
}

impl std::error::Error for AllocError {}

/// Split `total` across `weights`, in proportion to each weight.
///
/// The returned shares always add up to exactly `total`.
pub fn allocate(total: Money, weights: &[i64]) -> Result<Vec<Money>, AllocError> {
    if weights.is_empty() {
        return Err(AllocError::NoWeights);
    }
    let mut weight_total: i64 = 0;
    for (index, weight) in weights.iter().enumerate() {
        if *weight < 0 {
            return Err(AllocError::NegativeWeight(index));
        }
        weight_total += *weight;
    }
    if weight_total == 0 {
        return Err(AllocError::ZeroWeightTotal);
    }
    let mut shares = Vec::with_capacity(weights.len());
    for weight in weights {
        shares.push(Money::from_minor(total.minor() * *weight / weight_total));
    }
    Ok(shares)
}
