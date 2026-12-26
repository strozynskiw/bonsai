//! `[worktree]`: what each separate checkout of the project gets for itself,
//! and which commands must not run in two of them at once.

use std::collections::BTreeMap;
use std::path::Path;

use ::glob::Pattern;
use serde::Deserialize;

const DEFAULT_FIRST_PORT: u16 = 41_000;
/// How many ports one checkout may use: `{port}` to `{port+9}`.
const PORTS_PER_CHECKOUT: u32 = 10;

/// `[worktree]` as one file states it.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct WorktreeSection {
    pub setup: Option<Vec<String>>,
    pub first_port: Option<u16>,
    pub env: BTreeMap<String, String>,
    pub exclusive: BTreeMap<String, Vec<String>>,
}

/// The merged `[worktree]` settings.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct WorktreeConfig {
    /// Commands that prepare a new checkout, in order.
    pub setup: Vec<String>,
    first_port: Option<u16>,
    env: BTreeMap<String, String>,
    /// Commands that use a named resource, as patterns.
    pub exclusive: BTreeMap<String, Vec<Pattern>>,
    /// Why the settings cannot be used. Guessing would let a checkout share
    /// the database or ports it was meant to have for itself.
    pub problem: Option<String>,
}

/// Where a checkout is, for filling in its settings.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CheckoutPlace<'a> {
    /// A small number no other unfinished checkout has.
    pub slot: u32,
    pub root: &'a Path,
    /// Writable, outside the checkout, and removed with it.
    pub build: &'a Path,
}

/// What a `{name}` in an environment value stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Placeholder {
    Slot,
    Root,
    Build,
    Port(u32),
}

