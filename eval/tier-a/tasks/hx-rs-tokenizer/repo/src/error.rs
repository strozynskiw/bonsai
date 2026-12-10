//! Error types for the lexer and the parser.

use std::fmt;

/// Problems found while splitting input into tokens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LexError {
    /// A character that cannot start a token.
    UnexpectedChar(char),
    /// A quoted string that never reached its closing quote.
    UnterminatedString,
    /// A number that could not be represented.
    InvalidNumber,
}

impl fmt::Display for LexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LexError::UnexpectedChar(ch) => write!(f, "unexpected character {ch:?}"),
            LexError::UnterminatedString => f.write_str("unterminated string"),
            LexError::InvalidNumber => f.write_str("invalid number"),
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
    UnexpectedToken(String),
    /// The input ended in the middle of a pair.
    UnexpectedEnd,
    /// The same key appeared twice.
    DuplicateKey(String),
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParseError::Lex(error) => write!(f, "lex error: {error}"),
            ParseError::UnexpectedToken(text) => write!(f, "unexpected token {text:?}"),
            ParseError::UnexpectedEnd => f.write_str("unexpected end of input"),
            ParseError::DuplicateKey(key) => write!(f, "duplicate key {key:?}"),
        }
    }
}

impl std::error::Error for ParseError {}
