use std::collections::BTreeMap;

/// A map of string keys to string values. Keys are stored lowercased.
pub type Config = BTreeMap<String, String>;

/// Parse `KEY=VALUE` lines. Blank lines and `#` comments are ignored.
/// Keys are case-insensitive and stored lowercased.
///
/// # Errors
/// Returns an error message when a non-comment line has no `=`.
pub fn parse(text: &str) -> Result<Config, String> {
    let mut out = BTreeMap::new();
    for (i, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| format!("line {}: missing '=': {raw}", i + 1))?;
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim().to_string();
        out.insert(key, value);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lowercased() {
        let cfg = parse("Host=example.com\nPort=8080\n").unwrap();
        assert_eq!(cfg.get("host"), Some(&"example.com".to_string()));
        assert_eq!(cfg.get("port"), Some(&"8080".to_string()));
    }

    #[test]
    fn skips_comments_and_blank_lines() {
        let cfg = parse("# a comment\n\n  Key = value  \n").unwrap();
        assert_eq!(cfg.get("key"), Some(&"value".to_string()));
        assert_eq!(cfg.len(), 1);
    }
}
