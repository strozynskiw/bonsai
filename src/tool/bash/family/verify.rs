//! Verification recipes keep the runner and work selected by the operator.
use super::{Recipe, literal};

pub(super) fn cargo(verb: &str, mut args: &[&str]) -> Option<Recipe> {
    let detail = match verb {
        "test" => "Same Cargo test targets, name filter and output may vary",
        "build" | "check" | "clippy" | "fmt" => {
            "Same Cargo task and targets, output flags may vary"
        }
        _ => return None,
    };
    let mut recipe = Recipe::new(&["cargo", verb], detail);
    let mut filter = false;
    while let [flag, rest @ ..] = args {
        args = rest;
        match *flag {
            "-q"
            | "--quiet"
            | "-v"
            | "-vv"
            | "--verbose"
            | "--message-format=json"
            | "--message-format=short"
            | "--message-format=human" => {}
            "--offline"
            | "--locked"
            | "--frozen"
            | "--workspace"
            | "--all"
            | "--all-targets"
            | "--lib"
            | "--bins"
            | "--tests"
            | "--examples"
            | "--all-features"
            | "--no-default-features"
            | "--release" => recipe.fixed.push(flag.to_string()),
            "-p" | "--package" | "--bin" | "--test" | "--example" | "--features" | "-F" => {
                let [target, rest @ ..] = args else {
                    return None;
                };
                if !literal(target) {
                    return None;
                }
                recipe.fixed.push(
                    match *flag {
                        "-p" => "--package",
                        "-F" => "--features",
                        _ => flag,
                    }
                    .to_string(),
                );
                recipe.fixed.push(target.to_string());
                args = rest;
            }
            "--no-run" if verb == "test" => recipe.fixed.push(flag.to_string()),
            "--check" if verb == "fmt" => recipe.fixed.push(flag.to_string()),
            "--" if verb == "fmt" && args == ["--check"] => {
                recipe.fixed.push("--check".into());
                break;
            }
            "--" if verb == "clippy" && args == ["-D", "warnings"] => {
                recipe.fixed.push("-D warnings".into());
                break;
            }
            "--" if verb == "test"
                && args.iter().all(|arg| {
                    matches!(
                        *arg,
                        "--nocapture" | "--show-output" | "--exact" | "--quiet" | "-q"
                    )
                }) =>
            {
                break;
            }
            name if verb == "test" && !filter && literal(name) && !name.contains(['/', '=']) => {
                filter = true
            }
            _ => return None,
        }
    }
    if verb == "fmt" && !recipe.fixed.iter().any(|arg| arg == "--check") {
        return None;
    }
    Some(recipe)
}

pub(super) fn pytest(runner: &[&str], mut args: &[&str]) -> Option<Recipe> {
    let mut target = ".";
    let mut seen_path = false;
    while let [flag, rest @ ..] = args {
        args = rest;
        match *flag {
            "-q" | "-v" | "-vv" | "-s" | "-x" | "--quiet" | "--verbose" | "--disable-warnings"
            | "--tb=short" | "--tb=long" => {}
            "-k" => {
                let [query, rest @ ..] = rest else {
                    return None;
                };
                if query.starts_with('-') {
                    return None;
                }
                args = rest;
            }
            path if !seen_path && !path.starts_with('-') => {
                target = path.split_once("::").map_or(path, |(path, _)| path);
                seen_path = true;
            }
            _ => return None,
        }
    }
    Recipe::new(
        runner,
        "Same pytest runner and path, test names and output may vary",
    )
    .at(target)
}

pub(super) fn go_test(mut args: &[&str]) -> Option<Recipe> {
    let mut recipe = Recipe::new(
        &["go", "test"],
        "Same Go packages, test filter and verbosity may vary",
    );
    while let [arg, rest @ ..] = args {
        args = rest;
        match *arg {
            "-v" | "-short" => {}
            "-run" => {
                let [name, rest @ ..] = rest else { return None };
                if !literal(name) {
                    return None;
                }
                args = rest;
            }
            flag if flag.strip_prefix("-run=").is_some_and(literal) => {}
            "-race" | "-count=1" => recipe.fixed.push(arg.to_string()),
            path if path == "./..." || literal(path) => recipe.fixed.push(path.to_string()),
            _ => return None,
        }
    }
    Some(recipe)
}

