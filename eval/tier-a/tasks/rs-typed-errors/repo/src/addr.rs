/// Split `host:port` into a host string and a `u16` port.
pub fn parse_addr(s: &str) -> Result<(String, u16), String> {
    let (host, port) = s.rsplit_once(':').ok_or_else(|| "missing colon".to_string())?;
    if host.is_empty() {
        return Err("empty host".to_string());
    }
    let port = parse_port(port)?;
    Ok((host.to_string(), port))
}

/// Parse a port number, validating the range `1..=65535`.
pub fn parse_port(s: &str) -> Result<u16, String> {
    let n: u32 = s.parse().map_err(|_| format!("invalid port: {s}"))?;
    if n == 0 || n > 65535 {
        return Err(format!("port out of range: {n}"));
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
        assert_eq!(parse_addr("nohost").unwrap_err(), "missing colon");
        assert_eq!(parse_port("abc").unwrap_err(), "invalid port: abc");
        assert_eq!(parse_port("0").unwrap_err(), "port out of range: 0");
    }
}
