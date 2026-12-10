//! Splits config input into tokens.

use std::iter::Peekable;
use std::str::Chars;

use crate::error::LexError;

/// The kinds of token the config language uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TokenKind {
    Ident(String),
    Str(String),
    Number(i64),
    True,
    False,
    Equals,
    Newline,
    Comment(String),
    Eof,
}

/// One token of the input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
}

/// Split `input` into tokens. The stream always ends with [`TokenKind::Eof`].
pub fn tokenize(input: &str) -> Result<Vec<Token>, LexError> {
    Lexer::new(input).tokenize()
}

/// An on-demand lexer for config input.
pub struct Lexer<'a> {
    chars: Peekable<Chars<'a>>,
}

impl<'a> Lexer<'a> {
    pub fn new(input: &'a str) -> Self {
        Lexer { chars: input.chars().peekable() }
    }

    /// Read every token, ending with [`TokenKind::Eof`].
    pub fn tokenize(mut self) -> Result<Vec<Token>, LexError> {
        let mut tokens = Vec::new();
        loop {
            let token = self.next_token()?;
            let done = token.kind == TokenKind::Eof;
            tokens.push(token);
            if done {
                return Ok(tokens);
            }
        }
    }

    fn next_token(&mut self) -> Result<Token, LexError> {
        while matches!(self.chars.peek(), Some(' ') | Some('\t') | Some('\r')) {
            self.chars.next();
        }
        let ch = match self.chars.next() {
            Some(ch) => ch,
            None => return Ok(Token { kind: TokenKind::Eof }),
        };
        let kind = match ch {
            '\n' => TokenKind::Newline,
            '=' => TokenKind::Equals,
            '#' => {
                let mut text = String::new();
                while let Some(&next) = self.chars.peek() {
                    if next == '\n' {
                        break;
                    }
                    text.push(next);
                    self.chars.next();
                }
                TokenKind::Comment(text)
            }
            '"' => {
                let mut text = String::new();
                loop {
                    match self.chars.next() {
                        None => return Err(LexError::UnterminatedString),
                        Some('"') => break,
                        Some('\n') => return Err(LexError::UnterminatedString),
                        Some(next) => text.push(next),
                    }
                }
                TokenKind::Str(text)
            }
            '-' | '0'..='9' => {
                let mut text = String::new();
                if ch == '-' {
                    text.push(ch);
                    match self.chars.peek() {
                        Some(next) if next.is_ascii_digit() => {}
                        _ => return Err(LexError::UnexpectedChar(ch)),
                    }
                } else {
                    text.push(ch);
                }
                while let Some(&next) = self.chars.peek() {
                    if !next.is_ascii_digit() {
                        break;
                    }
                    text.push(next);
                    self.chars.next();
                }
                TokenKind::Number(text.parse().map_err(|_| LexError::InvalidNumber)?)
            }
            ch if ch.is_ascii_alphabetic() || ch == '_' => {
                let mut text = String::new();
                text.push(ch);
                while let Some(&next) = self.chars.peek() {
                    if !(next.is_ascii_alphanumeric() || next == '_') {
                        break;
                    }
                    text.push(next);
                    self.chars.next();
                }
                match text.as_str() {
                    "true" => TokenKind::True,
                    "false" => TokenKind::False,
                    _ => TokenKind::Ident(text),
                }
            }
            other => return Err(LexError::UnexpectedChar(other)),
        };
        Ok(Token { kind })
    }
}
