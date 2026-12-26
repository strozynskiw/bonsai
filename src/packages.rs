//! The packages of a repository and how they depend on each other.
//!
//! Read from the manifests alone. No build tool runs, so looking at a project
//! that nobody trusted yet starts none of its code and needs no network.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Component, Path, PathBuf};

use toml::{Table, Value};

/// Larger workspaces are not mapped.
const MAX_PACKAGES: usize = 1_000;
/// The most folders a member pattern may match, packages or not.
const MAX_CANDIDATES: usize = 20_000;
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
/// The most packages that a text for a model names.
const MAX_NAMED: usize = 40;
const MANIFEST: &str = "Cargo.toml";
const DEPENDENCY_TABLES: &[&str] = &[
    "dependencies",
    "dev-dependencies",
    "dev_dependencies",
    "build-dependencies",
    "build_dependencies",
];
/// Files at the top that change how every package builds.
const SHARED_FILES: &[&str] = &[
    MANIFEST,
    "Cargo.lock",
    "rust-toolchain",
    "rust-toolchain.toml",
];

/// One package of a workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Package {
    pub(crate) name: String,
    /// Where it is, from the root and with `/`. Empty for the root itself.
    pub(crate) folder: String,
    /// The packages it uses, as positions in the map.
    uses: BTreeSet<usize>,
}

/// The packages of a Cargo workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PackageMap {
    root: PathBuf,
    /// Sorted by folder.
    packages: Vec<Package>,
}

/// What a change to some files reaches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Affected<'a> {
    /// A file that every package builds with changed.
    Everything { because: String },
    Packages {
        /// The packages the files belong to.
        changed: Vec<&'a Package>,
        /// Those that use a changed package, directly or through others.
        dependents: Vec<&'a Package>,
        /// Files that belong to no package.
        outside: Vec<String>,
    },
}

