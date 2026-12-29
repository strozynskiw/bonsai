//! Evidence from the Go test runner, including flags that replace actual execution.

use super::{VerificationCheckStatus, decimal_count};

fn option(arg: &str) -> Option<(&str, Option<&str>)> {
    let flag = arg.strip_prefix('-')?;
    let flag = flag.strip_prefix('-').unwrap_or(flag);
    let flag = flag.strip_prefix("test.").unwrap_or(flag);
    Some(
        flag.split_once('=')
            .map_or((flag, None), |(name, value)| (name, Some(value))),
    )
}

fn enabled(value: Option<&str>) -> bool {
    !matches!(value, Some("false" | "False" | "FALSE" | "0" | "f" | "F"))
}

fn obscures_tests(arg: &str) -> bool {
    match option(arg) {
        Some(("list" | "exec" | "bench", value)) => value != Some(""),
        Some(("c" | "n", value)) => enabled(value),
        _ => false,
    }
}

/// The shell normalizer drops leading assignments. A hidden listing or
/// replacement test executable can still emit an ordinary "ok" line.
pub(super) fn overridden(command: &str) -> bool {
    let hides_tests = |flags: &str| {
        flags
            .split_whitespace()
            .any(|arg| obscures_tests(arg.trim_matches(['\'', '"'])))
    };
    std::env::var("GOFLAGS").is_ok_and(|flags| hides_tests(&flags))
        || (command.contains("GOFLAGS")
            && crate::tool::shell_script(command).is_none_or(|script| {
                script
                    .commands
                    .iter()
                    .flat_map(|part| &part.words)
                    .filter_map(|word| word.strip_prefix("GOFLAGS="))
                    .any(hides_tests)
            }))
}