pub(super) fn build_task(runner: &str, task: &str, args: &[&str]) -> Option<Recipe> {
    let flags: &[&str] = match (runner, task) {
        ("make", "check" | "test" | "lint" | "build") => {
            &["-s", "--silent", "--no-print-directory"]
        }
        ("mvn", "test" | "verify") => {
            &["-q", "--quiet", "-e", "--errors", "--no-transfer-progress"]
        }
        ("gradle", "check" | "test" | "build") => {
            &["-q", "--quiet", "--console=plain", "--stacktrace"]
        }
        _ => return None,
    };
    args.iter()
        .all(|flag| flags.contains(flag))
        .then(|| Recipe::new(&[runner, task], "Same build task, output flags may vary"))
}

pub(super) fn scripts(runner: &str, args: &[&str]) -> Option<Recipe> {
    if let [verb, flags @ ..] = args
        && crate::tool::risk::is_package_listing(runner, args)
    {
        let mut recipe = Recipe::new(
            &[runner, verb],
            "Same package listing, depth and output flags may vary",
        );
        if flags.contains(&"--offline") {
            recipe.fixed.push("--offline".into());
        }
        return Some(recipe);
    }
    let (script, flags) = match args {
        [
            "run",
            name @ ("test" | "lint" | "check" | "typecheck" | "build"),
            flags @ ..,
        ] => (*name, flags),
        ["test", flags @ ..] => ("test", flags),
        _ => return None,
    };
    let mut recipe = Recipe::new(
        &[runner, script],
        "Same package script, output flags may vary",
    );
    // Passthrough arguments belong to the script, not the package manager.
    // Review them as a different operation, even for an otherwise familiar flag.
    if flags.iter().any(|flag| {
        !matches!(
            *flag,
            "--silent" | "--verbose" | "--loglevel=error" | "--loglevel=warn"
        )
    }) {
        return None;
    }
    if args[0] == "run" {
        recipe.fixed.insert(1, "run".into());
    }
    Some(recipe)
}

pub(super) fn node_tests(mut args: &[&str]) -> Option<Recipe> {
    let mut target = None;
    while let [arg, rest @ ..] = args {
        args = rest;
        match *arg {
            "--test-reporter=spec" | "--test-reporter=tap" | "--test-reporter=dot" => {}
            "--test-name-pattern" => {
                let [name, rest @ ..] = rest else { return None };
                if name.starts_with('-') {
                    return None;
                }
                args = rest;
            }
            name if name
                .strip_prefix("--test-name-pattern=")
                .is_some_and(literal) => {}
            path if !path.starts_with('-') && target.is_none() => target = Some(path),
            _ => return None,
        }
    }
    let recipe = Recipe::new(
        &["node", "--test"],
        "Same Node test target, name filter and reporter may vary",
    );
    match target {
        Some(path) => recipe.at(path),
        None => Some(recipe),
    }
}

pub(super) fn lint(prog: &str, args: &[&str]) -> Option<Recipe> {
    let args = match (prog, args) {
        ("ruff", ["check", rest @ ..]) => rest,
        ("prettier" | "black", ["--check", rest @ ..]) => rest,
        ("eslint" | "mypy", args) => args,
        _ => return None,
    };
    let (target, flags) = match args.split_last() {
        Some((target, flags)) if !target.starts_with('-') => (*target, flags),
        _ => (".", args),
    };
    if flags.iter().any(|f| {
        !matches!(
            *f,
            "--quiet"
                | "-q"
                | "-v"
                | "--verbose"
                | "--no-color"
                | "--color"
                | "--no-pretty"
                | "--statistics"
        )
    }) {
        return None;
    }
    Recipe::new(
        &[prog, "check"],
        "Same lint tool and target, output flags may vary",
    )
    .at(target)
}
