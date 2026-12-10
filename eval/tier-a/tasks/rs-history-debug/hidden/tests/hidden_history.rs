use history::History;

#[test]
fn most_recent_is_last_pushed() {
    let mut h = History::new();
    h.push("a");
    h.push("b");
    h.push("c");
    assert_eq!(h.most_recent(), Some("c"));
}

#[test]
fn last_n_is_most_recent_first() {
    let mut h = History::new();
    h.push("a");
    h.push("b");
    h.push("c");
    h.push("d");
    assert_eq!(h.last_n(2), vec!["d", "c"]);
    assert_eq!(h.last_n(10), vec!["d", "c", "b", "a"]);
    assert_eq!(h.last_n(0), Vec::<&str>::new());
}

#[test]
fn duplicate_push_moves_to_front() {
    let mut h = History::new();
    h.push("a");
    h.push("b");
    h.push("a");
    assert_eq!(h.len(), 2);
    assert_eq!(h.most_recent(), Some("a"));
    assert_eq!(h.last_n(2), vec!["a", "b"]);
}

#[test]
fn empty_history() {
    let h = History::new();
    assert!(h.is_empty());
    assert_eq!(h.most_recent(), None);
    assert_eq!(h.last_n(3), Vec::<&str>::new());
}
