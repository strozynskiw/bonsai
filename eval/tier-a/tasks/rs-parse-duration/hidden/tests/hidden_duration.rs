use duration_parse::{format_duration, parse_duration, DurationParseError};
use std::time::Duration;

#[test]
fn parses_single_units() {
    assert_eq!(parse_duration("45s").unwrap(), Duration::from_secs(45));
    assert_eq!(parse_duration("2m").unwrap(), Duration::from_secs(120));
    assert_eq!(parse_duration("3h").unwrap(), Duration::from_secs(10800));
    assert_eq!(parse_duration("1d").unwrap(), Duration::from_secs(86400));
}

#[test]
fn parses_combined_and_compact() {
    assert_eq!(parse_duration("1h30m").unwrap(), Duration::from_secs(5400));
    assert_eq!(parse_duration("2h 30m 15s").unwrap(), Duration::from_secs(9015));
    assert_eq!(parse_duration("1d 6h").unwrap(), Duration::from_secs(108000));
}

#[test]
fn parses_bare_seconds() {
    assert_eq!(parse_duration("90").unwrap(), Duration::from_secs(90));
    assert_eq!(parse_duration("0").unwrap(), Duration::from_secs(0));
}

#[test]
fn errors_are_typed() {
    assert!(matches!(parse_duration(""), Err(DurationParseError::Empty)));
    assert!(matches!(parse_duration("   "), Err(DurationParseError::Empty)));
    assert!(matches!(
        parse_duration("10x"),
        Err(DurationParseError::UnknownUnit { .. })
    ));
    assert!(matches!(
        parse_duration("1h 10x"),
        Err(DurationParseError::UnknownUnit { .. })
    ));
    assert!(matches!(
        parse_duration("abc"),
        Err(DurationParseError::InvalidNumber { .. })
    ));
    assert!(matches!(
        parse_duration("-3s"),
        Err(DurationParseError::InvalidNumber { .. })
    ));
}

#[test]
fn error_implements_display_and_error() {
    fn is_error<T: std::error::Error>(_: &T) -> bool {
        true
    }
    let err = parse_duration("10x").unwrap_err();
    assert!(is_error(&err));
    assert!(err.to_string().contains('x'));
    let empty = parse_duration("").unwrap_err();
    assert!(!empty.to_string().is_empty());
}

#[test]
fn round_trips_with_format() {
    for secs in [0u64, 59, 60, 3665, 86399] {
        let d = Duration::from_secs(secs);
        assert_eq!(parse_duration(&format_duration(d)).unwrap(), d);
    }
}
