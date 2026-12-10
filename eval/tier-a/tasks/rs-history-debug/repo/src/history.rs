use crate::counter::Counter;

/// An append-only command history. Entries are ordered by recency (most
/// recently pushed first). Pushing a line that already exists moves it to the
/// front.
#[derive(Debug)]
pub struct History {
    entries: Vec<Entry>,
    counter: Counter,
}

#[derive(Debug)]
struct Entry {
    id: u64,
    line: String,
}

impl History {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            counter: Counter::new(),
        }
    }

    pub fn push(&mut self, line: &str) {
        self.entries.retain(|e| e.line != line);
        let id = self.counter.next_id();
        self.entries.push(Entry {
            id,
            line: line.to_string(),
        });
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn most_recent(&self) -> Option<&str> {
        self.entries
            .iter()
            .max_by_key(|e| e.id)
            .map(|e| e.line.as_str())
    }

    /// The `n` most recent entries, most recent first.
    pub fn last_n(&self, n: usize) -> Vec<&str> {
        let mut sorted: Vec<&Entry> = self.entries.iter().collect();
        sorted.sort_by_key(|e| std::cmp::Reverse(e.id));
        sorted.into_iter().take(n).map(|e| e.line.as_str()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_order() {
        let mut h = History::new();
        h.push("first");
        h.push("second");
        assert_eq!(h.most_recent(), Some("second"));
        assert_eq!(h.last_n(2), vec!["second", "first"]);
    }
}
