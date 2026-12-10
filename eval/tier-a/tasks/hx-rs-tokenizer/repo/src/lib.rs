//! A tiny line-oriented config language: `key = value` pairs, comments, and
//! string, number and boolean values.

pub mod error;
pub mod lexer;
pub mod parser;
pub mod value;

pub use error::{LexError, ParseError};
pub use lexer::{tokenize, Lexer, Token, TokenKind};
pub use parser::parse;
pub use value::{Document, Entry, Value};
