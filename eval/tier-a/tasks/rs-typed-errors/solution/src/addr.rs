use std::fmt;

/// An error produced while parsing a `host:port` address or a port number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddrError {
    /// The input contained no `:`.
    MissingColon,
    /// The host part before the colon was empty.
    EmptyHost,
    /// The port part was not a number.
    InvalidPort { input: String },
    /// The port was `0` or greater than `65535`.
    PortOutOfRange { port: u32 },
}

impl fmt::Display for AddrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AddrError::MissingColon => write!(f, "missing colon"),
            AddrError::EmptyHost => write!(f, "empty host"),
            AddrError::InvalidPort { input } => write!(f, "invalid port: {input}"),
            AddrError::PortOutOfRange { port } => write!(f, "port out of range: {port}"),
        }
    }
}

impl std::error::Error for AddrError {}

/// Split `host:port` into a host string and a `u16` port.
pub fn parse_addr(s: &str) -> Result<(String, u16), AddrError> {
    let (host, port) = s.rsplit_once(':').ok_or(AddrError::MissingColon)?;
    if host.is_empty() {
        return Err(AddrError::EmptyHost);
    }
    let port = parse_port(port)?;
    Ok((host.to_string(), port))
}

/// Parse a port number, validating the range `1..=65535`.
pub fn parse_port(s: &str) -> Result<u16, AddrError> {
    let n: u32 = s
        .parse()
        .map_err(|_| AddrError::InvalidPort { input: s.to_string() })?;
    if n == 0 || n > 65535 {
        return Err(AddrError::PortOutOfRange { port: n });
    }
    Ok(n as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses() {
        assert_eq!(
            parse_addr("localhost:8080").unwrap(),
            ("localhost".to_string(), 8080)
        );
        assert_eq!(parse_port("65535").unwrap(), 65535);
    }

    #[test]
    fn errors_have_messages() {
        assert_eq!(parse_addr("nohost").unwrap_err().to_string(), "missing colon");
        assert_eq!(parse_port("abc").unwrap_err().to_string(), "invalid port: abc");
        assert_eq!(parse_port("0").unwrap_err().to_string(), "port out of range: 0");
    }
}