impl Placeholder {
    /// `None` when the text is not written like a placeholder.
    fn parse(inner: &str) -> Option<Result<Self, String>> {
        let (name, offset) = match inner.split_once('+') {
            Some((name, offset)) => (name, Some(offset)),
            None => (inner, None),
        };
        if name.is_empty() || !name.bytes().all(|byte| byte.is_ascii_lowercase()) {
            return None;
        }
        Some(match (name, offset) {
            ("slot", None) => Ok(Self::Slot),
            ("root", None) => Ok(Self::Root),
            ("build", None) => Ok(Self::Build),
            ("port", None) => Ok(Self::Port(0)),
            ("port", Some(offset)) => match offset.parse::<u32>() {
                Ok(offset) if offset < PORTS_PER_CHECKOUT => Ok(Self::Port(offset)),
                _ => Err(format!(
                    "`{{{inner}}}` is out of range; use {{port}} to {{port+{}}}",
                    PORTS_PER_CHECKOUT - 1
                )),
            },
            _ => Err(format!(
                "`{{{inner}}}` is unknown; use {{slot}}, {{port}}, {{port+1}}, {{build}} or {{root}}"
            )),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Piece<'a> {
    Text(&'a str),
    Value(Placeholder),
}

/// Split a value into plain text and placeholders. Other braces, as in JSON,
/// stay as they are.
fn pieces(value: &str) -> Result<Vec<Piece<'_>>, String> {
    let mut pieces = Vec::new();
    let mut rest = value;
    let mut from = 0;
    while let Some(open) = rest[from..].find('{').map(|at| at + from) {
        let found = rest[open + 1..]
            .find('}')
            .and_then(|length| Some((length, Placeholder::parse(&rest[open + 1..][..length])?)));
        let Some((length, placeholder)) = found else {
            from = open + 1;
            continue;
        };
        pieces.push(Piece::Text(&rest[..open]));
        pieces.push(Piece::Value(placeholder?));
        rest = &rest[open + length + 2..];
        from = 0;
    }
    pieces.push(Piece::Text(rest));
    Ok(pieces)
}

/// These decide which program a command runs or what Bonsai itself does, so
/// approving a command would no longer say what it is.
fn is_reserved_name(name: &str) -> bool {
    matches!(
        name,
        "PATH" | "HOME" | "SHELL" | "IFS" | "ENV" | "BASH_ENV" | "SHELLOPTS" | "BASHOPTS"
    ) || ["LD_", "DYLD_", "GIT_", "BONSAI_", "BASH_FUNC_"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

fn check_env(name: &str, value: &str) -> Result<(), String> {
    let mut bytes = name.bytes();
    let valid = bytes
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
    if !valid {
        return Err(format!("env: `{name}` is not a variable name"));
    }
    if is_reserved_name(name) {
        return Err(format!("env: `{name}` cannot be set here"));
    }
    if value.contains('\0') {
        return Err(format!("env.{name}: the value holds a NUL character"));
    }
    pieces(value)
        .map(|_| ())
        .map_err(|error| format!("env.{name}: {error}"))
}

fn patterns(name: &str, commands: &[String]) -> Result<Vec<Pattern>, String> {
    if name.trim().is_empty() || commands.is_empty() {
        return Err(format!(
            "exclusive.{name}: name the resource and at least one command"
        ));
    }
    commands
        .iter()
        .map(|command| {
            Pattern::new(command.trim())
                .map_err(|error| format!("exclusive.{name}: `{command}`: {error}"))
        })
        .collect()
}

impl WorktreeConfig {
    /// The project's settings over the global ones: `setup` and `first_port`
    /// replace, `env` and `exclusive` go by name. `problem` carries over a
    /// section that could not be read.
    pub(super) fn merge(
        global: &WorktreeSection,
        project: &WorktreeSection,
        problem: Option<String>,
    ) -> Self {
        let layers = || [global, project].into_iter();
        let env: BTreeMap<String, String> = layers().flat_map(|layer| layer.env.clone()).collect();
        let commands: BTreeMap<String, Vec<String>> =
            layers().flat_map(|layer| layer.exclusive.clone()).collect();
        let setup = project.setup.clone().or_else(|| global.setup.clone());
        let checked = || -> Result<BTreeMap<String, Vec<Pattern>>, String> {
            for (name, value) in &env {
                check_env(name, value)?;
            }
            if setup
                .iter()
                .flatten()
                .any(|command| command.trim().is_empty())
            {
                return Err("setup: a command is empty".to_owned());
            }
            commands
                .iter()
                .map(|(name, commands)| Ok((name.clone(), patterns(name, commands)?)))
                .collect()
        };
        let (exclusive, invalid) = match checked() {
            Ok(exclusive) => (exclusive, None),
            Err(error) => (BTreeMap::new(), Some(error)),
        };
        Self {
            setup: setup.unwrap_or_default(),
            first_port: project.first_port.or(global.first_port),
            env,
            exclusive,
            problem: problem.or(invalid),
        }
    }

    /// Whether a checkout needs a build folder beside it.
    pub(crate) fn uses_build_folder(&self) -> bool {
        self.env.values().any(|value| {
            pieces(value).is_ok_and(|pieces| pieces.contains(&Piece::Value(Placeholder::Build)))
        })
    }

    /// The environment of every command in one checkout.
    ///
    /// # Errors
    ///
    /// Fails when the settings are invalid or its ports are out of range.
    pub(crate) fn environment(
        &self,
        place: CheckoutPlace<'_>,
    ) -> Result<BTreeMap<String, String>, String> {
        if let Some(problem) = &self.problem {
            return Err(problem.clone());
        }
        let first = u32::from(self.first_port.unwrap_or(DEFAULT_FIRST_PORT));
        let port = |offset: u32| {
            place
                .slot
                .saturating_sub(1)
                .checked_mul(PORTS_PER_CHECKOUT)
                .and_then(|skipped| first.checked_add(skipped)?.checked_add(offset))
                .filter(|port| *port <= u32::from(u16::MAX))
                .ok_or_else(|| {
                    format!(
                        "no ports are left above {first}; lower first_port or finish some worktrees"
                    )
                })
        };
        self.env
            .iter()
            .map(|(name, value)| {
                let mut filled = String::with_capacity(value.len());
                for piece in pieces(value)? {
                    match piece {
                        Piece::Text(text) => filled.push_str(text),
                        Piece::Value(Placeholder::Slot) => filled.push_str(&place.slot.to_string()),
                        Piece::Value(Placeholder::Port(offset)) => {
                            filled.push_str(&port(offset)?.to_string());
                        }
                        Piece::Value(Placeholder::Root) => {
                            filled.push_str(&place.root.to_string_lossy());
                        }
                        Piece::Value(Placeholder::Build) => {
                            filled.push_str(&place.build.to_string_lossy());
                        }
                    }
                }
                Ok((name.clone(), filled))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(text: &str) -> WorktreeConfig {
        let section: WorktreeSection = toml::from_str(text).unwrap();
        WorktreeConfig::merge(&WorktreeSection::default(), &section, None)
    }

    fn place(slot: u32) -> CheckoutPlace<'static> {
        CheckoutPlace {
            slot,
            root: Path::new("/work/tree"),
            build: Path::new("/work/tree.build"),
        }
    }

    #[test]
    fn every_checkout_gets_its_own_database_ports_and_build_folder() {
        let config = config(
            r#"
            first_port = 4100
            [env]
            COMPOSE_PROJECT_NAME = "shop-{slot}"
            DATABASE_URL = "postgres://localhost/shop_{slot}"
            PORT = "{port}"
            API_PORT = "{port+1}"
            CARGO_TARGET_DIR = "{build}/target"
            ROOT = "{root}"
            JSON = '{"slot": {slot}, "Name": {}}'
            "#,
        );
        assert!(config.uses_build_folder());
        let first = config.environment(place(1)).unwrap();
        let second = config.environment(place(2)).unwrap();
        assert_eq!(first["COMPOSE_PROJECT_NAME"], "shop-1");
        assert_eq!(second["DATABASE_URL"], "postgres://localhost/shop_2");
        assert_eq!((&*first["PORT"], &*first["API_PORT"]), ("4100", "4101"));
        assert_eq!((&*second["PORT"], &*second["API_PORT"]), ("4110", "4111"));
        assert_eq!(first["CARGO_TARGET_DIR"], "/work/tree.build/target");
        assert_eq!(first["ROOT"], "/work/tree");
        assert_eq!(first["JSON"], r#"{"slot": 1, "Name": {}}"#);
        assert!(config.environment(place(7000)).is_err());
    }

    #[test]
    fn a_mistake_is_never_filled_in_with_a_shared_value() {
        for (text, reason) in [
            ("env.DB = 'shop_{slto}'", "`{slto}` is unknown"),
            ("env.PORT = '{port+10}'", "out of range"),
            ("env.PORT = '{port+x}'", "out of range"),
            ("env.PATH = '/x'", "cannot be set"),
            ("env.LD_PRELOAD = '/x'", "cannot be set"),
            ("env.'A B' = 'x'", "not a variable name"),
            ("exclusive.phone = ['[']", "exclusive.phone"),
            ("exclusive.phone = []", "at least one command"),
            ("setup = [' ']", "a command is empty"),
        ] {
            let config = config(text);
            let problem = config.problem.clone().unwrap_or_default();
            assert!(problem.contains(reason), "{text}: {problem}");
            assert_eq!(config.environment(place(1)), Err(problem));
        }
        assert!(toml::from_str::<WorktreeSection>("setpu = []").is_err());
    }

    #[test]
    fn the_project_adds_to_the_global_settings_by_name() {
        let global = toml::from_str(
            "setup = ['a']\nfirst_port = 1\n[env]\nA = '1'\nB = '1'\n[exclusive]\nphone = ['x']",
        )
        .unwrap();
        let project = toml::from_str("setup = []\n[env]\nB = '2'").unwrap();
        let merged = WorktreeConfig::merge(&global, &project, None);
        assert!(merged.setup.is_empty());
        let env = merged.environment(place(1)).unwrap();
        assert_eq!((&*env["A"], &*env["B"]), ("1", "2"));
        assert!(merged.exclusive.contains_key("phone"));
    }
}
