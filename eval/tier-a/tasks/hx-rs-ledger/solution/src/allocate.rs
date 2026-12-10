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
/// The returned shares always add up to exactly `total`: each share starts at
/// the truncated exact value and the leftover minor units are handed out to the
/// shares with the largest fractional remainder.
pub fn allocate(total: Money, weights: &[i64]) -> Result<Vec<Money>, AllocError> {
    if weights.is_empty() {
        return Err(AllocError::NoWeights);
    }
    let mut weight_total: i128 = 0;
    for (index, weight) in weights.iter().enumerate() {
        if *weight < 0 {
            return Err(AllocError::NegativeWeight(index));
        }
        weight_total += *weight as i128;
    }
    if weight_total == 0 {
        return Err(AllocError::ZeroWeightTotal);
    }

    let total_minor = total.minor() as i128;
    let mut shares = vec![0i128; weights.len()];
    let mut remainders: Vec<(i128, usize)> = Vec::with_capacity(weights.len());
    let mut assigned: i128 = 0;
    for (index, weight) in weights.iter().enumerate() {
        let numerator = total_minor * *weight as i128;
        let share = numerator / weight_total;
        let remainder = numerator % weight_total;
        shares[index] = share;
        assigned += share;
        remainders.push((remainder.abs(), index));
    }

    // Larger fractional remainders first; ties go to the earlier weight.
    remainders.sort_by(|left, right| right.0.cmp(&left.0).then(left.1.cmp(&right.1)));
    let mut leftover = total_minor - assigned;
    let step = leftover.signum();
    let mut next = 0;
    while leftover != 0 && next < remainders.len() {
        shares[remainders[next].1] += step;
        leftover -= step;
        next += 1;
    }

    // |share| never exceeds |total|, so the narrowing conversion cannot lose data.
    Ok(shares.iter().map(|share| Money::from_minor(*share as i64)).collect())
}
