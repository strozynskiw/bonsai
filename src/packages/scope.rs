//! Package boundaries for an approved set of work in one Cargo workspace.
//!
//! Tests cover edited packages and their reverse dependencies. Building those
//! tests also needs the transitive forward dependencies, but neither a test
//! nor a writer needs the sources of unrelated workspace members.

use super::*;
use anyhow::{Context, Result, ensure};

/// The coverage of one checkout. Entries are literal project-relative paths.
#[derive(Debug, Clone)]
pub(crate) struct PackageScope {
    pub(crate) tests: Vec<String>,
    pub(crate) paths: BTreeSet<String>,
    /// Expected names by folder. Keep the approved set even after edits.
    packages: BTreeMap<String, String>,
}

impl PackageMap {
    /// Resolve a Cargo workspace before creating worktrees. A broken workspace
    /// must never silently turn a package task into an unrestricted checkout.
    ///
    /// # Errors
    ///
    /// Fails if the workspace or one of its members cannot be mapped.
    fn for_batch(root: &Path) -> Result<Option<Self>> {
        let path = root.join(MANIFEST);
        match path.symlink_metadata() {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
            Ok(_) => {}
        }
        let top = manifest(root).context("Cannot read the project's Cargo.toml safely")?;
        if !top.contains_key("workspace") {
            return Ok(None);
        }
        let map = Self::read_workspace(root).context(
            "Cannot isolate this Cargo workspace. Check for missing or invalid Cargo.toml files, \
duplicate package names or linked members",
        )?;
        Ok((map.len() > 1).then_some(map))
    }

    /// The files to check out and what to test. No narrowing for changes to
    /// shared project inputs, or for a plan that really does cover everything.
    ///
    /// # Errors
    ///
    /// Fails if a package cannot be isolated without widening its paths.
    fn scope(&self, files: &[String]) -> Result<Option<PackageScope>> {
        for path in files.iter().filter(|path| path.contains(['*', '?', '['])) {
            // A wildcard before the package folder is not a declaration
            // that every sibling below the literal prefix can be opened.
            ensure!(
                plain_path(path)
                    .and_then(|plain| self.owner(&plain))
                    .is_some(),
                "Identify the package before a wildcard, for example crates/api/**"
            );
        }
        let Affected::Packages {
            changed,
            dependents,
            outside,
        } = self.affected(files)
        else {
            return Ok(None);
        };
        if changed.len() + dependents.len() == self.len() {
            return Ok(None);
        }
        ensure!(
            !changed.is_empty() && outside.is_empty(),
            "Cannot isolate files outside the workspace packages. Split the plan or work on these files separately."
        );
        let mut open: VecDeque<_> = changed.iter().chain(&dependents).copied().collect();
        let tests = open.iter().map(|package| package.name.clone()).collect();
        let mut packages = BTreeMap::new();
        while let Some(package) = open.pop_front() {
            if let std::collections::btree_map::Entry::Vacant(slot) =
                packages.entry(package.folder.clone())
            {
                slot.insert(package.name.clone());
                open.extend(self.used_by(package));
            }
        }
        let mut paths: BTreeSet<String> = SHARED_FILES
            .iter()
            .chain(&[".cargo/config", ".cargo/config.toml"])
            .map(|name| (*name).to_owned())
            .collect();
        for folder in packages.keys() {
            ensure!(
                !folder.is_empty(),
                "This plan needs the workspace root package. Its files cannot be separated from nested packages safely."
            );
            ensure!(
                !self
                    .packages
                    .iter()
                    .any(|other| other.folder != *folder && is_under(&other.folder, folder)),
                "Cannot isolate nested packages in the same folder"
            );
            paths.insert(folder.clone());
            for dir in Path::new(folder).ancestors().skip(1) {
                for file in crate::context::STEERING_FILES
                    .iter()
                    .chain(&[".gitignore", ".gitattributes"])
                {
                    paths.insert(dir.join(file).to_string_lossy().into_owned());
                }
            }
        }
        let scope = PackageScope {
            tests,
            paths,
            packages,
        };
        scope.validate(&self.root)?;
        Ok(Some(scope))
    }
}

impl PackageScope {
    /// Check again after the sparse checkout and before invoking Cargo. An
    /// ignored file or a manifest edit can change the graph since approval.
    ///
    /// # Errors
    ///
    /// Fails if a required manifest is missing or now needs a wider checkout.
    pub(crate) async fn validate_checkout(&self, root: &Path) -> Result<()> {
        let scope = self.clone();
        let root = root.to_owned();
        tokio::task::spawn_blocking(move || {
            scope.validate(&root)?;
            // Inspect the materialized files only. Git has already omitted
            // ignored entries, and build output lives outside the checkout.
            // A linked module or automatic test target is as dangerous as
            // an explicit [lib] path. Never follow it to learn its contents.
            for folder in scope.packages.keys() {
                for entry in walkdir::WalkDir::new(root.join(folder)).follow_root_links(false) {
                    let entry = entry?;
                    ensure!(
                        !entry.file_type().is_symlink(),
                        "Cannot isolate linked files in {folder}"
                    );
                    ensure!(
                        entry.depth() < 2 || entry.file_name() != MANIFEST,
                        "Cannot isolate a nested Cargo project in {folder}"
                    );
                }
            }
            Ok(())
        })
        .await?
    }

