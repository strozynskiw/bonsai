use super::parse::Config;

/// Fetch a value by case-insensitive key.
pub fn lookup<'a>(config: &'a Config, key: &str) -> Option<&'a str> {
    config
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
}

/// Merge `base` with `layer`; keys in `layer` win. Keys are case-insensitive.
pub fn overlay(base: &Config, layer: &Config) -> Config {
    let mut out = base.clone();
    for (k, v) in layer {
        let key = k.to_ascii_lowercase();
        out.retain(|existing, _| !existing.eq_ignore_ascii_case(&key));
        out.insert(key, v.clone());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::parse;

    #[test]
    fn lookup_exact_case() {
        let cfg = parse("host=example.com\n").unwrap();
        assert_eq!(lookup(&cfg, "host"), Some("example.com"));
    }

    #[test]
    fn overlay_exact_case() {
        let base = parse("host=old.example\n").unwrap();
        let layer = parse("host=new.example\n").unwrap();
        let merged = overlay(&base, &layer);
        assert_eq!(lookup(&merged, "host"), Some("new.example"));
    }
}
