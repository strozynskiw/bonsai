//! Choose a Python test command without importing project code.

use std::path::Path;

#[derive(Debug, Clone, Copy)]
pub(super) struct PythonProject {
    pub(super) test_command: Option<&'static str>,
    pub(super) has_build_system: bool,
}

pub(super) fn detect(root: &Path, detect_tests: bool) -> Option<PythonProject> {
    let file = |name| {
        root.join(name)
            .symlink_metadata()
            .is_ok_and(|meta| meta.is_file())
    };
    let pytest_config = ["pytest.ini", ".pytest.ini", "pytest.toml", ".pytest.toml"]
        .into_iter()
        .any(file);
    let pyproject = file("pyproject.toml");
    if !(pyproject
        || pytest_config
        || file("setup.cfg")
        || file("setup.py")
        || file("requirements.txt"))
    {
        return None;
    }
    let content = python_source(root, Path::new("pyproject.toml"));
    let document = content
        .as_deref()
        .and_then(|text| toml::from_str::<toml::Value>(text).ok());
    let pytest = pytest_config
        || document
            .as_ref()
            .and_then(|document| document.get("tool"))
            .and_then(|tool| tool.get("pytest"))
            .is_some();
    let tests = root
        .join("tests")
        .symlink_metadata()
        .is_ok_and(|meta| meta.is_dir());
    let test_command = if !(detect_tests && (tests || pytest)) {
        None
    } else if !pytest
        && (!pyproject || document.is_some())
        && content
            .as_ref()
            .is_none_or(|text| !text.to_ascii_lowercase().contains("pytest"))
        && unittest_suite(root)
    {
        // Writing an unignored .pyc during the check changes the inputs
        // used to confirm that the result still describes this checkout.
        Some(if cfg!(windows) {
            "python -B -m unittest discover -s tests -v"
        } else {
            "python3 -B -m unittest discover -s tests -v"
        })
    } else {
        Some("python -m pytest")
    };
    Some(PythonProject {
        test_command,
        has_build_system: document
            .as_ref()
            .and_then(|document| document.get("build-system"))
            .is_some(),
    })
}

/// Detection must not import project code, probe an interpreter or follow links.
fn python_source(root: &Path, relative: &Path) -> Option<String> {
    use std::io::Read;
    let limit = if relative == Path::new("pyproject.toml") {
        1024 * 1024
    } else {
        64 * 1024
    };
    let path = root.join(relative);
    #[cfg(not(unix))]
    if !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let file = crate::agent::open_project_file(root, &path).ok()?;
    let mut source = String::new();
    file.take(limit + 1).read_to_string(&mut source).ok()?;
    (source.len() <= limit as usize).then_some(source)
}

/// Only ordinary files and directories count. Check every component of
/// src/<package> too. Unknown directory entry types keep the wider runner.
fn python_names(root: &Path, relative: &Path, left: &mut usize) -> Option<Vec<(String, bool)>> {
    #[cfg(unix)]
    let mut dir = {
        use nix::{dir::Dir, fcntl::OFlag, sys::stat::Mode};
        let flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
        let mut dir = Dir::open(root, flags, Mode::empty()).ok()?;
        for part in relative {
            dir = Dir::openat(&dir, part, flags, Mode::empty()).ok()?;
        }
        dir
    };
    #[cfg(unix)]
    let entries = dir.iter().map(|entry| {
        use nix::dir::Type;
        let entry = entry.ok()?;
        let is_dir = match entry.file_type()? {
            Type::Directory => true,
            Type::File => false,
            _ => return None,
        };
        Some((entry.file_name().to_str().ok()?.to_owned(), is_dir))
    });
    #[cfg(not(unix))]
    let entries = {
        let mut path = root.to_path_buf();
        for part in relative {
            path.push(part);
            if !path.symlink_metadata().ok()?.is_dir() {
                return None;
            }
        }
        std::fs::read_dir(path).ok()?.map(|entry| {
            let entry = entry.ok()?;
            let kind = entry.file_type().ok()?;
            if !kind.is_dir() && !kind.is_file() {
                return None;
            }
            Some((entry.file_name().into_string().ok()?, kind.is_dir()))
        })
    };
    let mut names = entries.take(*left + 1).collect::<Option<Vec<_>>>()?;
    *left = left.checked_sub(names.len())?;
    names.retain(|(name, _)| !matches!(name.as_str(), "." | ".."));
    Some(names)
}

fn other_python_tests(name: &str) -> bool {
    matches!(name, "conftest.py" | "test" | "integration_tests")
        || name.ends_with("_test.py")
        || (name.starts_with("test") && name.ends_with(".py"))
}