impl PackageMap {
    /// The workspace whose top is `root`.
    ///
    /// `None` without a workspace of at least two packages, and when a part of
    /// it cannot be read: a map with holes would call a package unaffected
    /// that is not.
    pub(crate) fn read(root: &Path) -> Option<Self> {
        let root = root.canonicalize().ok()?;
        let top = manifest(&root)?;
        let workspace = top.get("workspace")?.as_table()?;
        let excluded = strings(workspace.get("exclude"))?;
        let mut found: BTreeMap<String, Table> = BTreeMap::new();
        let mut open: VecDeque<String> = members(&root, &strings(workspace.get("members"))?)?
            .into_iter()
            .filter(|folder| !is_excluded(folder, &excluded))
            .collect();
        if top.contains_key("package") {
            open.push_back(String::new());
        }
        let shared = Shared::new(&top, workspace);
        while let Some(folder) = open.pop_front() {
            if found.contains_key(&folder) {
                continue;
            }
            if found.len() == MAX_PACKAGES {
                return None;
            }
            let own = manifest(&root.join(&folder))?;
            // A package in the workspace's folder belongs to it as soon as
            // another one uses it, listed or not.
            open.extend(
                shared
                    .used_folders(&folder, &own)
                    .into_iter()
                    .filter(|used| !is_excluded(used, &excluded) && is_inside(&root, used)),
            );
            found.insert(folder, own);
        }
        if found.len() < 2 {
            return None;
        }
        let position: BTreeMap<&str, usize> = found
            .keys()
            .enumerate()
            .map(|(index, folder)| (folder.as_str(), index))
            .collect();
        let packages = found
            .iter()
            .map(|(folder, own)| {
                Some(Package {
                    name: package_name(own)?,
                    folder: folder.clone(),
                    uses: shared
                        .used_folders(folder, own)
                        .iter()
                        .filter_map(|used| position.get(used.as_str()).copied())
                        .collect(),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self { root, packages })
    }

    /// [`Self::read`] without blocking the caller's thread.
    pub(crate) async fn load(root: &Path) -> Option<Self> {
        let root = root.to_owned();
        tokio::task::spawn_blocking(move || Self::read(&root))
            .await
            .ok()?
    }

    #[cfg(test)]
    fn packages(&self) -> &[Package] {
        &self.packages
    }

    /// The packages `package` uses directly.
    fn used_by<'a>(&'a self, package: &'a Package) -> impl Iterator<Item = &'a Package> {
        package
            .uses
            .iter()
            .filter_map(|index| self.packages.get(*index))
    }

    /// What a change to `paths` reaches. Paths are relative to the root, and
    /// may be folders or patterns such as `crates/api/**`.
    pub(crate) fn affected<'a>(&'a self, paths: &[String]) -> Affected<'a> {
        let mut changed = BTreeSet::new();
        let mut outside = Vec::new();
        for path in paths {
            let Some(plain) = plain_path(path) else {
                outside.push(path.clone());
                continue;
            };
            if SHARED_FILES.contains(&plain.as_str()) || is_under(&plain, ".cargo") {
                return Affected::Everything { because: plain };
            }
            // A folder above packages holds all of them.
            let below = self.packages.iter().enumerate().filter(|(_, package)| {
                !package.folder.is_empty() && is_under(&package.folder, &plain)
            });
            let count = changed.len();
            changed.extend(below.map(|(index, _)| index));
            match self.owner(&plain) {
                Some(index) => {
                    changed.insert(index);
                }
                None if changed.len() == count => outside.push(path.clone()),
                None => {}
            }
        }
        let mut reached = changed.clone();
        let mut open: VecDeque<usize> = changed.iter().copied().collect();
        while let Some(used) = open.pop_front() {
            for (index, package) in self.packages.iter().enumerate() {
                if package.uses.contains(&used) && reached.insert(index) {
                    open.push_back(index);
                }
            }
        }
        let named = |indexes: Vec<usize>| {
            indexes
                .into_iter()
                .filter_map(|index| self.packages.get(index))
                .collect()
        };
        Affected::Packages {
            dependents: named(reached.difference(&changed).copied().collect()),
            changed: named(changed.into_iter().collect()),
            outside,
        }
    }

    /// One line for each package, for a model that divides or places work.
    pub(crate) fn overview(&self) -> Vec<String> {
        let mut lines: Vec<String> = self
            .packages
            .iter()
            .take(MAX_NAMED)
            .map(|package| {
                let folder = match package.folder.as_str() {
                    "" => ".",
                    folder => folder,
                };
                let used: Vec<&str> = self
                    .used_by(package)
                    .map(|used| used.name.as_str())
                    .collect();
                let used = match used.as_slice() {
                    [] => String::new(),
                    used => format!(", uses {}", used.join(", ")),
                };
                format!("{} ({folder}){used}", package.name)
            })
            .collect();
        if let Some(more) = self
            .packages
            .len()
            .checked_sub(MAX_NAMED)
            .filter(|more| *more > 0)
        {
            lines.push(format!("and {more} more"));
        }
        lines
    }

    /// Which packages a change to `files` reaches and the test command that
    /// covers them, for the agent that makes the change.
    ///
    /// `None` when the packages do not say it all: every package is affected,
    /// or a file outside them that may matter to a check.
    pub(crate) fn check_advice(&self, files: &[String]) -> Option<String> {
        let Affected::Packages {
            changed,
            dependents,
            outside,
        } = self.affected(files)
        else {
            return None;
        };
        let count = changed.len() + dependents.len();
        if changed.is_empty()
            || count == self.packages.len()
            || count > MAX_NAMED
            || outside
                .iter()
                .any(|path| crate::agent::is_potential_verification_input(path))
        {
            return None;
        }
        let (changed, dependents) = (names(&changed), names(&dependents));
        let locked = if self.root.join("Cargo.lock").is_file() {
            " --locked"
        } else {
            ""
        };
        let command: String = changed
            .iter()
            .chain(&dependents)
            .map(|name| format!(" -p {name}"))
            .collect();
        let users = if dependents.is_empty() {
            "No other package uses that.".to_owned()
        } else {
            format!("Used by: {}.", dependents.join(", "))
        };
        Some(format!(
            "These files belong to: {}. {users} While you work, check only these packages: \
             `cargo test{locked}{command}`.",
            changed.join(", ")
        ))
    }

    /// The package that `path` belongs to: the one with the closest folder.
    fn owner(&self, path: &str) -> Option<usize> {
        let (index, package) = self
            .packages
            .iter()
            .enumerate()
            .filter(|(_, package)| is_under(path, &package.folder))
            .max_by_key(|(_, package)| package.folder.len())?;
        // A folder with a manifest of its own that is not in the map is a
        // project of its own, such as an excluded one.
        let mut folder = Path::new(path);
        loop {
            if folder == Path::new(&package.folder) {
                return Some(index);
            }
            if self.root.join(folder).join(MANIFEST).is_file() {
                return None;
            }
            folder = folder.parent()?;
        }
    }
}

fn names<'a>(packages: &[&'a Package]) -> Vec<&'a str> {
    packages
        .iter()
        .map(|package| package.name.as_str())
        .collect()
}