    /// The Git snapshot preserves symlinks. Check each component in
    /// order, before either steering or Cargo can follow it. Repeat on
    /// disk in the materialized checkout, even for an unchanged plan.
    fn validate_inputs(&self, root: &Path) -> Result<()> {
        for name in &self.paths {
            let mut path = root.to_path_buf();
            let mut parts = Path::new(name).components().peekable();
            while let Some(part) = parts.next() {
                path.push(part);
                let metadata = match path.symlink_metadata() {
                    Ok(metadata) => metadata,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                    Err(error) => return Err(error.into()),
                };
                ensure!(
                    !metadata.is_symlink(),
                    "Cannot isolate linked package input {name}"
                );
                let directory = parts.peek().is_some() || self.packages.contains_key(name);
                ensure!(
                    if directory {
                        metadata.is_dir()
                    } else {
                        metadata.is_file()
                    },
                    "Unexpected file type for package input {name}"
                );
            }
        }
        Ok(())
    }

    fn validate(&self, root: &Path) -> Result<()> {
        self.validate_inputs(root)?;
        let top = manifest(root).context("Missing workspace Cargo.toml. Check ignore rules")?;
        for source in top
            .get("patch")
            .and_then(Value::as_table)
            .into_iter()
            .flat_map(|table| table.values())
            .chain(top.get("replace"))
        {
            for (_, entry) in source.as_table().into_iter().flatten() {
                if entry.get("path").is_some() {
                    ensure!(
                        path_of(entry, "").is_some(),
                        "Cargo override is outside the workspace"
                    );
                }
            }
        }
        for (folder, name) in &self.packages {
            let own = manifest(&root.join(folder)).with_context(|| {
                format!("Missing or invalid {folder}/Cargo.toml. Check ignore rules")
            })?;
            ensure!(
                package_name(&own).as_ref() == Some(name),
                "A package name has changed. Check the revised workspace before testing"
            );
            if let Some(path) = own
                .get("package")
                .and_then(|table| table.get("workspace"))
                .and_then(Value::as_str)
            {
                ensure!(
                    !Path::new(path).is_absolute()
                        && plain_path(&format!("{folder}/{path}"))
                            .is_some_and(|path| path.is_empty()),
                    "A package refers to another workspace"
                );
            }
            Self::validate_targets(folder, &own)?;
            self.validate_dependencies(folder, &own, &top)?;
        }
        Ok(())
    }

    /// Cargo resolves inherited dependencies from the workspace root and
    /// local dependencies from the declaring package. Never ask it to open
    /// another repository as a side effect of testing a package.
    fn validate_dependencies(&self, folder: &str, own: &Table, top: &Table) -> Result<()> {
        for (alias, wanted) in dependencies(own) {
            let (base, declared) = if wanted.get("workspace").and_then(Value::as_bool) == Some(true)
            {
                let shared = top
                    .get("workspace")
                    .and_then(|workspace| workspace.get("dependencies"))
                    .and_then(|table| table.get(alias.as_str()))
                    .context("Missing inherited Cargo workspace dependency")?;
                ("", shared)
            } else {
                (folder, wanted)
            };
            if declared.get("path").is_some() {
                let target =
                    path_of(declared, base).context("Cargo dependency is outside the workspace")?;
                ensure!(
                    self.packages.contains_key(&target),
                    "A Cargo dependency is outside the approved packages. Check for missing, excluded or linked packages."
                );
            }
        }
        Ok(())
    }

    /// A target may have a custom path. It must not import files from a
    /// different package under the guise of belonging to this one.
    fn validate_targets(folder: &str, own: &Table) -> Result<()> {
        let custom = ["bin", "example", "test", "bench"]
            .iter()
            .filter_map(|kind| own.get(*kind)?.as_array())
            .flatten()
            .chain(own.get("lib"))
            .filter_map(|target| target.get("path")?.as_str());
        let build = own
            .get("package")
            .and_then(|table| table.get("build"))
            .and_then(Value::as_str);
        for path in custom.chain(build) {
            let target = Path::new(path);
            ensure!(
                target
                    .components()
                    .all(|part| matches!(part, Component::Normal(_) | Component::CurDir)),
                "Cannot isolate an external Cargo target of {folder}"
            );
        }
        Ok(())
    }
}

/// Independent tasks may need different packages. Only the combined worktree
/// uses the union of the approved paths in this repository.
#[derive(Debug, Clone, Default)]
pub(crate) struct PackageBatch {
    pub(crate) tasks: BTreeMap<String, PackageScope>,
    pub(crate) combined: Option<PackageScope>,
}

impl PackageBatch {
    /// Resolve package scopes after verifying trust in the named repository.
    ///
    /// # Errors
    ///
    /// Fails for a broken workspace or an ambiguous mix of scopes.
    pub(crate) async fn load(
        root: &Path,
        tasks: BTreeMap<String, Option<Vec<String>>>,
    ) -> Result<Self> {
        if tasks.is_empty() {
            return Ok(Self::default());
        }
        let root = root.to_owned();
        tokio::task::spawn_blocking(move || Self::resolve(&root, tasks)).await?
    }

    fn resolve(root: &Path, tasks: BTreeMap<String, Option<Vec<String>>>) -> Result<Self> {
        let Some(map) = PackageMap::for_batch(root)? else {
            return Ok(Self::default());
        };
        let mut batch = Self::default();
        let mut files = Vec::new();
        for (id, paths) in tasks {
            let paths = paths.with_context(|| format!("Task '{id}' needs files to identify its Cargo packages. Add project-relative files to the plan."))?;
            if let Some(scope) = map.scope(&paths)? {
                batch.tasks.insert(id, scope);
            }
            files.extend(paths);
        }
        batch.combined = map.scope(&files)?;
        Ok(batch)
    }
}
