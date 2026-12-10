use semver_lite::{sort_versions, Version};

fn v(s: &str) -> Version {
    Version::parse(s).unwrap()
}

#[test]
fn numeric_fields_compare_numerically() {
    assert!(v("1.9.0") < v("1.10.0"));
    assert!(v("0.0.9") < v("0.0.10"));
    assert!(v("2.0.0") > v("1.99.99"));
}

#[test]
fn prerelease_has_lower_precedence() {
    assert!(v("2.0.0-rc.1") < v("2.0.0"));
    assert!(v("1.0.0-alpha") < v("1.0.0"));
}

#[test]
fn spec_example_chain() {
    let chain = [
        "1.0.0-alpha", "1.0.0-alpha.1", "1.0.0-alpha.beta", "1.0.0-beta",
        "1.0.0-beta.2", "1.0.0-beta.11", "1.0.0-rc.1", "1.0.0",
    ];
    for w in chain.windows(2) {
        assert!(v(w[0]) < v(w[1]), "{} < {}", w[0], w[1]);
    }
}

#[test]
fn build_metadata_ignored() {
    assert_eq!(v("1.0.0+a"), v("1.0.0+b"));
    assert_eq!(v("1.0.0-rc.1+x").cmp(&v("1.0.0-rc.1")), std::cmp::Ordering::Equal);
}

#[test]
fn sort_whole_list() {
    let mut xs: Vec<Version> = ["1.10.0", "1.9.0", "2.0.0", "2.0.0-rc.1", "1.9.0-beta"].iter().map(|s| v(s)).collect();
    sort_versions(&mut xs);
    let got: Vec<String> = xs.iter().map(|x| x.to_string()).collect();
    assert_eq!(got, ["1.9.0-beta", "1.9.0", "1.10.0", "2.0.0-rc.1", "2.0.0"]);
}