/// What the top manifest gives to every package.
struct Shared {
    /// The folders of `[workspace.dependencies]`, by the name used for them.
    dependencies: BTreeMap<String, String>,
    /// The folders that `[patch]` puts in place of a registry package.
    patches: BTreeMap<String, String>,
}

impl Shared {
    fn new(top: &Table, workspace: &Table) -> Self {
        let folders = |table: &Table| -> BTreeMap<String, String> {
            table
                .iter()
                .filter_map(|(name, wanted)| Some((name.clone(), path_of(wanted, "")?)))
                .collect()
        };
        let patches = top
            .get("patch")
            .and_then(Value::as_table)
            .into_iter()
            .flat_map(|sources| sources.values())
            .filter_map(Value::as_table)
            .flat_map(folders)
            .collect();
        Self {
            dependencies: workspace
                .get("dependencies")
                .and_then(Value::as_table)
                .map(folders)
                .unwrap_or_default(),
            patches,
        }
    }

    /// The folders of the packages that the manifest `own` in `folder` uses.
    fn used_folders(&self, folder: &str, own: &Table) -> BTreeSet<String> {
        let for_targets = own
            .get("target")
            .and_then(Value::as_table)
            .into_iter()
            .flat_map(|targets| targets.values())
            .filter_map(Value::as_table);
        std::iter::once(own)
            .chain(for_targets)
            .flat_map(|table| DEPENDENCY_TABLES.iter().filter_map(|name| table.get(*name)))
            .filter_map(Value::as_table)
            .flatten()
            .filter_map(|(name, wanted)| {
                let inherited = wanted.get("workspace").and_then(Value::as_bool) == Some(true);
                if inherited {
                    return self
                        .dependencies
                        .get(name)
                        .or_else(|| self.patches.get(name))
                        .cloned();
                }
                let published = wanted.get("package").and_then(Value::as_str);
                path_of(wanted, folder)
                    .or_else(|| self.patches.get(published.unwrap_or(name)).cloned())
            })
            .collect()
    }
}

/// The folder a dependency's `path` names, from the root.
fn path_of(wanted: &Value, folder: &str) -> Option<String> {
    plain_path(&format!(
        "{folder}/{}",
        wanted.get("path").and_then(Value::as_str)?
    ))
}

