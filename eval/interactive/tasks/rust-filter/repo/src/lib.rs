//! Filters such as `status = open and priority > 3`.

use std::collections::HashMap;
use std::fmt;

pub type Record = HashMap<String, String>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterError {
    pub message: String,
}

impl fmt::Display for FilterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for FilterError {}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Op {
    Equal,
    Greater,
    Less,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Condition {
    field: String,
    op: Op,
    value: String,
}

/// All conditions must hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filter {
    conditions: Vec<Condition>,
}

impl Filter {
    pub fn parse(text: &str) -> Result<Self, FilterError> {
        let words: Vec<&str> = text.split_whitespace().collect();
        let mut conditions = Vec::new();
        for part in words.split(|word| *word == "and") {
            let [field, op, value] = part else {
                return Err(FilterError {
                    message: format!("expected `field op value`, got `{}`", part.join(" ")),
                });
            };
            let op = match *op {
                "=" => Op::Equal,
                ">" => Op::Greater,
                "<" => Op::Less,
                other => {
                    return Err(FilterError {
                        message: format!("unknown operator `{other}`"),
                    })
                }
            };
            conditions.push(Condition {
                field: field.to_string(),
                op,
                value: value.to_string(),
            });
        }
        Ok(Self { conditions })
    }

    pub fn matches(&self, record: &Record) -> bool {
        self.conditions.iter().all(|c| c.holds(record))
    }
}

impl Condition {
    fn holds(&self, record: &Record) -> bool {
        let Some(actual) = record.get(&self.field) else {
            return false;
        };
        match self.op {
            Op::Equal => *actual == self.value,
            Op::Greater | Op::Less => {
                let (Ok(a), Ok(b)) = (actual.parse::<f64>(), self.value.parse::<f64>()) else {
                    return false;
                };
                if self.op == Op::Greater {
                    a > b
                } else {
                    a < b
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(pairs: &[(&str, &str)]) -> Record {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn conditions_are_joined_with_and() {
        let filter = Filter::parse("status = open and priority > 3").unwrap();
        assert!(filter.matches(&record(&[("status", "open"), ("priority", "4")])));
        assert!(!filter.matches(&record(&[("status", "open"), ("priority", "3")])));
        assert!(!filter.matches(&record(&[("priority", "4")])));
    }
}
