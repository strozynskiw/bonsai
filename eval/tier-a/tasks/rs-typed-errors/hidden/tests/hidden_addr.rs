use addr_parse::{parse_addr, parse_port, AddrError};

#[test]
fn api_returns_typed_error() {
    assert!(matches!(parse_addr("nohost"), Err(AddrError::MissingColon)));
    assert!(matches!(parse_addr(":80"), Err(AddrError::EmptyHost)));
    assert!(matches!(
        parse_port("abc"),
        Err(AddrError::InvalidPort { .. })
    ));
    assert!(matches!(
        parse_port("0"),
        Err(AddrError::PortOutOfRange { .. })
    ));
    assert!(matches!(
        parse_port("70000"),
        Err(AddrError::PortOutOfRange { .. })
    ));
    assert!(matches!(
        parse_addr("host:abc"),
        Err(AddrError::InvalidPort { .. })
    ));
}

#[test]
fn display_messages_preserved() {
    assert_eq!(parse_addr("nohost").unwrap_err().to_string(), "missing colon");
    assert_eq!(parse_addr(":80").unwrap_err().to_string(), "empty host");
    assert_eq!(parse_port("abc").unwrap_err().to_string(), "invalid port: abc");
    assert_eq!(parse_port("0").unwrap_err().to_string(), "port out of range: 0");
    assert_eq!(
        parse_port("70000").unwrap_err().to_string(),
        "port out of range: 70000"
    );
    assert_eq!(
        parse_addr("host:0").unwrap_err().to_string(),
        "port out of range: 0"
    );
}

#[test]
fn error_implements_error_trait() {
    fn assert_error<E: std::error::Error>() {}
    assert_error::<AddrError>();
}

#[test]
fn valid_parsing_still_works() {
    assert_eq!(
        parse_addr("localhost:8080").unwrap(),
        ("localhost".to_string(), 8080)
    );
    assert_eq!(
        parse_addr("127.0.0.1:1").unwrap(),
        ("127.0.0.1".to_string(), 1)
    );
    assert_eq!(parse_port("65535").unwrap(), 65535);
}
