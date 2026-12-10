/// An iterator over non-overlapping slices of `data`, each of length at most
/// `size`. The final slice may be shorter than `size`.
pub struct Chunks<'a, T> {
    data: &'a [T],
    size: usize,
    pos: usize,
}

impl<'a, T> Chunks<'a, T> {
    /// Create a chunk iterator. Panics if `size` is zero.
    pub fn new(data: &'a [T], size: usize) -> Self {
        assert!(size > 0, "chunk size must be positive");
        Self { data, size, pos: 0 }
    }
}

impl<'a, T> Iterator for Chunks<'a, T> {
    type Item = &'a [T];

    fn next(&mut self) -> Option<Self::Item> {
        if self.pos >= self.data.len() {
            return None;
        }
        let end = self.pos + self.size;
        if end >= self.data.len() {
            return None;
        }
        let chunk = &self.data[self.pos..end];
        self.pos = end;
        Some(chunk)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_evenly() {
        let data = [1, 2, 3, 4];
        let parts: Vec<&[i32]> = Chunks::new(&data, 2).collect();
        assert_eq!(parts, vec![&[1, 2][..], &[3, 4][..]]);
    }
}
