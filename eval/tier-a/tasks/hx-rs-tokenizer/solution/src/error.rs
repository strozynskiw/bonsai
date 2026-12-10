//! Error types for the lexer and the parser.

use std::fmt;

/// Problems found while splitting input into tokens.
///
/// Every variant carries the 1-based `line` and `column` of the character that
/// caused it; columns count characters, not bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LexError {
    /// A character that cannot start a token.
    UnexpectedChar { ch: char, line: usize, column: usize },
    /// A quoted string that never reached its closing quote.
    UnterminatedString { line: usize, column: usize },
    /// A backslash followed by something that is not a known escape.
    InvalidEscape { ch: char, line: usize, column: usize },
    /// A number that could not be represented.
    InvalidNumber { line: usize, column: usize },
}

impl LexError {
    /// The 1-based line of the offending character.
    pub fn line(&self) -> usize {
        match self {
            LexError::UnexpectedChar { line, .. }
            | LexError::UnterminatedString { line, .. }
            | LexError::InvalidEscape { line, .. }
            | LexError::InvalidNumber { line, .. } => *line,
        }
    }

    /// The 1-based column of the offending character.
    pub fn column(&self) -> usize {
        match self {
            LexError::UnexpectedChar { column, .. }
            | LexError::UnterminatedString { column, .. }
            | LexError::InvalidEscape { column, .. }
            | LexError::InvalidNumber { column, .. } => *column,
        }
    }
}

impl fmt::Display for LexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}, column {}: ", self.line(), self.column())?;
        match self {
            LexError::UnexpectedChar { ch, .. } => write!(f, "unexpected character {ch:?}"),
            LexError::UnterminatedString { .. } => f.write_str("unterminated string"),
            LexError::InvalidEscape { ch, .. } => write!(f, "invalid escape {ch:?}"),
            LexError::InvalidNumber { .. } => f.write_str("invalid number"),
        }
    }
}

impl std::error::Error for LexError {}

/// Problems found while assembling tokens into a document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParseError {
    /// The lexer failed before parsing could start.
    Lex(LexError),
    /// A token appeared where it did not fit.
    UnexpectedToken { text: String, line: usize, column: usize },
    /// The input ended in the middle of a pair.
    UnexpectedEnd { line: usize, column: usize },
    /// The same key appeared twice.
    DuplicateKey { key: String, line: usize, column: usize },
}

impl ParseError {
    /// The 1-based line of the offending token.
    pub fn line(&self) -> usize {
        match self {
            ParseError::Lex(error) => error.line(),
            ParseError::UnexpectedToken { line, .. }
            | ParseError::UnexpectedEnd { line, .. }
            | ParseError::DuplicateKey { line, .. } => *line,
        }
    }

    /// The 1-based column of the offending token.
    pub fn column(&self) -> usize {
        match self {
            ParseError::Lex(error) => error.column(),
            ParseError::UnexpectedToken { column, .. }
            | ParseError::UnexpectedEnd { column, .. }
            | ParseError::DuplicateKey { column, .. } => *column,
        }
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}, column {}: ", self.line(), self.column())?;
        match self {
            ParseError::Lex(error) => write!(f, "lex error: {error}"),
            ParseError::UnexpectedToken { text, .. } => write!(f, "unexpected token {text:?}"),
            ParseError::UnexpectedEnd { .. } => f.write_str("unexpected end of input"),
            ParseError::DuplicateKey { key, .. } => write!(f, "duplicate key {key:?}"),
        }
    }
}

impl std::error::Error for ParseError {}
