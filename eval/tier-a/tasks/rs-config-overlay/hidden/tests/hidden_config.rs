use config_loader::{lookup, overlay, parse};

#[test]
fn lookup_is_case_insensitive() {
    let cfg = parse("Host = example.com\nPort=8080\n").unwrap();
    assert_eq!(lookup(&cfg, "host"), Some("example.com"));
    assert_eq!(lookup(&cfg, "HOST"), Some("example.com"));
    assert_eq!(lookup(&cfg, "pOrT"), Some("8080"));
    assert_eq!(lookup(&cfg, "missing"), None);
}

#[test]
fn overlay_overrides_case_insensitively() {
    let base = parse("host=old.example\nport=80\n").unwrap();
    let layer = parse("HOST=new.example\n").unwrap();
    let merged = overlay(&base, &layer);
    assert_eq!(lookup(&merged, "host"), Some("new.example"));
    assert_eq!(lookup(&merged, "HOST"), Some("new.example"));
    assert_eq!(merged.len(), 2);
    assert_eq!(lookup(&merged, "port"), Some("80"));
}

#[test]
fn overlay_handles_raw_uppercase_layer_keys() {
    let base = parse("host=old.example\nport=80\n").unwrap();
    let mut layer = parse("").unwrap();
    layer.insert("HOST".to_string(), "new.example".to_string());
    let merged = overlay(&base, &layer);
    assert_eq!(merged.len(), 2);
    assert_eq!(lookup(&merged, "host"), Some("new.example"));
    assert_eq!(lookup(&merged, "HOST"), Some("new.example"));
    assert_eq!(lookup(&merged, "port"), Some("80"));
}

#[test]
fn overlay_preserves_unrelated() {
    let base = parse("a=1\nb=2\n").unwrap();
    let layer = parse("A=10\n").unwrap();
    let merged = overlay(&base, &layer);
    assert_eq!(merged.len(), 2);
    assert_eq!(lookup(&merged, "a"), Some("10"));
    assert_eq!(lookup(&merged, "b"), Some("2"));
}
