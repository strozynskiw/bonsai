use config_lite::{parse, tokenize, Value};

fn error_position(input: &str) -> (usize, usize) {
    match parse(input) {
        Ok(document) => panic!("expected an error, parsed {document:?}"),
        Err(error) => (error.line(), error.column()),
    }
}

#[test]
fn supported_escapes_decode() {
    let document = parse(
        "path = \"C:\\\\tmp\\\\\\\"x\\\"\"\nnote = \"line\\nbreak\\ttab\\r\"\nescaped = \"\\\\q\"\n",
    )
    .unwrap();
    assert_eq!(document.get("path"), Some(&Value::Str("C:\\tmp\\\"x\"".to_string())));
    assert_eq!(document.get("note"), Some(&Value::Str("line\nbreak\ttab\r".to_string())));
    assert_eq!(document.get("escaped"), Some(&Value::Str("\\q".to_string())));
}

#[test]
fn documents_with_escapes_still_parse() {
    let document = parse("a = \"x\\\"y\" # quoted\nb = 1\nc = false\nd = -7\n").unwrap();
    assert_eq!(document.get("a"), Some(&Value::Str("x\"y".to_string())));
    assert_eq!(document.get("b"), Some(&Value::Num(1)));
    assert_eq!(document.get("c"), Some(&Value::Bool(false)));
    assert_eq!(document.get("d"), Some(&Value::Num(-7)));
}

#[test]
fn unknown_escape_points_at_the_backslash() {
    assert_eq!(error_position("name = \"bad\\q\"\n"), (1, 12));
    assert_eq!(error_position("a = 1\nb = \"ok\\x41\"\n"), (2, 8));
}

#[test]
fn unterminated_string_points_at_the_opening_quote() {
    assert_eq!(error_position("greeting = \"hello\n"), (1, 12));
    assert_eq!(error_position("x = \"abc"), (1, 5));
    assert_eq!(error_position("x = \"abc\\"), (1, 5));
}

#[test]
fn columns_count_characters_not_bytes() {
    assert_eq!(error_position("key = \"αβ\" @\n"), (1, 12));
    assert_eq!(error_position("a = \"héllo\" x\n"), (1, 13));
    assert_eq!(error_position("# naïve\nx = 2 @\n"), (2, 7));
}

#[test]
fn unexpected_characters_report_their_own_position() {
    assert_eq!(error_position("port = 80@\n"), (1, 10));
    assert_eq!(error_position("a = 1\nb = 2\nc = %\n"), (3, 5));
}

#[test]
fn lexer_errors_expose_positions_too() {
    let error = tokenize("a = 1\n\"oops\n").unwrap_err();
    assert_eq!((error.line(), error.column()), (2, 1));
    let error = tokenize("a = 1\nb = # fine\n@\n").unwrap_err();
    assert_eq!((error.line(), error.column()), (3, 1));
}

#[test]
fn parser_errors_point_at_the_token_that_did_not_fit() {
    assert_eq!(error_position("name \"x\"\n"), (1, 6));
    assert_eq!(error_position("a = 1 2\n"), (1, 7));
    assert_eq!(error_position("a = 1\nb = 2\nc = true false\n"), (3, 10));
    assert_eq!(error_position("a = \"x\\ny\" b = 1\n"), (1, 12));
}

#[test]
fn missing_values_report_the_end_of_input() {
    assert_eq!(error_position("port = "), (1, 8));
    assert_eq!(error_position("a = 1\nport = "), (2, 8));
}

#[test]
fn duplicate_keys_point_at_the_repeated_key() {
    assert_eq!(error_position("name = \"a\"\nport = 1\nname = \"b\"\n"), (3, 1));
    assert_eq!(error_position("a = 1\n  a = 2\n"), (2, 3));
}
