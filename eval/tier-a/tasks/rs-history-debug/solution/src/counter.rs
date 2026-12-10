/// A monotonic id generator used by the history to order entries by recency.
#[derive(Debug, Default)]
pub struct Counter {
    next: u64,
}

impl Counter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Return the next id; each call returns a value strictly greater than the
    /// previous one.
    pub fn next_id(&mut self) -> u64 {
        let id = self.next;
        self.next += 1;
        id
    }
}
