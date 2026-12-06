//! Minimal VT100 replies, so terminal negotiation is measured as a round trip
//! rather than Crossterm's two-second timeout waiting for a silent PTY.
use super::*;

#[derive(Clone)]
pub(super) struct SharedWriter(Arc<Mutex<Box<dyn Write + Send>>>);

impl SharedWriter {
    pub(super) fn new(writer: Box<dyn Write + Send>) -> Self {
        Self(Arc::new(Mutex::new(writer)))
    }
}

impl Write for SharedWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .map_err(|_| std::io::Error::other("PTY writer lock poisoned"))?
            .write(bytes)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0
            .lock()
            .map_err(|_| std::io::Error::other("PTY writer lock poisoned"))?
            .flush()
    }
}

#[derive(Default)]
pub(super) struct TerminalQueries {
    window: u32,
}

impl TerminalQueries {
    pub(super) fn reply(&mut self, bytes: &[u8], writer: &mut impl Write) -> std::io::Result<()> {
        for byte in bytes {
            self.window = (self.window << 8) | u32::from(*byte);
            if self.window & 0x00ff_ffff == 0x001b_5b63 || self.window == 0x1b5b_3063 {
                // VT100 primary attributes; no kitty keyboard enhancement.
                writer.write_all(b"\x1b[?1;2c")?;
                writer.flush()?;
                self.window = 0;
            }
        }
        Ok(())
    }
}

#[test]
fn device_attribute_query_split_across_reads_gets_one_reply() {
    let mut queries = TerminalQueries::default();
    let mut replies = Vec::new();
    queries.reply(b"\x1b[?u\x1b[", &mut replies).unwrap();
    assert!(replies.is_empty());
    queries.reply(b"c", &mut replies).unwrap();
    assert_eq!(replies, b"\x1b[?1;2c");
    queries
        .reply(b"normal text [c\x1b[0c", &mut replies)
        .unwrap();
    assert_eq!(replies, b"\x1b[?1;2c\x1b[?1;2c");
}
