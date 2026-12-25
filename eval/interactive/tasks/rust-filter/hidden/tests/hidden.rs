use filter::{Filter, Record};

fn hit(filter: &str, pairs: &[(&str, &str)]) -> bool {
    let record: Record = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    Filter::parse(filter).unwrap_or_else(|e| panic!("{filter}: {e}")).matches(&record)
}

#[test]
fn precedence() {
    let a = "a = 1 or b = 1 and c = 1";
    assert!(hit(a, &[("a", "1")]));
    assert!(!hit(a, &[("b", "1")]));
    assert!(hit(a, &[("b", "1"), ("c", "1")]));
    let n = "not a = 1 and b = 1";
    assert!(hit(n, &[("b", "1")]));
    assert!(!hit(n, &[]));
    assert!(!hit("not a = 1 or a = 1 and b = 2", &[("a", "1")]));
}

#[test]
fn parentheses_with_and_without_spaces() {
    for f in ["(a = 1 or b = 1) and c = 1", "( a = 1 or b = 1 ) and c = 1", "((a = 1) or (b = 1)) and c = 1"] {
        assert!(hit(f, &[("b", "1"), ("c", "1")]), "{f}");
        assert!(!hit(f, &[("a", "1")]), "{f}");
    }
    assert!(!hit("not (a = 1 or b = 1)", &[("b", "1")]));
    assert!(hit("not not a = 1", &[("a", "1")]));
}

#[test]
fn positions() {
    for (text, at) in [("a = 1 and b ? 2", 12), ("a ~ 1", 2), ("(a = 1", 6), ("a = 1)", 5), ("a = 1 b = 2", 6), ("", 0), ("a = 1 or", 8)] {
        let error = Filter::parse(text).unwrap_err();
        assert_eq!(error.position, at, "{text:?}: {error}");
    }
    // Characters, not bytes.
    assert_eq!(Filter::parse("imię = Żółć and b ? 2").unwrap_err().position, 18);
}

#[test]
fn deep_nesting_does_not_crash() {
    let text = format!("{}a = 1{}", "(".repeat(300), ")".repeat(300));
    assert!(Filter::parse(&text).is_ok());
}