/// Only narrow a flat suite. A second root or a deeper source tree could
/// hide more tests. Inspect names for at most one src package, never its code.
fn unittest_files(root: &Path) -> Option<Vec<String>> {
    let mut left = 128;
    let entries = python_names(root, Path::new(""), &mut left)?;
    // Use the same ignore syntax as project search but feed it bounded,
    // no-follow reads. A nested ignore file makes the layout ambiguous.
    let mut rules = ignore::gitignore::GitignoreBuilder::new(root);
    for marker in [".gitignore", ".ignore"] {
        if entries.iter().any(|(name, _)| name == marker) {
            // add_line skips the file-level BOM handling in GitignoreBuilder::add.
            let source = python_source(root, Path::new(marker))?;
            let rules_text = source.strip_prefix('\u{feff}').unwrap_or(&source);
            for line in rules_text.lines() {
                rules.add_line(None, line).ok()?;
            }
        }
    }
    let rules = rules.build().ok()?;
    let ignored = |path: &Path, dir| rules.matched(path, dir).is_ignore();
    if ignored(Path::new("tests"), true) {
        return None;
    }
    let mut src = None;
    for (name, dir) in entries {
        if other_python_tests(&name) {
            return None;
        }
        if dir {
            if name == "src" {
                src = Some(Path::new("src").to_path_buf());
            } else if !name.starts_with('.') && !matches!(name.as_str(), "tests" | "__pycache__") {
                return None;
            }
        } else if matches!(
            name.as_str(),
            "setup.cfg" | "setup.py" | "tox.ini" | "requirements.txt" | "requirements-dev.txt"
        ) {
            let path = Path::new(&name);
            if ignored(path, false)
                || python_source(root, path)?
                    .to_ascii_lowercase()
                    .contains("pytest")
            {
                return None;
            }
        } else if name.starts_with("requirements") && name.ends_with(".txt") {
            return None;
        }
    }
    while let Some(folder) = src.take() {
        if ignored(&folder, true) {
            return None;
        }
        for (name, dir) in python_names(root, &folder, &mut left)? {
            if other_python_tests(&name) || matches!(name.as_str(), ".gitignore" | ".ignore") {
                return None;
            }
            if dir && name != "__pycache__" {
                if folder != Path::new("src")
                    || src.is_some()
                    || name.starts_with('.')
                    || matches!(
                        name.as_str(),
                        "node_modules" | "target" | "build" | "dist" | "vendor"
                    )
                {
                    return None;
                }
                src = Some(folder.join(name));
            }
        }
    }
    let mut files = Vec::new();
    let mut init = None;
    for (name, dir) in python_names(root, Path::new("tests"), &mut left)? {
        if dir && name == "__pycache__" {
            continue;
        }
        let path = Path::new("tests").join(&name);
        if dir || ignored(&path, false) {
            return None;
        }
        if name == "__init__.py" {
            init = Some(path);
            continue;
        }
        let stem = name.strip_suffix(".py")?;
        if !stem.starts_with("test")
            || !stem
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        {
            return None;
        }
        files.push(name);
    }
    if let Some(init) = init {
        let source = python_source(root, &init)?;
        // Python ignores one UTF-8 BOM at the start of a source file.
        let text = source.strip_prefix('\u{feff}').unwrap_or(&source);
        if !text.trim().is_empty() {
            return None;
        }
    }
    (1..=16).contains(&files.len()).then_some(files)
}

fn unittest_suite(root: &Path) -> bool {
    let Some(files) = unittest_files(root) else {
        return false;
    };
    let mut parser = tree_sitter::Parser::new();
    if parser
        .set_language(&tree_sitter_python::LANGUAGE.into())
        .is_err()
    {
        return false;
    }
    let mut remaining = 64 * 1024;
    files.iter().all(|file| {
        let Some(source) = python_source(root, &Path::new("tests").join(file)) else {
            return false;
        };
        if source.len() > remaining || !source.contains("unittest") || source.contains("pytest") {
            return false;
        }
        remaining -= source.len();
        unittest_module(&mut parser, &source)
    })
}

