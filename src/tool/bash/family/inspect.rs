//! Inspection recipes bind the file, search root or Git operation.
use super::{Recipe, cluster, literal, number, window};

pub(super) fn inspect(prog: &str, args: &[&str]) -> Option<Recipe> {
    let file = |path| {
        Recipe::new(
            &["file preview"],
            "Same file via cat, head, tail, wc, nl or sed ranges",
        )
        .at(path)
    };
    match (prog, args) {
        ("cat", [flags @ .., path]) if flags.iter().all(|f| cluster(f, "nbsET")) => file(path),
        ("nl", [path]) => file(path),
        ("wc", [flags @ .., path]) if flags.iter().all(|f| cluster(f, "lmwc")) => file(path),
        ("head" | "tail", [flags @ .., path]) if window(flags) => file(path),
        ("sed", ["-n", range, path]) => {
            let (start, end) = range.strip_suffix('p')?.split_once(',')?;
            if number(start) && number(end) {
                file(path)
            } else {
                None
            }
        }
        ("ls" | "du", _) => {
            let (path, flags) = match args.split_last() {
                Some((path, flags)) if !path.starts_with('-') => (*path, flags),
                _ => (".", args),
            };
            let options = if prog == "ls" { "alh1tSrAdF" } else { "shk" };
            if !flags.iter().all(|f| cluster(f, options)) {
                return None;
            }
            Recipe::new(&[prog], "Same listing target, display flags may vary").at(path)
        }
        ("find", [root, args @ ..]) => {
            let mut args = args;
            while !args.is_empty() {
                args = match args {
                    ["-type", "d" | "f", rest @ ..] => rest,
                    ["-name" | "-iname", name, rest @ ..]
                        if literal(name) || extension_glob(name) =>
                    {
                        rest
                    }
                    ["-maxdepth" | "-mindepth", n, rest @ ..] if number(n) => rest,
                    ["-print"] => break,
                    _ => return None,
                };
            }
            Recipe::new(
                &["find"],
                "Same root, name, type and depth filters may vary",
            )
            .at(root)
        }
        ("fd", [flags @ .., query, root])
            if !query.starts_with('-')
                && flags
                    .iter()
                    .all(|f| matches!(*f, "-i" | "-s" | "-F" | "-p")) =>
        {
            Recipe::new(
                &["fd"],
                "Same fd root, search text and display flags may vary",
            )
            .at(root)
        }
        ("jq", [flags @ .., filter, path])
            if flags.iter().all(|f| cluster(f, "rcMS"))
                && filter.starts_with('.')
                && filter
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._".contains(&b)) =>
        {
            Recipe::new(
                &["jq"],
                "Same JSON file, field selection and display flags may vary",
            )
            .at(path)
        }
        _ => None,
    }
}

fn extension_glob(value: &str) -> bool {
    value
        .strip_prefix("*.")
        .is_some_and(|ext| !ext.is_empty() && ext.bytes().all(|b| b.is_ascii_alphanumeric()))
}

pub(super) fn search(prog: &str, mut args: &[&str]) -> Option<Recipe> {
    let mut recipe = Recipe::new(
        &[prog],
        "Same search tool and root, query and display flags may vary",
    );
    let mut recursive = false;
    let mut files = false;
    while let [flag, rest @ ..] = args {
        if cluster(
            flag,
            if prog == "rg" {
                "nisSwFxclovH"
            } else {
                "nirwEFxclovH"
            },
        ) || matches!(
            *flag,
            "--line-number"
                | "--ignore-case"
                | "--fixed-strings"
                | "--count"
                | "--files-with-matches"
        ) {
            recursive |= prog == "grep" && !flag.starts_with("--") && flag.contains('r');
            args = rest;
        } else if *flag == "--files" && prog == "rg" {
            files = true;
            args = rest;
        } else if matches!(*flag, "-g" | "--glob") && prog == "rg" {
            let [glob, rest @ ..] = rest else { return None };
            if !extension_glob(glob) {
                return None;
            }
            recipe.fixed.push(format!("--glob={glob}"));
            args = rest;
        } else if matches!(*flag, "-A" | "-B" | "-C" | "-m" | "--max-count") {
            let [n, rest @ ..] = rest else { return None };
            if !number(n) {
                return None;
            }
            args = rest;
        } else {
            break;
        }
    }
    if recursive {
        recipe.fixed.push("-r".into());
    }
    let root = match (files, args) {
        (true, []) => ".",
        (true, [root]) => *root,
        (false, [query]) if prog == "rg" && !query.starts_with('-') => ".",
        (false, [query, root]) if !query.starts_with('-') => *root,
        _ => return None,
    };
    recipe
        .fixed
        .push(if files { "files" } else { "search" }.into());
    recipe.at(root)
}

