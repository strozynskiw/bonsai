use std::fmt;
use std::time::Duration;

/// An error produced while parsing a human-friendly duration string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DurationParseError {
    /// The input was empty (or only whitespace).
    Empty,
    /// A number could not be parsed.
    InvalidNumber { token: String },
    /// A unit letter other than `s`, `m`, `h`, or `d` was found.
    UnknownUnit { unit: String },
}

impl fmt::Display for DurationParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DurationParseError::Empty => write!(f, "empty duration"),
            DurationParseError::InvalidNumber { token } => {
                write!(f, "invalid number in duration: {token}")
            }
            DurationParseError::UnknownUnit { unit } => {
                write!(f, "unknown duration unit: {unit}")
            }
        }
    }
}

impl std::error::Error for DurationParseError {}

/// Parse a human-friendly duration into a [`Duration`].
///
/// Accepts one or more `<number><unit>` tokens (`s`, `m`, `h`, `d`) separated
/// by spaces or written back-to-back; a bare integer is interpreted as seconds.
pub fn parse_duration(input: &str) -> Result<Duration, DurationParseError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(DurationParseError::Empty);
    }
    let mut total = 0u64;
    for token in trimmed.split_whitespace() {
        total = total.saturating_add(parse_token(token)?);
    }
    Ok(Duration::from_secs(total))
}

fn parse_token(token: &str) -> Result<u64, DurationParseError> {
    let bytes = token.as_bytes();
    let mut i = 0;
    let mut total = 0u64;
    while i < bytes.len() {
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return Err(DurationParseError::InvalidNumber {
                token: token.to_string(),
            });
        }
        let num: u64 = std::str::from_utf8(&bytes[start..i])
            .ok()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| DurationParseError::InvalidNumber {
                token: token.to_string(),
            })?;
        if i < bytes.len() {
            let unit = bytes[i] as char;
            i += 1;
            let multiplier = match unit {
                's' => 1,
                'm' => 60,
                'h' => 3600,
                'd' => 86400,
                _ => {
                    return Err(DurationParseError::UnknownUnit {
                        unit: unit.to_string(),
                    })
                }
            };
            total = total.saturating_add(num.saturating_mul(multiplier));
        } else {
            total = total.saturating_add(num);
        }
    }
    Ok(total)
}
