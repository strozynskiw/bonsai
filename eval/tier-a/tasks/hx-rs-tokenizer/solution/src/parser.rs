//! Builds a [`Document`] from the token stream.

use crate::error::ParseError;
use crate::lexer::{tokenize, Token, TokenKind};
use crate::value::{Document, Entry, Value};

/// Parse a whole document.
pub fn parse(input: &str) -> Result<Document, ParseError> {
    let tokens = tokenize(input).map_err(ParseError::Lex)?;
    Parser { tokens: &tokens, index: 0 }.document()
}

struct Parser<'t> {
    tokens: &'t [Token],
    index: usize,
}

impl<'t> Parser<'t> {
    fn peek(&self) -> &TokenKind {
        &self.tokens[self.index].kind
    }

    fn line(&self) -> usize {
        self.tokens[self.index].line
    }

    fn column(&self) -> usize {
        self.tokens[self.index].column
    }

    fn advance(&mut self) {
        if self.index + 1 < self.tokens.len() {
            self.index += 1;
        }
    }

    fn unexpected(&self) -> ParseError {
        ParseError::UnexpectedToken {
            text: describe(self.peek()),
            line: self.line(),
            column: self.column(),
        }
    }

    fn document(mut self) -> Result<Document, ParseError> {
        let mut document = Document::default();
        loop {
            if matches!(self.peek(), TokenKind::Eof) {
                return Ok(document);
            }
            if matches!(self.peek(), TokenKind::Ident(_)) {
                self.pair(&mut document)?;
            } else if matches!(self.peek(), TokenKind::Newline | TokenKind::Comment(_)) {
                self.advance();
            } else {
                return Err(self.unexpected());
            }
        }
    }

    fn pair(&mut self, document: &mut Document) -> Result<(), ParseError> {
        let (key, key_line, key_column) = match self.peek() {
            TokenKind::Ident(name) => (name.clone(), self.line(), self.column()),
            _ => return Err(self.unexpected()),
        };
        self.advance();
        if !matches!(self.peek(), TokenKind::Equals) {
            return Err(self.unexpected());
        }
        self.advance();
        if document.get(&key).is_some() {
            return Err(ParseError::DuplicateKey { key, line: key_line, column: key_column });
        }
        let value = match self.peek() {
            TokenKind::Str(text) => Value::Str(text.clone()),
            TokenKind::Number(number) => Value::Num(*number),
            TokenKind::True => Value::Bool(true),
            TokenKind::False => Value::Bool(false),
            TokenKind::Eof => {
                return Err(ParseError::UnexpectedEnd { line: self.line(), column: self.column() });
            }
            _ => return Err(self.unexpected()),
        };
        self.advance();
        match self.peek() {
            TokenKind::Newline | TokenKind::Comment(_) | TokenKind::Eof => {}
            _ => return Err(self.unexpected()),
        }
        document.entries.push(Entry { key, value });
        Ok(())
    }
}

fn describe(kind: &TokenKind) -> String {
    match kind {
        TokenKind::Ident(text) => text.clone(),
        TokenKind::Str(text) => text.clone(),
        TokenKind::Number(number) => number.to_string(),
        TokenKind::True => "true".to_string(),
        TokenKind::False => "false".to_string(),
        TokenKind::Equals => "=".to_string(),
        TokenKind::Newline => "newline".to_string(),
        TokenKind::Comment(text) => format!("#{text}"),
        TokenKind::Eof => "end of input".to_string(),
    }
}