/// Bind both the repository and the resource number. No inferred remote,
/// alternate host, free-form API call, browser, watch or template option.
pub(super) fn forge(program: &str, args: &[&str]) -> Option<Recipe> {
    let [kind, verb, id, rest @ ..] = args else {
        return None;
    };
    if !number(id) {
        return None;
    }
    let flags: &[&str] = match (program, *kind, *verb) {
        ("gh", "pr", "diff") => &["--name-only", "--patch", "--color=never"],
        ("gh", "pr", "checks") => &["--required"],
        ("gh", "pr" | "issue", "view") => &["--comments", "-c"],
        ("glab", "mr", "diff") => &["--raw", "--color=never"],
        ("glab", "mr" | "issue", "view") => &["--comments", "-c"],
        _ => return None,
    };
    let mut repo = None;
    let mut args = rest;
    while let [flag, tail @ ..] = args {
        args = tail;
        if matches!(*flag, "--repo" | "-R") && repo.is_none() {
            let [value, tail @ ..] = args else {
                return None;
            };
            let (owner, name) = value.split_once('/')?;
            if ![owner, name].iter().all(|part| {
                literal(part)
                    && !part.starts_with('.')
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
            }) {
                return None;
            }
            repo = Some(*value);
            args = tail;
        } else if !flags.contains(flag) {
            return None;
        }
    }
    Some(Recipe::new(
        &[program, kind, verb, id, "--repo", repo?],
        "Same repository, item and operation, display filters may vary",
    ))
}

pub(super) fn git(args: &[&str]) -> Option<Recipe> {
    let args = args.strip_prefix(&["--no-pager"]).unwrap_or(args);
    let [
        verb @ ("status" | "diff" | "log" | "show" | "ls-files" | "branch" | "worktree"
        | "rev-list" | "ls-tree"),
        args @ ..,
    ] = args
    else {
        return None;
    };
    let mut recipe = Recipe::new(
        &["git", verb],
        "Same Git operation and target, display flags and limits may vary",
    );
    let mut rest = args;
    while let [flag, tail @ ..] = rest {
        rest = tail;
        if *flag == "--"
            && matches!(
                *verb,
                "status" | "diff" | "log" | "show" | "ls-files" | "ls-tree"
            )
        {
            let [path] = rest else { return None };
            return recipe.at(path);
        }
        match (*verb, *flag) {
            (
                "status",
                "-s" | "--short" | "-b" | "--branch" | "-sb" | "-bs" | "--porcelain"
                | "--porcelain=v1" | "--porcelain=v2",
            ) => {}
            ("diff", "--staged" | "--cached") => recipe.fixed.push("--cached".into()),
            (
                "diff" | "log" | "show",
                "--stat" | "--shortstat" | "--name-only" | "--name-status" | "--numstat"
                | "--no-color" | "--color=never" | "-p" | "--patch" | "--no-patch",
            ) => {}
            (
                "diff",
                "--check" | "-w" | "--ignore-space-change" | "--ignore-all-space" | "--summary",
            ) => {}
            ("diff" | "show", arg) if arg.strip_prefix("-U").is_some_and(number) => {}
            (
                "log" | "show",
                "--oneline" | "--decorate" | "--no-decorate" | "--graph" | "--no-merges"
                | "--first-parent",
            ) => {}
            ("log" | "rev-list", "-n" | "--max-count" | "--skip") => {
                let [n, tail @ ..] = rest else {
                    return None;
                };
                if !number(n) {
                    return None;
                }
                rest = tail;
            }
            ("log" | "rev-list", n)
                if ["-n", "-", "--max-count=", "--skip="]
                    .iter()
                    .any(|p| n.strip_prefix(p).is_some_and(number)) => {}
            ("log" | "rev-list", "--all") => recipe.fixed.push("--all".into()),
            ("rev-list", "--count" | "--oneline") => {}
            ("ls-files", "-s" | "--stage" | "-z" | "--full-name") => {}
            (
                "branch",
                "-a" | "--all" | "-r" | "--remotes" | "-v" | "-vv" | "--list" | "--show-current",
            ) => {}
            ("worktree", "list") if recipe.fixed.len() == 2 => recipe.fixed.push("list".into()),
            ("worktree", "--porcelain" | "-v" | "--verbose") if recipe.fixed.len() == 3 => {}
            ("ls-tree", "-r" | "-l" | "--name-only" | "--long" | "--full-tree") => {}
            ("diff" | "log" | "show" | "rev-list" | "ls-tree", rev)
                if literal(rev) && !rev.contains([':', '=', '@']) =>
            {
                recipe.fixed.push(rev.to_string())
            }
            _ => return None,
        }
    }
    (*verb != "worktree" || recipe.fixed.len() == 3).then_some(recipe)
}
