//! Filters such as `status = open and priority > 3`.

use std::collections::HashMap;
use std::fmt;

pub type Record = HashMap<String, String>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterError {
    pub message: String,
    /// Characters before the problem.
    pub position: usize,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filter {
    root: Node,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Node {
    Is(Condition),
    Not(Box<Node>),
    All(Vec<Node>),
    Any(Vec<Node>),
}

impl Node {
    fn holds(&self, record: &Record) -> bool {
        match self {
            Self::Is(condition) => condition.holds(record),
            Self::Not(node) => !node.holds(record),
            Self::All(nodes) => nodes.iter().all(|node| node.holds(record)),
            Self::Any(nodes) => nodes.iter().any(|node| node.holds(record)),
        }
    }
}

struct Parser {
    words: Vec<(usize, String)>,
    next: usize,
    end: usize,
}

impl Parser {
    fn new(text: &str) -> Self {
        let mut words: Vec<(usize, String)> = Vec::new();
        let mut open = false;
        for (at, ch) in text.chars().enumerate() {
            if ch.is_whitespace() {
                open = false;
            } else if ch == '(' || ch == ')' {
                words.push((at, ch.to_string()));
                open = false;
            } else if open {
                if let Some((_, word)) = words.last_mut() {
                    word.push(ch);
                }
            } else {
                words.push((at, ch.to_string()));
                open = true;
            }
        }
        Self { words, next: 0, end: text.chars().count() }
    }

    fn peek(&self) -> Option<&str> {
        self.words.get(self.next).map(|(_, word)| word.as_str())
    }

    fn take(&mut self, word: &str) -> bool {
        let found = self.peek() == Some(word);
        self.next += usize::from(found);
        found
    }

    fn fail<T>(&self, expected: &str) -> Result<T, FilterError> {
        let position = self.words.get(self.next).map_or(self.end, |(at, _)| *at);
        let got = self.peek().map_or("the end".to_string(), |word| format!("`{word}`"));
        Err(FilterError { message: format!("expected {expected}, got {got}"), position })
    }

    fn any(&mut self) -> Result<Node, FilterError> {
        let mut nodes = vec![self.all()?];
        while self.take("or") {
            nodes.push(self.all()?);
        }
        Ok(Node::Any(nodes))
    }

    fn all(&mut self) -> Result<Node, FilterError> {
        let mut nodes = vec![self.one()?];
        while self.take("and") {
            nodes.push(self.one()?);
        }
        Ok(Node::All(nodes))
    }

    fn one(&mut self) -> Result<Node, FilterError> {
        if self.take("not") {
            return Ok(Node::Not(Box::new(self.one()?)));
        }
        if self.take("(") {
            let node = self.any()?;
            return if self.take(")") { Ok(node) } else { self.fail("`)`") };
        }
        let field = self.word("a field")?;
        let op = match self.peek() {
            Some("=") => Op::Equal,
            Some(">") => Op::Greater,
            Some("<") => Op::Less,
            _ => return self.fail("`=`, `>` or `<`"),
        };
        self.next += 1;
        let value = self.word("a value")?;
        Ok(Node::Is(Condition { field, op, value }))
    }

    fn word(&mut self, expected: &str) -> Result<String, FilterError> {
        match self.peek() {
            Some(word) if !["(", ")", "and", "or", "not"].contains(&word) => {
                let word = word.to_string();
                self.next += 1;
                Ok(word)
            }
            _ => self.fail(expected),
        }
    }
}

impl Filter {
    pub fn parse(text: &str) -> Result<Self, FilterError> {
        let mut parser = Parser::new(text);
        let root = parser.any()?;
        if parser.peek().is_some() {
            return parser.fail("`and`, `or` or the end");
        }
        Ok(Self { root })
    }

    pub fn matches(&self, record: &Record) -> bool {
        self.root.holds(record)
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
