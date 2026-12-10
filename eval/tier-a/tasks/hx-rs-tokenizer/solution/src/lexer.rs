//! Splits config input into tokens.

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

/// One token, with the 1-based position of its first character.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub line: usize,
    pub column: usize,
}

/// Split `input` into tokens. The stream always ends with [`TokenKind::Eof`].
pub fn tokenize(input: &str) -> Result<Vec<Token>, LexError> {
    Lexer::new(input).tokenize()
}

/// An on-demand lexer for config input.
pub struct Lexer {
    chars: Vec<char>,
    index: usize,
    line: usize,
    column: usize,
}

impl Lexer {
    pub fn new(input: &str) -> Self {
        Lexer { chars: input.chars().collect(), index: 0, line: 1, column: 1 }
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

    fn peek(&self) -> Option<char> {
        self.chars.get(self.index).copied()
    }

    /// Consume one character, returning it with the position it started at.
    fn take(&mut self) -> Option<(char, usize, usize)> {
        let line = self.line;
        let column = self.column;
        let ch = self.peek()?;
        self.index += 1;
        if ch == '\n' {
            self.line += 1;
            self.column = 1;
        } else {
            self.column += 1;
        }
        Some((ch, line, column))
    }

    fn next_token(&mut self) -> Result<Token, LexError> {
        while matches!(self.peek(), Some(' ') | Some('\t') | Some('\r')) {
            self.take();
        }
        let line = self.line;
        let column = self.column;
        let ch = match self.take() {
            Some((ch, _, _)) => ch,
            None => return Ok(Token { kind: TokenKind::Eof, line, column }),
        };
        let kind = match ch {
            '\n' => TokenKind::Newline,
            '=' => TokenKind::Equals,
            '#' => self.comment(),
            '"' => self.string(line, column)?,
            '-' | '0'..='9' => self.number(ch, line, column)?,
            ch if ch.is_ascii_alphabetic() || ch == '_' => self.ident(ch),
            other => return Err(LexError::UnexpectedChar { ch: other, line, column }),
        };
        Ok(Token { kind, line, column })
    }

    fn comment(&mut self) -> TokenKind {
        let mut text = String::new();
        while let Some(next) = self.peek() {
            if next == '\n' {
                break;
            }
            text.push(next);
            self.take();
        }
        TokenKind::Comment(text)
    }

    /// Scan a quoted string; `line`/`column` describe the opening quote.
    fn string(&mut self, line: usize, column: usize) -> Result<TokenKind, LexError> {
        let mut text = String::new();
        loop {
            let (ch, ch_line, ch_column) = match self.take() {
                None => return Err(LexError::UnterminatedString { line, column }),
                Some(taken) => taken,
            };
            match ch {
                '"' => return Ok(TokenKind::Str(text)),
                '\n' => return Err(LexError::UnterminatedString { line, column }),
                '\\' => {
                    let escaped = match self.take() {
                        None => return Err(LexError::UnterminatedString { line, column }),
                        Some((escaped, _, _)) => escaped,
                    };
                    match escaped {
                        '"' => text.push('"'),
                        '\\' => text.push('\\'),
                        'n' => text.push('\n'),
                        't' => text.push('\t'),
                        'r' => text.push('\r'),
                        other => {
                            return Err(LexError::InvalidEscape {
                                ch: other,
                                line: ch_line,
                                column: ch_column,
                            });
                        }
                    }
                }
                other => text.push(other),
            }
        }
    }

    fn number(&mut self, first: char, line: usize, column: usize) -> Result<TokenKind, LexError> {
        let mut text = String::new();
        if first == '-' {
            match self.peek() {
                Some(next) if next.is_ascii_digit() => {}
                _ => return Err(LexError::UnexpectedChar { ch: '-', line, column }),
            }
            text.push('-');
        } else {
            text.push(first);
        }
        while let Some(next) = self.peek() {
            if !next.is_ascii_digit() {
                break;
            }
            text.push(next);
            self.take();
        }
        text.parse()
            .map(TokenKind::Number)
            .map_err(|_| LexError::InvalidNumber { line, column })
    }

    fn ident(&mut self, first: char) -> TokenKind {
        let mut text = String::new();
        text.push(first);
        while let Some(next) = self.peek() {
            if !(next.is_ascii_alphanumeric() || next == '_') {
                break;
            }
            text.push(next);
            self.take();
        }
        match text.as_str() {
            "true" => TokenKind::True,
            "false" => TokenKind::False,
            _ => TokenKind::Ident(text),
        }
    }
}
