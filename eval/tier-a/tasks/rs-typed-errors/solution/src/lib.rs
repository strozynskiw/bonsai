//! Parsing for `host:port` addresses.

mod addr;

pub use addr::{parse_addr, parse_port, AddrError};