/// A package can pass without running any tests. In JSON even the package
/// "pass" event is emitted for an empty selection, so require a named test.
pub(super) fn summary(arguments: &[String], stdout: &str, stderr: &str) -> VerificationCheckStatus {
    use VerificationCheckStatus::{Passed, Pending};

    if arguments.iter().skip(2).any(|arg| obscures_tests(arg)) {
        return Pending;
    }

    // GOFLAGS can select JSON even when -json is absent from the command.
    let json = arguments
        .iter()
        .skip(2)
        .filter_map(|arg| option(arg))
        .rev()
        .find_map(|(name, value)| (name == "json").then(|| enabled(value)));
    if json.unwrap_or_else(|| stdout.trim_start().starts_with('{')) {
        return if stdout.lines().any(|line| {
            serde_json::from_str::<serde_json::Value>(line).is_ok_and(|event| {
                event["Action"] == "pass" && event["Test"].as_str().is_some_and(|s| !s.is_empty())
            })
        }) {
            Passed
        } else {
            Pending
        };
    }

    let mut passed = false;
    let mut warning = false;
    let mut empty_package = false;
    let mut skipped = false;
    let mut named_pass = false;
    for line in stdout.lines().chain(stderr.lines()).map(str::trim) {
        skipped |= line.starts_with("--- SKIP:");
        named_pass |= line.starts_with("--- PASS:");
        if line == "testing: warning: no tests to run" {
            warning = true;
        }
        let mut fields = line.split_whitespace();
        if let (Some("ok"), Some(_), Some(duration)) = (fields.next(), fields.next(), fields.next())
        {
            if line.contains("[no tests to run]") {
                empty_package = true;
            } else if duration == "(cached)"
                || duration
                    .strip_suffix('s')
                    .and_then(|n| n.split_once('.'))
                    .is_some_and(|(secs, fraction)| decimal_count(secs) && decimal_count(fraction))
            {
                passed = true;
            }
        }
    }
    // Local-directory mode prints the warning without the package suffix.
    // In a package list a warning can belong to a different, empty package.
    if passed && (!warning || empty_package) && (!skipped || named_pass) {
        Passed
    } else {
        Pending
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        VerificationCheckStatus, observed_check_output, observed_verification_kind,
    };

    #[test]
    fn go_test_requires_a_nonempty_package_result() {
        use VerificationCheckStatus::{Passed, Pending};

        // Short-circuit alternatives are excluded before output parsing.
        assert_eq!(observed_verification_kind("go test ./... || true"), None);
        let empty = "?   \texample/empty\t[no test files]\n";
        let miss = "ok  \texample/cart\t0.074s [no tests to run]\n";
        let pass = "ok  \texample/cart\t0.074s\n";
        let cached = "ok  \texample/cart\t(cached)\n";
        let warning = "testing: warning: no tests to run\n";
        for (command, output, error, expected) in [
            ("go test ./...", empty, "", Pending),
            ("go test ./...", "", "", Pending),
            (
                "go test -run Absent ./...",
                &format!("{empty}{miss}"),
                "",
                Pending,
            ),
            (
                "go test -run Absent",
                &format!("{warning}PASS\n{pass}"),
                "",
                Pending,
            ),
            ("go test -run Absent", pass, warning, Pending),
            (
                "go test -list . ./cart",
                &format!("TestTotal\n{pass}"),
                "",
                Pending,
            ),
            ("go test --list=Total ./cart", cached, "", Pending),
            ("go test ./cart -args -test.list=.", pass, "", Pending),
            (
                "go test -run Absent -cover ./cart",
                "ok  \tfoo\t(cached)\tcoverage: [no statements] [no tests to run]\n",
                "",
                Pending,
            ),
            ("go test -c ./cart", "", "", Pending),
            ("go test -n ./cart", "cd .\n", "", Pending),
            ("go test -exec=true ./cart", pass, "", Pending),
            ("go test -run TestTotal ./cart", pass, "", Passed),
            ("go test ./...", &format!("{empty}{cached}"), "", Passed),
            (
                "go test -run TestTotal ./...",
                &format!("{miss}{cached}"),
                "",
                Passed,
            ),
            ("go test ./... && git diff --check", pass, "", Passed),
            ("go test ./... | tail -1", pass, "", Pending),
            ("go test ./...", "ok cart\n", "", Pending),
            ("go test ./...", "PASS\n", "", Pending),
        ] {
            assert_eq!(
                observed_check_output(command, output, error),
                expected,
                "{command} {output}"
            );
        }
    }

    #[test]
    fn go_test_flags_must_preserve_actual_execution() {
        use VerificationCheckStatus::{Passed, Pending};

        let cached = "ok  \texample/cart\t(cached)\n";
        for command in [
            "go test --list . ./cart",
            "go test -run None -bench=. ./cart",
            "go test -run None ./cart -args -test.bench=.",
            "GOFLAGS=-list=. go test ./cart",
            "env GOFLAGS=-exec=true go test ./cart",
        ] {
            assert_eq!(
                observed_check_output(command, cached, ""),
                Pending,
                "{command}"
            );
        }
        let skipped = format!("=== RUN   TestTotal\n--- SKIP: TestTotal (0.00s)\nPASS\n{cached}");
        assert_eq!(
            observed_check_output("go test -v ./cart", &skipped, ""),
            Pending
        );
        for command in [
            "go test -json=FALSE ./cart",
            "go test -n=false -c=false ./cart",
            "go test -exec= -list= ./cart",
            "GOFLAGS=-p=2 go test ./cart",
        ] {
            assert_eq!(
                observed_check_output(command, cached, ""),
                Passed,
                "{command}"
            );
        }
        let event = r#"{"Action":"pass","Package":"example/cart","Test":"TestTotal"}"#;
        assert_eq!(
            observed_check_output("GOFLAGS=-json go test ./cart", event, ""),
            Passed
        );
    }

    #[test]
    fn go_test_inherited_listing_cannot_verify_a_change() {
        const CHILD: &str = "BONSAI_TEST_GO_LISTING";
        if std::env::var_os(CHILD).is_some() {
            assert_eq!(
                observed_check_output(
                    "go test ./cart",
                    "TestTotal\nok  \texample/cart\t0.02s\n",
                    ""
                ),
                VerificationCheckStatus::Pending
            );
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("go_test_inherited_listing_cannot_verify_a_change")
            .env(CHILD, "1")
            .env("GOFLAGS", "-list=.")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
    }

    #[test]
    fn go_test_json_needs_a_test_pass_not_just_a_package_pass() {
        use VerificationCheckStatus::{Passed, Pending};

        let command = "go test -json ./...";
        let package = r#"{"Action":"pass","Package":"example/cart","Elapsed":0.07}"#;
        let skip = r#"{"Action":"skip","Package":"example/cart","Test":"TestTotal"}"#;
        let test = r#"{"Action":"pass","Package":"example/cart","Test":"TestTotal"}"#;
        for output in [
            package,
            skip,
            "ok  \texample/cart\t0.012s\n",
            &format!("{skip}\n{package}"),
            "{bad json",
        ] {
            assert_eq!(
                observed_check_output(command, output, ""),
                Pending,
                "{output}"
            );
        }
        let output = format!("{skip}\n{test}\n{package}");
        assert_eq!(observed_check_output(command, &output, ""), Passed);
    }
}
