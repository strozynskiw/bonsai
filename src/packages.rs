//! The packages of a repository and how they depend on each other.
//!
//! Read from the manifests alone. No build tool runs, so looking at a project
//! that nobody trusted yet starts none of its code and needs no network.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Component, Path, PathBuf};

use toml::{Table, Value};

mod scope;
pub(crate) use scope::{PackageBatch, PackageScope};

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
        Self::read_workspace(root).filter(|map| map.len() >= 2)
    }

    fn read_workspace(root: &Path) -> Option<Self> {
        let root = root.canonicalize().ok()?;
        let top = manifest(&root)?;
        let workspace = top.get("workspace")?.as_table()?;
        let excluded = strings(workspace.get("exclude"))?;
        let mut found: BTreeMap<String, Table> = BTreeMap::new();
        let mut open: VecDeque<String> =
            members(&root, &strings(workspace.get("members"))?, &excluded)?.into();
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
        let names: BTreeSet<_> = packages.iter().map(|package| &package.name).collect();
        (names.len() == packages.len()).then_some(Self { root, packages })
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
            let mut below = self
                .packages
                .iter()
                .enumerate()
                .filter(|(_, package)| {
                    !package.folder.is_empty() && is_under(&package.folder, &plain)
                })
                .peekable();
            let has_packages = below.peek().is_some();
            changed.extend(below.map(|(index, _)| index));
            match self.owner(&plain) {
                Some(index) => {
                    changed.insert(index);
                }
                None if !has_packages => outside.push(path.clone()),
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

    pub(crate) fn len(&self) -> usize {
        self.packages.len()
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

/// What the top manifest gives to every package.
struct Shared {
    /// The folders of `[workspace.dependencies]`, by the name used for them.
    dependencies: BTreeMap<String, String>,
    /// The folders that `[patch]` puts in place of a registry package.
    patches: BTreeMap<String, String>,
}

impl Shared {
    fn new(top: &Table, workspace: &Table) -> Self {
        let patches = top
            .get("patch")
            .and_then(Value::as_table)
            .into_iter()
            .flat_map(|sources| sources.values())
            .filter_map(Value::as_table)
            .flatten()
            .filter_map(|(alias, wanted)| {
                let name = wanted
                    .get("package")
                    .and_then(Value::as_str)
                    .unwrap_or(alias);
                Some((name.to_owned(), path_of(wanted, "")?))
            })
            .collect::<BTreeMap<_, _>>();
        Self {
            dependencies: workspace
                .get("dependencies")
                .and_then(Value::as_table)
                .into_iter()
                .flatten()
                .filter_map(|(alias, wanted)| {
                    let name = wanted
                        .get("package")
                        .and_then(Value::as_str)
                        .unwrap_or(alias);
                    let folder = path_of(wanted, "").or_else(|| patches.get(name).cloned())?;
                    Some((alias.clone(), folder))
                })
                .collect(),
            patches,
        }
    }

    /// The folders of the packages that the manifest `own` in `folder` uses.
    fn used_folders(&self, folder: &str, own: &Table) -> BTreeSet<String> {
        dependencies(own)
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

fn dependencies(own: &Table) -> impl Iterator<Item = (&String, &Value)> {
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
}

/// The folder a dependency's `path` names, from the root.
fn path_of(wanted: &Value, folder: &str) -> Option<String> {
    let path = wanted.get("path").and_then(Value::as_str)?;
    if Path::new(path).is_absolute() || path.contains(['*', '?', '[', '\\']) {
        return None;
    }
    plain_path(&format!("{folder}/{path}"))
}

fn manifest(folder: &Path) -> Option<Table> {
    let path = folder.join(MANIFEST);
    let metadata = std::fs::symlink_metadata(&path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_MANIFEST_BYTES {
        return None;
    }
    toml::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// The library that `file` belongs to, when programs outside `root` may use
/// it: a Cargo package or an npm one that is not marked as private.
pub(crate) fn published_library(root: &Path, file: &str) -> Option<String> {
    let rust = file.ends_with(".rs");
    let marker = if rust { MANIFEST } else { "package.json" };
    let folder = Path::new(file)
        .ancestors()
        .skip(1)
        .find(|folder| root.join(folder).join(marker).is_file())?;
    let place = Path::new(file).strip_prefix(folder).ok()?;
    if rust {
        let program = place == Path::new("src/main.rs") || place.starts_with("src/bin");
        if program || !place.starts_with("src") {
            return None;
        }
        let own = manifest(&root.join(folder))?;
        let library = own.contains_key("lib") || root.join(folder).join("src/lib.rs").is_file();
        return (library && is_published(root, &own))
            .then(|| package_name(&own))
            .flatten();
    }
    let path = root.join(folder).join(marker);
    if std::fs::metadata(&path).ok()?.len() > MAX_MANIFEST_BYTES {
        return None;
    }
    let own: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    if own["private"] == true {
        return None;
    }
    Some(own["name"].as_str()?.to_owned())
}

fn is_published(root: &Path, own: &Table) -> bool {
    let wanted = own
        .get("package")
        .and_then(|package| package.get("publish"));
    let inherited = wanted
        .and_then(|publish| publish.get("workspace"))
        .is_some();
    let top = inherited.then(|| manifest(root)).flatten();
    let publish = if inherited {
        top.as_ref()
            .and_then(|top| top.get("workspace")?.get("package")?.get("publish"))
    } else {
        wanted
    };
    match publish {
        Some(Value::Boolean(publish)) => *publish,
        Some(Value::Array(registries)) => !registries.is_empty(),
        _ => true,
    }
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
fn members(root: &Path, patterns: &[String], excluded: &[String]) -> Option<Vec<String>> {
    let mut folders = Vec::new();
    let mut candidates = 0;
    for pattern in patterns {
        if Path::new(pattern).is_absolute() || pattern.contains('\\') {
            return None;
        }
        // Cargo honors literal members even when an exclusion also matches.
        if !pattern.contains(['*', '?', '[']) {
            let folder = plain_path(pattern)?;
            if !is_inside(root, &folder) {
                return None;
            }
            folders.push(folder);
            continue;
        }
        plain_path(pattern)?;
        let base = searchable(root);
        let full = format!(
            "{}/{pattern}",
            glob::Pattern::escape(&base.to_string_lossy())
        );
        let before = candidates;
        for found in glob::glob(&full).ok()? {
            candidates += 1;
            if candidates > MAX_CANDIDATES {
                return None;
            }
            let found = found.ok()?;
            // Cargo skips files. Keep every folder here so that, once
            // exclusions have been applied, a missing manifest makes the
            // map fail rather than silently dropping a workspace member.
            let folder = found.strip_prefix(&base).ok()?.to_str()?;
            let folder = if cfg!(windows) {
                folder.replace('\\', "/")
            } else {
                folder.to_owned()
            };
            if is_excluded(&folder, excluded) {
                continue;
            }
            let metadata = found.symlink_metadata().ok()?;
            if !metadata.is_dir() && !metadata.is_symlink() {
                continue;
            }
            if folder.contains(['*', '?', '[', '\\']) || !is_inside(root, &folder) {
                return None;
            }
            folders.push(folder);
        }
        // An unmatched glob makes Cargo look for a manifest at the
        // literal path. It must not silently disappear from the map.
        if candidates == before {
            return None;
        }
    }
    Some(folders)
}

/// `root` in a form that patterns can search. Windows spells a resolved path
/// `\\?\C:\shop`, and nothing matches below such a prefix.
fn searchable(root: &Path) -> PathBuf {
    match root.to_str().and_then(|path| path.strip_prefix(r"\\?\")) {
        Some(plain) if cfg!(windows) && plain.as_bytes().get(1) == Some(&b':') => plain.into(),
        _ => root.to_owned(),
    }
}

fn is_excluded(folder: &str, excluded: &[String]) -> bool {
    // Exclusions are literal prefixes. Path comparison ignores redundant
    // separators and dot components, but preserves parent components.
    let folder = Path::new(".").join(folder);
    excluded
        .iter()
        .any(|path| folder.starts_with(Path::new(".").join(path)))
}

/// Whether `folder` is still in the project with its links followed.
fn is_inside(root: &Path, folder: &str) -> bool {
    let candidate = root.join(folder);
    candidate.canonicalize().is_ok_and(|path| path == candidate)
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
        write(root.path(), files);
        root
    }

    fn write(root: &std::path::Path, files: &[(&str, &str)]) {
        for (path, content) in files {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
    }

    pub(crate) fn package(name: &str, rest: &str) -> String {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n{rest}")
    }

    /// `web` and `cli` use `api`, which uses `core`. `docs-tool` stands alone.
    pub(crate) fn shop() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        write_shop(root.path());
        root
    }

    /// [`shop`] in a folder that is already there.
    pub(crate) fn write_shop(root: &std::path::Path) {
        write(
            root,
            &[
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
            ],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::test_utils::{package, project, shop};
    use super::*;

    fn owned(packages: &[&Package]) -> Vec<String> {
        packages
            .iter()
            .map(|package| package.name.clone())
            .collect()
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
    fn only_what_other_programs_can_use_is_a_published_library() {
        let root = project(&[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"*\"]\n[workspace.package]\npublish = false\n",
            ),
            ("open/Cargo.toml", &package("open", "")),
            ("open/src/lib.rs", ""),
            ("closed/Cargo.toml", &package("closed", "publish = false\n")),
            ("closed/src/lib.rs", ""),
            (
                "own/Cargo.toml",
                &package("own", "publish = [\"company\"]\n"),
            ),
            ("own/src/lib.rs", ""),
            (
                "same/Cargo.toml",
                &package("same", "publish.workspace = true\n"),
            ),
            ("same/src/lib.rs", ""),
            ("tool/Cargo.toml", &package("tool", "")),
            ("tool/src/main.rs", ""),
            ("ui/package.json", "{\"name\": \"@shop/ui\"}"),
            ("app/package.json", "{\"name\": \"app\", \"private\": true}"),
        ]);
        for (file, library) in [
            ("open/src/deep/price.rs", Some("open")),
            ("open/src/main.rs", None),
            ("open/src/bin/tool.rs", None),
            ("open/tests/price.rs", None),
            ("closed/src/lib.rs", None),
            ("own/src/lib.rs", Some("own")),
            ("same/src/lib.rs", None),
            ("tool/src/price.rs", None),
            ("ui/src/button.ts", Some("@shop/ui")),
            ("app/src/button.ts", None),
            ("loose.ts", None),
        ] {
            let found = published_library(root.path(), file);
            assert_eq!(found.as_deref(), library, "{file}");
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
    fn the_overview_says_where_each_package_is_and_what_it_uses() {
        let root = shop();
        assert_eq!(
            PackageMap::read(root.path()).unwrap().overview(),
            [
                "shop-cli (cli), uses shop-api",
                "shop-api (crates/api), uses shop-core",
                "shop-core (crates/core)",
                "docs-tool (crates/docs-tool)",
                "shop-web (crates/web), uses shop-api",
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
    fn package_batch_tracks_renamed_workspace_dependencies_and_patches() {
        let root = project(&[
            (
                "Cargo.toml",
                "[workspace]\nmembers = ['a','b']\n[workspace.dependencies]\nimported = {package = 'b', version = '1'}\n[patch.crates-io]\nlocal = { package = 'b', path = 'b' }\n",
            ),
            (
                "a/Cargo.toml",
                &package("a", "[dependencies]\nimported.workspace = true\n"),
            ),
            ("b/Cargo.toml", &package("b", "")),
        ]);
        let map = PackageMap::read(root.path()).unwrap();
        assert_eq!(reach(&map, &["b/src/lib.rs"]).1, ["a"]);
    }

    #[cfg(unix)]
    #[test]
    fn package_batch_never_follows_a_symlinked_manifest() {
        let other = project(&[("Cargo.toml", &package("b", ""))]);
        let root = project(&[
            ("Cargo.toml", "[workspace]\nmembers = ['a','b']\n"),
            ("a/Cargo.toml", &package("a", "")),
            ("b/src/lib.rs", ""),
        ]);
        std::os::unix::fs::symlink(
            other.path().join("Cargo.toml"),
            root.path().join("b/Cargo.toml"),
        )
        .unwrap();
        assert_eq!(PackageMap::read(root.path()), None);
    }

    #[test]
    fn package_batch_requires_each_member_glob_to_resolve() {
        let root = project(&[
            (
                "Cargo.toml",
                "[workspace]\nmembers = ['app', 'api', 'missing/*']\n",
            ),
            ("app/Cargo.toml", &package("app", "")),
            ("api/Cargo.toml", &package("api", "")),
        ]);
        assert_eq!(PackageMap::read(root.path()), None);
    }

    #[test]
    fn package_batch_distinguishes_literal_members_from_globs_when_excluding_folders() {
        for (members, exclude, count) in [
            ("crates/api", "crates/api", 2),
            ("crates/*", "crates/api", 1),
            ("crates/*", "./crates/api/", 1),
            ("crates/*", "crates/old/../api", 2),
            ("crates/*", "crates/a?i", 2),
        ] {
            let root = project(&[
                (
                    "Cargo.toml",
                    &format!(
                        "[workspace]\nmembers = ['app', '{members}']\nexclude = ['{exclude}']\n"
                    ),
                ),
                ("app/Cargo.toml", &package("app", "")),
                ("crates/api/Cargo.toml", &package("api", "")),
            ]);
            assert_eq!(
                PackageMap::read_workspace(root.path()).unwrap().len(),
                count,
                "{members} {exclude}"
            );
        }
    }

    #[tokio::test]
    async fn package_batch_rejects_an_unmapped_nested_manifest_in_the_checkout() {
        let root = shop();
        let selected = BTreeMap::from([(
            "one".to_owned(),
            Some(vec!["crates/api/src/lib.rs".to_owned()]),
        )]);
        let batch = PackageBatch::load(root.path(), selected).await.unwrap();
        let scope = batch.combined.unwrap();
        let folder = root.path().join("crates/api/private");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(MANIFEST), package("private", "")).unwrap();
        let error = scope.validate_checkout(root.path()).await.unwrap_err();
        assert!(format!("{error:#}").contains("nested"), "{error:#}");
    }

    #[test]
    fn package_batch_exclude_does_not_remove_the_prefix_of_a_pattern() {
        // Cargo matches workspace.exclude as paths. It expands globs only
        // in members. A wildcard exclusion must not hide all of crates/.
        let root = project(&[
            (
                "Cargo.toml",
                "[workspace]\nmembers = ['crates/*']\nexclude = ['crates/o*']\n",
            ),
            ("crates/api/Cargo.toml", &package("api", "")),
            ("crates/other/Cargo.toml", &package("other", "")),
        ]);
        assert_eq!(PackageMap::read(root.path()).unwrap().len(), 2);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn package_batch_refuses_a_linked_target_before_cargo_can_read_another_package() {
        use std::os::unix::fs::symlink;

        let root = project(&[
            ("Cargo.toml", "[workspace]\nmembers = ['api', 'other']\n"),
            (
                "api/Cargo.toml",
                &package("api", "[lib]\npath = 'src/special.rs'\n"),
            ),
            ("api/src/local.rs", "// own"),
            ("other/Cargo.toml", &package("other", "")),
            ("other/src/lib.rs", "// unrelated"),
        ]);
        let selected =
            BTreeMap::from([("one".to_owned(), Some(vec!["api/src/local.rs".to_owned()]))]);
        let batch = PackageBatch::load(root.path(), selected).await.unwrap();
        let scope = batch.combined.unwrap();
        symlink(
            root.path().join("other/src"),
            root.path().join("api/src/alias"),
        )
        .unwrap();
        symlink("alias/lib.rs", root.path().join("api/src/special.rs")).unwrap();
        let error = scope.validate_checkout(root.path()).await.unwrap_err();
        assert!(format!("{error:#}").contains("linked"), "{error:#}");
    }

    #[test]
    fn package_batch_never_treats_a_broken_glob_as_a_complete_workspace() {
        let root = project(&[
            ("Cargo.toml", "[workspace]\nmembers = ['crates/*']\n"),
            ("crates/a/Cargo.toml", &package("a", "")),
            ("crates/b/Cargo.toml", &package("b", "")),
            ("crates/broken/src/lib.rs", "// missing manifest"),
        ]);
        assert_eq!(PackageMap::read(root.path()), None);
        std::fs::write(
            root.path().join(MANIFEST),
            "[workspace]\nmembers = ['crates/*']\nexclude = ['crates/broken']\n",
        )
        .unwrap();
        assert_eq!(PackageMap::read(root.path()).unwrap().len(), 2);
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