fn manifest(folder: &Path) -> Option<Table> {
    let path = folder.join(MANIFEST);
    let metadata = std::fs::metadata(&path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_MANIFEST_BYTES {
        return None;
    }
    toml::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// The package's name. It goes into commands, so only what Cargo accepts.
fn package_name(manifest: &Table) -> Option<String> {
    let name = manifest.get("package")?.get("name")?.as_str()?;
    let accepted = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_');
    (!name.is_empty() && !name.starts_with('-') && name.chars().all(accepted))
        .then(|| name.to_owned())
}

/// The list of strings in `value`: empty without one, `None` for anything else.
fn strings(value: Option<&Value>) -> Option<Vec<String>> {
    let Some(value) = value else {
        return Some(Vec::new());
    };
    value
        .as_array()?
        .iter()
        .map(|item| item.as_str().map(str::to_owned))
        .collect()
}

/// The folders that the member patterns name.
fn members(root: &Path, patterns: &[String]) -> Option<Vec<String>> {
    let mut folders = Vec::new();
    let mut candidates = 0;
    for pattern in patterns {
        if !pattern.contains(['*', '?', '[']) {
            let folder = plain_path(pattern)?;
            if !is_inside(root, &folder) {
                return None;
            }
            folders.push(folder);
            continue;
        }
        plain_path(pattern)?;
        let full = format!(
            "{}/{pattern}",
            glob::Pattern::escape(&root.to_string_lossy())
        );
        for found in glob::glob(&full).ok()? {
            candidates += 1;
            if candidates > MAX_CANDIDATES {
                return None;
            }
            let found = found.ok()?;
            // Cargo skips files here. A folder without a manifest makes it
            // stop, so no check can pass while the map lacks one.
            if !found.join(MANIFEST).is_file() {
                continue;
            }
            let folder = plain_path(&found.strip_prefix(root).ok()?.to_string_lossy())?;
            if !is_inside(root, &folder) {
                return None;
            }
            folders.push(folder);
        }
    }
    Some(folders)
}

fn is_excluded(folder: &str, excluded: &[String]) -> bool {
    excluded
        .iter()
        .filter_map(|path| plain_path(path))
        .any(|path| !path.is_empty() && is_under(folder, &path))
}

/// Whether `folder` is still in the project with its links followed.
fn is_inside(root: &Path, folder: &str) -> bool {
    root.join(folder)
        .canonicalize()
        .is_ok_and(|path| path.starts_with(root))
}

fn is_under(path: &str, folder: &str) -> bool {
    Path::new(path).starts_with(folder)
}

/// `path` from the root with `/`, without `.`, `..` and trailing wildcards.
/// `None` when it leads out of the root.
fn plain_path(path: &str) -> Option<String> {
    let path = path.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for part in Path::new(path.trim_start_matches('/')).components() {
        match part {
            Component::Normal(part) => parts.push(part.to_str()?),
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop()?;
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    let fixed = parts
        .iter()
        .position(|part| part.contains(['*', '?', '[']))
        .unwrap_or(parts.len());
    Some(parts[..fixed].join("/"))
}

#[cfg(test)]
pub(crate) mod test_utils {
    pub(crate) fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        for (path, content) in files {
            let path = root.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        root
    }

    pub(crate) fn package(name: &str, rest: &str) -> String {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n{rest}")
    }

    /// `web` and `cli` use `api`, which uses `core`. `docs-tool` stands alone.
    pub(crate) fn shop() -> tempfile::TempDir {
        project(&[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"crates/*\", \"cli\"]\nexclude = [\"crates/old\"]\n\
                 [workspace.dependencies]\nshop-core = { path = \"crates/core\" }\nserde = \"1\"\n",
            ),
            ("crates/core/Cargo.toml", &package("shop-core", "")),
            (
                "crates/api/Cargo.toml",
                &package(
                    "shop-api",
                    "[dependencies]\nshop-core.workspace = true\nserde.workspace = true\n",
                ),
            ),
            (
                "crates/web/Cargo.toml",
                &package(
                    "shop-web",
                    "[target.'cfg(unix)'.dependencies]\napi = { package = \"shop-api\", path = \"../api\" }\n",
                ),
            ),
            ("crates/docs-tool/Cargo.toml", &package("docs-tool", "")),
            ("crates/old/Cargo.toml", &package("old", "")),
            ("crates/README.md", "no package"),
            (
                "cli/Cargo.toml",
                &package(
                    "shop-cli",
                    "[dev-dependencies]\nshop-api = { path = \"../crates/api\" }\n",
                ),
            ),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::test_utils::{package, project, shop};
    use super::*;

    fn owned(packages: &[&Package]) -> Vec<String> {
        names(packages).into_iter().map(str::to_owned).collect()
    }

    fn reach(map: &PackageMap, paths: &[&str]) -> (Vec<String>, Vec<String>, Vec<String>) {
        let paths: Vec<String> = paths.iter().map(|path| (*path).to_owned()).collect();
        match map.affected(&paths) {
            Affected::Everything { because } => panic!("everything, because of {because}"),
            Affected::Packages {
                changed,
                dependents,
                outside,
            } => (owned(&changed), owned(&dependents), outside),
        }
    }

    #[test]
    fn a_workspace_lists_its_packages_and_what_they_use() {
        let root = shop();
        let map = PackageMap::read(root.path()).unwrap();
        let listed: Vec<(&str, &str, Vec<&str>)> = map
            .packages()
            .iter()
            .map(|package| {
                (
                    package.name.as_str(),
                    package.folder.as_str(),
                    map.used_by(package)
                        .map(|used| used.name.as_str())
                        .collect(),
                )
            })
            .collect();
        assert_eq!(
            listed,
            [
                ("shop-cli", "cli", vec!["shop-api"]),
                ("shop-api", "crates/api", vec!["shop-core"]),
                ("shop-core", "crates/core", vec![]),
                ("docs-tool", "crates/docs-tool", vec![]),
                ("shop-web", "crates/web", vec!["shop-api"]),
            ]
        );
    }

    #[test]
    fn the_map_agrees_with_cargo() {
        let root = shop();
        let map = PackageMap::read(root.path()).unwrap();
        for package in map.packages() {
            let source = root.path().join(&package.folder).join("src");
            std::fs::create_dir_all(&source).unwrap();
            std::fs::write(source.join("lib.rs"), "").unwrap();
        }
        let output = std::process::Command::new(env!("CARGO"))
            .args(["metadata", "--no-deps", "--offline", "--format-version=1"])
            .current_dir(root.path())
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let cargo: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        // Every package with the workspace's packages it names, by name.
        let mut theirs: Vec<(String, BTreeSet<String>)> = cargo["packages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|package| {
                let used = package["dependencies"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|used| used["path"].is_string())
                    .map(|used| used["name"].as_str().unwrap().to_owned())
                    .collect();
                (package["name"].as_str().unwrap().to_owned(), used)
            })
            .collect();
        let mut ours: Vec<(String, BTreeSet<String>)> = map
            .packages()
            .iter()
            .map(|package| {
                let used = map.used_by(package).map(|used| used.name.clone()).collect();
                (package.name.clone(), used)
            })
            .collect();
        theirs.sort();
        ours.sort();
        assert_eq!(ours, theirs);
    }

    #[test]
    fn a_change_reaches_every_package_that_builds_on_it() {
        let root = shop();
        let map = PackageMap::read(root.path()).unwrap();
        let none: Vec<String> = Vec::new();
        assert_eq!(
            reach(&map, &["crates/core/src/lib.rs"]),
            (
                vec!["shop-core".to_owned()],
                vec!["shop-cli".into(), "shop-api".into(), "shop-web".into()],
                none.clone()
            )
        );
        assert_eq!(
            reach(&map, &["crates/web/**", "./cli/src/main.rs"]),
            (
                vec!["shop-cli".to_owned(), "shop-web".into()],
                none.clone(),
                none.clone()
            )
        );
        // A folder above packages means all of them.
        let (changed, dependents, outside) = reach(&map, &["crates/"]);
        assert_eq!(
            (changed.len(), dependents, outside),
            (4, vec!["shop-cli".to_owned()], none)
        );
        // Neither prose nor an excluded project belongs to a package.
        assert_eq!(
            reach(&map, &["README.md", "crates/old/src/lib.rs", "../else.rs"]).2,
            ["README.md", "crates/old/src/lib.rs", "../else.rs"]
        );
    }

    #[test]
    fn files_that_every_package_builds_with_reach_everything() {
        let root = shop();
        let map = PackageMap::read(root.path()).unwrap();
        for path in ["Cargo.toml", "./Cargo.lock", ".cargo/config.toml"] {
            let affected = map.affected(&["cli/src/main.rs".into(), path.into()]);
            assert!(
                matches!(&affected, Affected::Everything { because } if path.ends_with(because.as_str())),
                "{path}: {affected:?}"
            );
        }
        // A package's own manifest is its own business.
        assert_eq!(reach(&map, &["cli/Cargo.toml"]).0, ["shop-cli"]);
    }

    #[test]
    fn a_package_at_the_top_owns_what_no_other_does() {
        let root = project(&[
            (
                "Cargo.toml",
                &package(
                    "app",
                    "[dependencies]\nhelper = { path = \"helper\" }\n[workspace]\n",
                ),
            ),
            ("helper/Cargo.toml", &package("helper", "")),
            ("desktop/Cargo.toml", "[workspace]\n"),
        ]);
        // `helper` is a member because `app` uses it.
        let map = PackageMap::read(root.path()).unwrap();
        assert_eq!(reach(&map, &["src/main.rs"]).0, ["app"]);
        let (changed, dependents, _) = reach(&map, &["helper/src/lib.rs"]);
        assert_eq!(
            (changed, dependents),
            (vec!["helper".into()], vec!["app".into()])
        );
        // `desktop` is a workspace of its own.
        assert_eq!(
            reach(&map, &["desktop/src/main.rs"]).2,
            ["desktop/src/main.rs"]
        );
    }

    #[test]
    fn advice_names_the_packages_a_change_reaches_and_their_check() {
        let root = shop();
        let map = PackageMap::read(root.path()).unwrap();
        let advice = |files: &[&str]| {
            map.check_advice(
                &files
                    .iter()
                    .map(|file| (*file).to_owned())
                    .collect::<Vec<_>>(),
            )
        };
        assert_eq!(
            advice(&["crates/web/src/lib.rs", "docs/web.md"]).unwrap(),
            "These files belong to: shop-web. No other package uses that. While you work, check \
             only these packages: `cargo test -p shop-web`."
        );
        std::fs::write(root.path().join("Cargo.lock"), "").unwrap();
        assert_eq!(
            advice(&["crates/api/**"]).unwrap(),
            "These files belong to: shop-api. Used by: shop-cli, shop-web. While you work, check \
             only these packages: `cargo test --locked -p shop-api -p shop-cli -p shop-web`."
        );
        // Nothing is left out, or a script may matter to any package.
        assert_eq!(advice(&["crates", "cli"]), None);
        assert_eq!(advice(&["Cargo.toml"]), None);
        assert_eq!(advice(&["cli/src/main.rs", "scripts/seed.py"]), None);
        assert_eq!(advice(&["docs/web.md"]), None);
        assert_eq!(
            map.overview()[..3],
            [
                "shop-cli (cli), uses shop-api",
                "shop-api (crates/api), uses shop-core",
                "shop-core (crates/core)",
            ]
        );
    }

    #[test]
    fn a_patched_package_counts_as_used() {
        let root = project(&[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"a\", \"b\"]\n[patch.crates-io]\nb = { path = \"b\" }\n",
            ),
            ("a/Cargo.toml", &package("a", "[dependencies]\nb = \"1\"\n")),
            ("b/Cargo.toml", &package("b", "")),
        ]);
        let map = PackageMap::read(root.path()).unwrap();
        assert_eq!(reach(&map, &["b/src/lib.rs"]).1, ["a"]);
    }

    #[test]
    fn a_workspace_that_cannot_be_read_in_full_has_no_map() {
        let member = |own: &str| {
            let root = project(&[
                ("Cargo.toml", "[workspace]\nmembers = [\"a\", \"b\"]\n"),
                ("a/Cargo.toml", &package("a", "")),
                ("b/Cargo.toml", own),
            ]);
            PackageMap::read(root.path())
        };
        assert!(member(&package("b", "")).is_some());
        assert_eq!(member("[package\n"), None);
        assert_eq!(member(&package("b; rm -rf ~", "")), None);
        assert_eq!(member(&package("--config=x", "")), None);
        // One package, or none, leaves nothing to choose from.
        let single = project(&[("Cargo.toml", &package("only", ""))]);
        assert_eq!(PackageMap::read(single.path()), None);
        let missing = project(&[(
            "Cargo.toml",
            "[workspace]\nmembers = [\"gone\", \"../up\"]\n",
        )]);
        assert_eq!(PackageMap::read(missing.path()), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_member_behind_a_link_out_of_the_project_is_not_read() {
        let elsewhere = project(&[("Cargo.toml", &package("secret", ""))]);
        let root = project(&[
            ("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n"),
            ("crates/a/Cargo.toml", &package("a", "")),
            ("crates/b/Cargo.toml", &package("b", "")),
        ]);
        std::os::unix::fs::symlink(elsewhere.path(), root.path().join("crates/link")).unwrap();
        assert_eq!(PackageMap::read(root.path()), None);
    }
}