fn unittest_module(parser: &mut tree_sitter::Parser, source: &str) -> bool {
    let Some(tree) = parser.parse(source, None) else {
        return false;
    };
    let root = tree.root_node();
    if root.has_error() {
        return false;
    }
    let text = |node: tree_sitter::Node<'_>| &source[node.byte_range()];
    let mut module = false;
    let mut direct = false;
    let mut found = false;
    for item in root.named_children(&mut root.walk()) {
        match item.kind() {
            "import_statement" if text(item) == "import unittest" => module = true,
            "import_from_statement" if text(item) == "from unittest import TestCase" => {
                direct = true
            }
            // A conditional block may add pytest-only tests at import
            // time. The conventional direct-execution guard is inert.
            "if_statement"
                if item.child_by_field_name("condition").is_some_and(|node| {
                    matches!(
                        text(node),
                        r#"__name__ == "__main__""# | "__name__ == '__main__'"
                    )
                }) && item.child_by_field_name("alternative").is_none() => {}
            "function_definition"
            | "decorated_definition"
            | "if_statement"
            | "for_statement"
            | "while_statement"
            | "try_statement"
            | "with_statement"
            | "match_statement" => return false,
            "class_definition" => {
                match item.child_by_field_name("superclasses").map(text) {
                    Some("(unittest.TestCase)") if module => {}
                    Some("(TestCase)") if direct => {}
                    _ => return false,
                }
                let Some(body) = item.child_by_field_name("body") else {
                    return false;
                };
                found |= body.named_children(&mut body.walk()).any(|member| {
                    member.kind() == "function_definition"
                        && member
                            .child_by_field_name("name")
                            .is_some_and(|name| text(name).starts_with("test"))
                });
            }
            _ => {}
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verification::{VerificationConfig, VerificationProfile};

    const DISCOVER: &str = if cfg!(windows) {
        "python -B -m unittest discover -s tests -v"
    } else {
        "python3 -B -m unittest discover -s tests -v"
    };
    const UNIT: &str =
        "from unittest import TestCase\nclass Case(TestCase):\n    def test_one(self): pass\n";

    fn python_fixture() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("pyproject.toml"),
            "[project]\nname='tiny'\n",
        )
        .unwrap();
        std::fs::create_dir(root.path().join("tests")).unwrap();
        std::fs::write(root.path().join("tests/test_one.py"), UNIT).unwrap();
        root
    }

    fn python_tests(root: &Path) -> Vec<String> {
        VerificationProfile::resolve(root, &VerificationConfig::default())
            .tests
            .into_iter()
            .map(|test| test.command)
            .collect()
    }

    #[test]
    fn python_runner_avoids_bytecode_writes_only_for_inferred_commands() {
        let root = python_fixture();
        let detected = python_tests(root.path());
        assert_eq!(detected.len(), 1);
        assert!(detected[0].split_whitespace().any(|arg| arg == "-B"));
        let command = "python -m unittest discover -s tests -v";
        let config = VerificationConfig {
            test: Some(vec![command.into()]),
            ..Default::default()
        };
        let explicit = VerificationProfile::resolve(root.path(), &config);
        assert_eq!(explicit.tests[0].command, command);
    }

    #[test]
    fn python_runner_discovers_the_bundled_standard_library_suite() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("eval/suites/fixtures/language_acceptance/python");
        assert_eq!(python_tests(&root), [DISCOVER]);
        let config = VerificationConfig {
            test: Some(vec!["make test".into()]),
            ..Default::default()
        };
        let explicit = VerificationProfile::resolve(&root, &config);
        assert_eq!(explicit.tests[0].command, "make test");
        assert!(
            VerificationProfile::resolve(
                &root,
                &VerificationConfig {
                    test: Some(vec![]),
                    ..config
                },
            )
            .tests
            .is_empty()
        );
    }

    #[test]
    fn python_runner_respects_pytest_configuration_files() {
        for marker in ["pytest.toml", ".pytest.toml"] {
            let root = python_fixture();
            std::fs::write(root.path().join(marker), "[pytest]\n").unwrap();
            assert_eq!(python_tests(root.path()), ["python -m pytest"], "{marker}");
        }
    }

    #[test]
    fn python_runner_does_not_skip_conditionally_defined_tests() {
        let root = python_fixture();
        let other = root.path().join("tests/test_one.py");
        let extra = "if True:\n    def test_feature(): assert False\n";
        std::fs::write(other, format!("{UNIT}\n{extra}")).unwrap();
        assert_eq!(python_tests(root.path()), ["python -m pytest"]);
    }

    #[test]
    fn python_runner_keeps_pytest_and_mixed_suites_whole() {
        for (path, text) in [
            ("pytest.ini", "[pytest]"),
            (
                "pyproject.toml",
                "[tool.pytest.ini_options]\ntestpaths=['tests']",
            ),
            ("pyproject.toml", "[project]\ndependencies=['pytest>=8']"),
            ("requirements.txt", "pytest>=8"),
            ("setup.cfg", "[tool:pytest]"),
            ("tests/conftest.py", ""),
            ("tests/feature_test.py", "def test_feature(): pass"),
            ("test_root.py", "def test_other(): pass"),
            ("tests/test_more.py", "def test_other(): pass"),
            (
                "tests/test_more.py",
                "doc = \"\"\"import unittest\nclass Mock(unittest.TestCase): pass\"\"\"",
            ),
        ] {
            let root = python_fixture();
            assert_eq!(python_tests(root.path()), [DISCOVER]);
            std::fs::write(root.path().join(path), text).unwrap();
            assert_eq!(python_tests(root.path()), ["python -m pytest"], "{path}");
        }
        let root = python_fixture();
        let other = root.path().join("tests/test_one.py");
        std::fs::write(&other, format!("{UNIT}\ndef test_other(): pass\n")).unwrap();
        assert_eq!(python_tests(root.path()), ["python -m pytest"]);
        std::fs::write(
            &other,
            format!("{UNIT}\nclass TestOther:\n    def test_one(self): pass\n"),
        )
        .unwrap();
        assert_eq!(python_tests(root.path()), ["python -m pytest"]);
        std::fs::write(&other, UNIT).unwrap();
        std::fs::create_dir(root.path().join("tests/nested")).unwrap();
        assert_eq!(python_tests(root.path()), ["python -m pytest"]);
    }

    #[cfg(unix)]
    #[test]
    fn python_runner_never_infers_unittest_from_a_linked_suite() {
        use std::os::unix::fs::symlink;
        let outside = python_fixture();
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("pyproject.toml"), "[project]").unwrap();
        symlink(outside.path().join("tests"), root.path().join("tests")).unwrap();
        assert!(python_tests(root.path()).is_empty());
        let root = python_fixture();
        symlink(
            outside.path().join("tests/test_one.py"),
            root.path().join("tests/test_two.py"),
        )
        .unwrap();
        assert_ne!(python_tests(root.path()), [DISCOVER]);
    }

    #[test]
    fn python_runner_does_not_narrow_away_a_second_suite() {
        let root = python_fixture();
        let package = root.path().join("src/pkg");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(package.join("__init__.py"), "").unwrap();
        assert_eq!(python_tests(root.path()), [DISCOVER]);
        std::fs::write(
            package.join("test_api.py"),
            "def test_api(): assert False\n",
        )
        .unwrap();
        assert_eq!(python_tests(root.path()), ["python -m pytest"]);
    }

    #[test]
    fn python_runner_accepts_an_empty_package_initializer_with_a_utf8_bom() {
        let root = python_fixture();
        let init = root.path().join("tests/__init__.py");
        for (contents, expected) in [
            ("\u{feff}\r\n", DISCOVER),
            ("\u{feff}", DISCOVER),
            ("\u{feff}x = 1\r\n", "python -m pytest"),
            ("\u{feff}\u{feff}\r\n", "python -m pytest"),
            ("\r\n\u{feff}", "python -m pytest"),
        ] {
            std::fs::write(&init, contents).unwrap();
            assert_eq!(python_tests(root.path()), [expected], "{contents:?}");
        }
    }

    #[test]
    fn python_runner_honors_a_bom_only_at_the_start_of_an_ignore_file() {
        for marker in [".gitignore", ".ignore"] {
            let root = python_fixture();
            let path = root.path().join(marker);
            let rule = "\u{feff}tests/test_one.py\r\n";
            std::fs::write(&path, rule).unwrap();
            assert_eq!(python_tests(root.path()), ["python -m pytest"], "{marker}");

            std::fs::write(path, format!("# tests\r\n{rule}")).unwrap();
            assert_eq!(python_tests(root.path()), [DISCOVER], "{marker}");
        }
    }

    #[test]
    fn python_runner_does_not_infer_discovery_from_ignored_modules() {
        for pattern in ["tests/", "tests/test_one.py"] {
            let root = python_fixture();
            std::fs::create_dir(root.path().join(".git")).unwrap();
            std::fs::write(root.path().join(".gitignore"), pattern).unwrap();
            assert_ne!(python_tests(root.path()), [DISCOVER], "{pattern}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn python_runner_does_not_infer_discovery_with_a_linked_pytest_marker() {
        let root = python_fixture();
        let outside = tempfile::tempdir().unwrap();
        let config = outside.path().join("config");
        std::fs::write(&config, "[pytest]\n").unwrap();
        std::os::unix::fs::symlink(config, root.path().join("pytest.ini")).unwrap();
        assert_eq!(python_tests(root.path()), ["python -m pytest"]);
    }
}
