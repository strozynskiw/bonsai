use config_lite::{parse, tokenize, TokenKind, Value};

#[test]
fn parses_pairs_comments_and_blank_lines() {
    let document = parse(
        "# server settings\n\
         \n\
         name = \"api\"\n\
         port = 8080\n\
         tls = true\n\
         debug = false\n\
         offset = -12\n",
    )
    .unwrap();
    assert_eq!(document.get("name"), Some(&Value::Str("api".to_string())));
    assert_eq!(document.get("port"), Some(&Value::Num(8080)));
    assert_eq!(document.get("tls"), Some(&Value::Bool(true)));
    assert_eq!(document.get("debug"), Some(&Value::Bool(false)));
    assert_eq!(document.get("offset"), Some(&Value::Num(-12)));
    assert_eq!(document.entries.len(), 5);
}

#[test]
fn plain_strings_are_literal() {
    let document = parse("path = \"src/main.rs\"\nurl = \"http://x/#frag\"\n").unwrap();
    assert_eq!(document.get("path"), Some(&Value::Str("src/main.rs".to_string())));
    assert_eq!(document.get("url"), Some(&Value::Str("http://x/#frag".to_string())));
}

#[test]
fn token_kinds_are_stable() {
    let tokens = tokenize("name = \"x\"\n# note\n").unwrap();
    assert!(matches!(tokens[0].kind, TokenKind::Ident(ref name) if name == "name"));
    assert_eq!(tokens[1].kind, TokenKind::Equals);
    assert!(matches!(tokens[2].kind, TokenKind::Str(ref text) if text == "x"));
    assert_eq!(tokens[3].kind, TokenKind::Newline);
    assert!(matches!(tokens[4].kind, TokenKind::Comment(ref text) if text == " note"));
    assert_eq!(tokens.last().unwrap().kind, TokenKind::Eof);
}

#[test]
fn broken_input_is_an_error() {
    assert!(parse("name = \"unterminated\n").is_err());
    assert!(parse("name = %\n").is_err());
    assert!(parse("name \"x\"\n").is_err());
    assert!(parse("name = 1\nname = 2\n").is_err());
    assert!(parse("name = ").is_err());
}
