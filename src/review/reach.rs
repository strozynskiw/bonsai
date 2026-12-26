//! What a change may affect beyond the lines it touches.
//!
//! A reviewer sees a diff, but what breaks is often elsewhere: a caller, a
//! package that uses this one, a page of documentation that always changes
//! along. Each hint says why it is there. None of them is a finding.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use super::DiffFile;
use crate::packages::{Affected, Package, PackageMap, published_library};
use crate::symbol::{Symbol, SymbolKind, extractor_for_path};
use crate::util::git::async_inspection_command;

/// How long one kind of hint may take to find. None is worth a longer wait.
const TIME_LIMIT: Duration = Duration::from_secs(8);
/// Files that are read, or looked up in the history.
const MAX_FILES: usize = 80;
const MAX_SOURCE_BYTES: usize = 512 * 1024;
const MAX_NAMES: usize = 40;
const MAX_ITEMS: usize = 10;
/// Files or packages that one line names.
const MAX_NAMED: usize = 6;
/// A name in more files than this says nothing about who uses the item.
const COMMON: usize = 25;

const MAX_COMMITS: &str = "200";
/// A commit with more files than this says nothing about what belongs together.
const BULK_COMMIT: usize = 30;
/// How many of the latest commits to one file count. On Bonsai's own history
/// more of them named no more forgotten files, only more wrong ones.
const RECENT_COMMITS: usize = 10;
const MIN_TOGETHER: usize = 5;
const MIN_TOGETHER_PERCENT: usize = 70;
const MAX_COMPANIONS: usize = 3;

const LOCK_FILES: &[&str] = &[
    "Cargo.lock",
    "Gemfile.lock",
    "bun.lock",
    "composer.lock",
    "go.sum",
    "package-lock.json",
    "pnpm-lock.yaml",
    "poetry.lock",
    "uv.lock",
    "yarn.lock",
];

/// Kinds of files where a small mistake costs more than its size suggests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Sensitive {
    ChangedMigration,
    NewMigration,
    Contract,
    Dependencies,
    Generated,
}

impl Sensitive {
    /// The kind that a file's place and name tell.
    pub(super) fn of(file: &DiffFile) -> Option<Self> {
        let path = file.path.to_ascii_lowercase();
        let (folders, name) = path.rsplit_once('/').unwrap_or(("", &path));
        let (stem, extension) = name.rsplit_once('.').unwrap_or((name, ""));
        if LOCK_FILES
            .iter()
            .any(|lock| lock.eq_ignore_ascii_case(name))
        {
            return Some(Self::Dependencies);
        }
        let numbered_step = folders
            .split('/')
            .any(|folder| matches!(folder, "migrations" | "migration" | "migrate"))
            || folders.ends_with("alembic/versions");
        // An index of the steps is not a step.
        let index = matches!(stem, "mod" | "index" | "__init__" | "readme");
        if numbered_step && !index && !matches!(extension, "md" | "txt" | "toml" | "json") {
            return Some(if file.is_new {
                Self::NewMigration
            } else {
                Self::ChangedMigration
            });
        }
        let schema = matches!(
            extension,
            "avsc" | "graphql" | "graphqls" | "proto" | "thrift" | "wsdl" | "xsd"
        );
        let described = matches!(extension, "json" | "yaml" | "yml")
            && (["openapi", "swagger", "asyncapi"]
                .iter()
                .any(|format| stem.starts_with(format))
                || stem.ends_with(".schema")
                || stem.ends_with("contract"));
        (schema || described).then_some(Self::Contract)
    }

    /// Whether even a small change deserves a second look.
    pub(super) const fn needs_review(self) -> bool {
        matches!(
            self,
            Self::ChangedMigration | Self::NewMigration | Self::Contract
        )
    }

    fn hint(self, files: &str) -> String {
        match self {
            Self::ChangedMigration => format!(
                "An existing migration changed: {files}. A database that already ran it will not run it again."
            ),
            Self::NewMigration => format!(
                "New migration: {files}. Check it against existing data, not only an empty database."
            ),
            Self::Contract => format!(
                "A format that other programs read changed: {files}. Check that older clients and stored data still work."
            ),
            Self::Dependencies => format!(
                "Dependency versions changed: {files}. Check that every change there is wanted."
            ),
            Self::Generated => format!(
                "Generated files changed: {files}. The change has to be in what generates them too."
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ItemChange {
    Removed,
    Changed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ChangedItem {
    change: ItemChange,
    /// The file it was in, when that offered it to other packages.
    offered_in: Option<String>,
}

/// Which files mention an item, other than the changed ones.
type Places = BTreeSet<String>;

/// Where a change can be looked at.
#[derive(Debug, Clone, Copy)]
pub(super) struct Place<'a> {
    /// A folder of the repository.
    pub(super) repository: &'a Path,
    /// The commit whose history tells what belongs together.
    pub(super) history: &'a str,
    /// The files as the change leaves them: the same folder, or a plain copy.
    pub(super) files: &'a Path,
}

impl<'a> Place<'a> {
    pub(super) fn checkout(root: &'a Path) -> Self {
        Self {
            repository: root,
            history: "HEAD",
            files: root,
        }
    }
}

/// The hints for a reviewer, one line each. Empty when there are none.
pub(super) async fn hints(place: Place<'_>, files: &[DiffFile]) -> Vec<String> {
    let files = in_time(below(place.repository, files)).await;
    let (items, packages, companions, generated) = tokio::join!(
        in_time(changed_items(place, &files)),
        in_time(packages(place.files, &files)),
        in_time(companions(place, &files)),
        in_time(generated(place, &files)),
    );
    items
        .into_iter()
        .chain(packages)
        .chain(sensitive(&files, generated))
        .chain(companions)
        .map(|hint| crate::redact::redact(&hint).into_owned())
        .collect()
}

async fn in_time<T: Default>(search: impl Future<Output = T>) -> T {
    tokio::time::timeout(TIME_LIMIT, search)
        .await
        .unwrap_or_default()
}

/// `files` with paths from `root`, which may be a folder of the repository.
async fn below(root: &Path, files: &[DiffFile]) -> Vec<DiffFile> {
    let prefix = git(root, &["rev-parse", "--show-prefix"])
        .await
        .unwrap_or_default();
    let prefix = prefix.trim_end();
    files
        .iter()
        .filter_map(|file| {
            Some(DiffFile {
                path: file.path.strip_prefix(prefix)?.to_owned(),
                ..file.clone()
            })
        })
        .collect()
}

/// Kinds of changed files that need more care than their size suggests.
fn sensitive(files: &[DiffFile], generated: Vec<String>) -> Vec<String> {
    let mut kinds: BTreeMap<Sensitive, Vec<String>> = BTreeMap::new();
    for file in files {
        if let Some(kind) = Sensitive::of(file) {
            kinds.entry(kind).or_default().push(file.path.clone());
        }
    }
    if !generated.is_empty() {
        kinds.insert(Sensitive::Generated, generated);
    }
    kinds
        .into_iter()
        .map(|(kind, files)| kind.hint(&named(&files)))
        .collect()
}

/// Changed files that say at their top that a program writes them.
async fn generated(place: Place<'_>, files: &[DiffFile]) -> Vec<String> {
    let mut found = Vec::new();
    for file in files.iter().take(MAX_FILES) {
        if Sensitive::of(file) == Some(Sensitive::Dependencies) {
            continue;
        }
        let Some(source) = current(place, file).await else {
            continue;
        };
        let marked = source.lines().take(5).any(|line| {
            ["@generated", "DO NOT EDIT", "Code generated by"]
                .iter()
                .any(|mark| line.contains(mark))
        });
        if marked {
            found.push(file.path.clone());
        }
    }
    found
}

/// The packages that use what changed.
async fn packages(root: &Path, files: &[DiffFile]) -> Option<String> {
    let map = PackageMap::load(root).await?;
    let paths: Vec<String> = files.iter().map(|file| file.path.clone()).collect();
    let names = |packages: &[&Package]| {
        named(
            &packages
                .iter()
                .map(|package| package.name.clone())
                .collect::<Vec<_>>(),
        )
    };
    match map.affected(&paths) {
        // Lock files have a hint of their own.
        Affected::Everything { because } if because.ends_with(".lock") => None,
        Affected::Everything { because } => Some(format!(
            "Every package builds with {because}, which changed."
        )),
        Affected::Packages {
            changed,
            dependents,
            ..
        } if !dependents.is_empty() => Some(format!(
            "Packages that use what changed in {}: {}.",
            names(&changed),
            names(&dependents)
        )),
        Affected::Packages { .. } => None,
    }
}

/// Items other files can use that are gone or look different now, and the
/// files that still mention them.
async fn changed_items(place: Place<'_>, files: &[DiffFile]) -> Vec<String> {
    let code: Vec<&DiffFile> = files
        .iter()
        .filter(|file| extractor_for_path(Path::new(&file.path)).is_some())
        .collect();
    // An item that moved to a file nobody read would look removed.
    if code.len() > MAX_FILES {
        return Vec::new();
    }
    let mut sources = Vec::new();
    for file in code {
        let before = match &file.old_blob {
            Some(blob) => blob_source(place, blob).await,
            None => None,
        };
        let after = current(place, file).await;
        if after.is_some() || file.is_deleted {
            sources.push((file.path.clone(), before, after));
        }
    }
    let root = place.files.to_owned();
    let compared = tokio::task::spawn_blocking(move || {
        let changes = compare(&sources);
        let libraries = libraries(&root, &changes);
        (changes, libraries)
    });
    let Ok((changes, libraries)) = compared.await else {
        return Vec::new();
    };
    if changes.is_empty() {
        return Vec::new();
    }
    let changed: BTreeSet<&str> = files.iter().map(|file| file.path.as_str()).collect();
    let languages: BTreeSet<&str> = changed.iter().filter_map(|path| language(path)).collect();
    let mut places = mentions(place, changes.keys(), &changed).await;
    let mut items: Vec<(ItemChange, String, Places)> = changes
        .into_iter()
        .filter_map(|(name, item)| {
            let places = places.remove(&name)?;
            (places.len() <= COMMON).then_some((item.change, name, places))
        })
        .collect();
    // What is gone comes first, then what most files use.
    items.sort_by(
        |(change, name, places), (other_change, other_name, others)| {
            change
                .cmp(other_change)
                .then(others.len().cmp(&places.len()))
                .then(name.cmp(other_name))
        },
    );
    items
        .into_iter()
        .take(MAX_ITEMS)
        .map(|(change, name, places)| {
            let mut places: Vec<String> = places.into_iter().collect();
            places.sort_by_key(|path| place_order(path, &languages));
            let what = match change {
                ItemChange::Removed => "was removed here. Still mentioned in",
                ItemChange::Changed => "changed for its users. Mentioned in",
            };
            format!("`{name}` {what} {}.", named(&places))
        })
        .chain(libraries)
        .collect()
}

/// Changes to what libraries offer. Their users may be somewhere else, so
/// nothing here has to mention the items.
fn libraries(root: &Path, changes: &BTreeMap<String, ChangedItem>) -> Vec<String> {
    let mut libraries: BTreeMap<String, BTreeMap<ItemChange, Vec<String>>> = BTreeMap::new();
    for (name, item) in changes {
        let library = item
            .offered_in
            .as_deref()
            .and_then(|file| published_library(root, file));
        if let Some(library) = library {
            libraries
                .entry(library)
                .or_default()
                .entry(item.change)
                .or_default()
                .push(format!("`{name}`"));
        }
    }
    libraries
        .into_iter()
        .map(|(library, changes)| {
            let changes: Vec<String> = changes
                .into_iter()
                .map(|(change, names)| match change {
                    ItemChange::Removed => format!("removed {}", named(&names)),
                    ItemChange::Changed => format!("changed {}", named(&names)),
                })
                .collect();
            format!(
                "The library {library} offers something else now: {}. Programs outside this repository may use it.",
                changes.join(", ")
            )
        })
        .collect()
}

fn language(path: &str) -> Option<&'static str> {
    crate::symbol::language_for_path(Path::new(path))
}

/// Code in the `languages` of the change first, then its tests, then the rest.
fn place_order(path: &str, languages: &BTreeSet<&str>) -> u8 {
    let test = path
        .split(['/', '.', '_', '-'])
        .any(|part| matches!(part, "test" | "tests" | "spec" | "specs" | "e2e"));
    match language(path) {
        Some(language) if languages.contains(language) => u8::from(test),
        _ => 2,
    }
}

/// A changed file: its path, and what it held before and after.
type Source = (String, Option<String>, Option<String>);

/// The public items of `sources` that lost something their users can see. One
/// that only moved between these files, or only gained something, did not.
fn compare(sources: &[Source]) -> BTreeMap<String, ChangedItem> {
    let mut before = Vec::new();
    let mut after: BTreeMap<String, Vec<Shape>> = BTreeMap::new();
    for (path, old, new) in sources {
        for item in old.iter().flat_map(|source| public_items(path, source)) {
            before.push((path, item));
        }
        for item in new.iter().flat_map(|source| public_items(path, source)) {
            after.entry(item.name).or_default().push(item.shape);
        }
    }
    let mut changes = BTreeMap::new();
    for (path, item) in before {
        let change = match after.get(&item.name) {
            Some(shapes) if shapes.iter().any(|new| item.shape.is_subset(new)) => continue,
            Some(_) => ItemChange::Changed,
            None => ItemChange::Removed,
        };
        if changes.len() < MAX_NAMES {
            let offered_in = item.is_offered.then(|| path.clone());
            changes.insert(item.name, ChangedItem { change, offered_in });
        }
    }
    changes
}

/// What users of an item see of it, in parts that can come and go.
type Shape = BTreeSet<String>;

struct PublicItem {
    name: String,
    shape: Shape,
    /// Whether other packages can use it too.
    is_offered: bool,
}

/// Everything in `source` that other files can use.
fn public_items(path: &str, source: &str) -> Vec<PublicItem> {
    let path = Path::new(path);
    extractor_for_path(path)
        .and_then(|extractor| extractor.extract(path, source).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|symbol| symbol.is_public && symbol.kind != SymbolKind::Impl)
        .map(|symbol| {
            let shape = shape(path, &symbol, source);
            let is_offered = match crate::symbol::language_for_path(path) {
                Some("rust") => symbol.signature.starts_with("pub "),
                Some("javascript" | "typescript") => symbol.kind != SymbolKind::Method,
                _ => false,
            };
            PublicItem {
                name: symbol.name,
                shape,
                is_offered,
            }
        })
        .collect()
}

fn shape(path: &Path, symbol: &Symbol, source: &str) -> Shape {
    let text = source
        .get(symbol.start_byte..symbol.end_byte)
        .unwrap_or(&symbol.signature);
    let extension = path.extension().and_then(|extension| extension.to_str());
    let lines = |text: &str| {
        text.lines()
            .map(str::trim)
            .filter(|line| {
                !["//", "/*", "*", "#"]
                    .iter()
                    .any(|mark| line.starts_with(mark))
            })
            .map(|line| line.trim_end_matches(',').to_owned())
            .filter(|line| !line.is_empty())
            .collect::<Shape>()
    };
    match symbol.kind {
        // Of these only the head, in one piece whatever its layout.
        SymbolKind::Function
        | SymbolKind::Method
        | SymbolKind::Class
        | SymbolKind::Module
        | SymbolKind::Macro => {
            let end = if matches!(extension, Some("py" | "pyi")) {
                text.find(":\n")
            } else {
                text.find(['{', ';'])
            };
            let head = end.and_then(|end| text.get(..end)).unwrap_or(text);
            let mut head: String = head
                .chars()
                .filter(|character| !character.is_whitespace())
                .collect();
            for (long, short) in [(",)", ")"), (",>", ">")] {
                head = head.replace(long, short);
            }
            Shape::from([head])
        }
        SymbolKind::Struct if extension == Some("rs") && text.contains('\n') => lines(text)
            .into_iter()
            .filter(|line| line.starts_with("pub"))
            .collect(),
        // A table is content, a single value is what users rely on.
        SymbolKind::Const | SymbolKind::Static | SymbolKind::Variable if text.contains('\n') => {
            text.lines().take(1).map(str::to_owned).collect()
        }
        _ => lines(text),
    }
}

/// The files that hold one of `names` as a word, without the `changed` ones.
async fn mentions(
    place: Place<'_>,
    names: impl Iterator<Item = &String>,
    changed: &BTreeSet<&str>,
) -> BTreeMap<String, Places> {
    let scope = if place.files == place.repository {
        "--untracked"
    } else {
        "--no-index"
    };
    let mut args = vec!["grep", scope, "-I", "-o", "-w", "-z", "-F"];
    for name in names {
        args.extend(["-e", name.as_str()]);
    }
    let mut places: BTreeMap<String, Places> = BTreeMap::new();
    for line in git(place.files, &args).await.unwrap_or_default().lines() {
        if let Some((path, name)) = line.split_once('\0')
            && !changed.contains(path)
            && !is_data(path)
        {
            places
                .entry(name.to_owned())
                .or_default()
                .insert(path.to_owned());
        }
    }
    places
}

/// Files whose words are data. They mention nothing on purpose.
fn is_data(path: &str) -> bool {
    [".csv", ".json", ".lock", ".map", ".svg"]
        .iter()
        .any(|extension| path.ends_with(extension))
}

/// Files that nearly always changed along with one of `files`, but not now.
async fn companions(place: Place<'_>, files: &[DiffFile]) -> Vec<String> {
    let known: Vec<&str> = files
        .iter()
        .filter(|file| !file.is_new && Sensitive::of(file) != Some(Sensitive::Dependencies))
        .map(|file| file.path.as_str())
        .take(MAX_FILES)
        .collect();
    if known.is_empty() {
        return Vec::new();
    }
    let mut args = vec![
        "-c",
        "core.quotePath=false",
        "log",
        "--no-merges",
        "--full-diff",
        "--relative",
        "--name-only",
        "--format=%x00",
        "-n",
        MAX_COMMITS,
        place.history,
        "--",
    ];
    args.extend(&known);
    let Some(log) = git(place.repository, &args).await else {
        return Vec::new();
    };
    let changed: BTreeSet<&str> = files.iter().map(|file| file.path.as_str()).collect();
    together(&log, &changed)
        .into_iter()
        .filter(|companion| place.files.join(&companion.path).is_file())
        .take(MAX_COMPANIONS)
        .map(|companion| {
            format!(
                "{} did not change here, but did in {} of the last {} commits that changed {}.",
                companion.path, companion.together, companion.commits, companion.with
            )
        })
        .collect()
}

#[derive(Debug, PartialEq, Eq)]
struct Companion {
    path: String,
    with: String,
    together: usize,
    commits: usize,
}

impl Companion {
    fn percent(&self) -> usize {
        self.together * 100 / self.commits.max(1)
    }
}

/// The files outside `changed` that belong to one of them, the surest first.
/// `log` holds the files of each commit after a NUL, one a line, latest first.
fn together(log: &str, changed: &BTreeSet<&str>) -> Vec<Companion> {
    let mut commits: BTreeMap<&str, usize> = BTreeMap::new();
    let mut pairs: BTreeMap<(&str, &str), usize> = BTreeMap::new();
    for commit in log.split('\0') {
        let files: BTreeSet<&str> = commit.lines().filter(|line| !line.is_empty()).collect();
        if files.len() > BULK_COMMIT {
            continue;
        }
        for with in files.intersection(changed) {
            let seen = commits.entry(with).or_default();
            if *seen == RECENT_COMMITS {
                continue;
            }
            *seen += 1;
            for path in files.difference(changed) {
                *pairs.entry((path, with)).or_default() += 1;
            }
        }
    }
    let mut best: BTreeMap<&str, Companion> = BTreeMap::new();
    for ((path, with), together) in pairs {
        let companion = Companion {
            path: path.to_owned(),
            with: with.to_owned(),
            together,
            commits: commits.get(with).copied().unwrap_or(together),
        };
        let lock = LOCK_FILES.iter().any(|lock| path.ends_with(lock));
        if lock || together < MIN_TOGETHER || companion.percent() < MIN_TOGETHER_PERCENT {
            continue;
        }
        if best
            .get(path)
            .is_none_or(|known| known.percent() < companion.percent())
        {
            best.insert(path, companion);
        }
    }
    let mut best: Vec<Companion> = best.into_values().collect();
    best.sort_by(|companion, other| {
        (other.percent(), other.together).cmp(&(companion.percent(), companion.together))
    });
    best
}

/// `file` as the change leaves it. `None` for one that is gone, too large or
/// not text.
async fn current(place: Place<'_>, file: &DiffFile) -> Option<String> {
    if file.is_deleted {
        return None;
    }
    // The files of a commit are in Git, those of the working tree on disk.
    if let Some(blob) = &file.new_blob
        && let Some(source) = blob_source(place, blob).await
    {
        return Some(source);
    }
    let path = place.files.join(&file.path);
    let size = tokio::fs::symlink_metadata(&path).await.ok()?;
    if !size.is_file() || size.len() > MAX_SOURCE_BYTES as u64 {
        return None;
    }
    tokio::fs::read_to_string(path).await.ok()
}

async fn blob_source(place: Place<'_>, blob: &str) -> Option<String> {
    git(place.repository, &["cat-file", "blob", blob])
        .await
        .filter(|source| source.len() <= MAX_SOURCE_BYTES)
}

/// What Git answers. `None` when it fails or finds nothing.
async fn git(root: &Path, args: &[&str]) -> Option<String> {
    let output = async_inspection_command(root)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .await
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

fn named(names: &[String]) -> String {
    let shown = names
        .iter()
        .take(MAX_NAMED)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    match names.len().saturating_sub(MAX_NAMED) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}

#[cfg(test)]
mod tests {
    use super::super::diff_files;
    use super::*;
    use crate::packages::test_utils::{package, project};

    fn git(root: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn commit(root: &Path) {
        git(root, &["add", "-A"]);
        git(root, &["commit", "-q", "-m", "change"]);
    }

    fn change(root: &Path, path: &str, content: &str) {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn compared(path: &str, before: &str, after: &str) -> Vec<(String, ItemChange)> {
        let source = |text: &str| Some(text.to_owned());
        compare(&[(path.to_owned(), source(before), source(after))])
            .into_iter()
            .map(|(name, item)| (name, item.change))
            .collect()
    }

    #[tokio::test]
    async fn a_reviewer_learns_who_uses_what_changed() {
        let api = package("shop-api", "");
        let web = package(
            "shop-web",
            "[dependencies]\nshop-api = { path = \"../api\" }\n",
        );
        let root = project(&[
            ("Cargo.toml", "[workspace]\nmembers = [\"api\", \"web\"]\n"),
            ("api/Cargo.toml", &api),
            (
                "api/src/lib.rs",
                "pub fn price() -> u32 { 2 }\npub fn old_price() {}\npub fn tax() {}\n",
            ),
            ("api/tests/price.rs", "use shop_api::price;\n"),
            ("web/Cargo.toml", &web),
            ("web/src/lib.rs", "use shop_api::price;\nfn tax() {}\n"),
            ("docs/api.md", "Call `price`, not `old_price`.\n"),
            ("words.json", "[\"price\"]\n"),
            ("migrations/1_start.sql", "create table a (b);\n"),
        ]);
        let root = root.path();
        git(root, &["init", "-q"]);
        commit(root);
        change(
            root,
            "api/src/lib.rs",
            "pub fn price(currency: &str) -> u32 { 2 }\npub fn tax() { todo!() }\n",
        );
        change(root, "migrations/1_start.sql", "create table a (b, c);\n");
        let expected = [
            "`old_price` was removed here. Still mentioned in docs/api.md.",
            "`price` changed for its users. Mentioned in web/src/lib.rs, api/tests/price.rs, docs/api.md.",
            "The library shop-api offers something else now: removed `old_price`, changed `price`. Programs outside this repository may use it.",
            "Packages that use what changed in shop-api: shop-web.",
            "An existing migration changed: migrations/1_start.sql. A database that already ran it will not run it again.",
        ];
        let files = diff_files(&git(root, &["diff"]));
        assert_eq!(hints(Place::checkout(root), &files).await, expected);

        // A project may be a folder of the repository. Then the rest of the
        // repository is not its reviewer's business.
        assert_eq!(
            hints(Place::checkout(&root.join("api")), &files).await,
            [
                "`price` changed for its users. Mentioned in tests/price.rs.",
                expected[2],
            ]
        );
        // A file that cannot be read has not lost its items.
        let source = std::fs::read(root.join("api/src/lib.rs")).unwrap();
        std::fs::write(
            root.join("api/src/lib.rs"),
            [&source[..], b"// \xff"].concat(),
        )
        .unwrap();
        assert_eq!(
            hints(Place::checkout(root), &files).await,
            expected[3..],
            "not text"
        );
        std::fs::write(root.join("api/src/lib.rs"), source).unwrap();
        // The files of a commit come from Git, whatever is on disk now.
        commit(root);
        let files = diff_files(&git(root, &["show", "--format="]));
        change(root, "api/src/lib.rs", "");
        assert_eq!(hints(Place::checkout(root), &files).await, expected);
        assert_eq!(hints(Place::checkout(root), &[]).await, [""; 0]);
        // Without Git, what the paths tell is left.
        let elsewhere = tempfile::tempdir().unwrap();
        assert_eq!(
            hints(Place::checkout(elsewhere.path()), &files).await,
            expected[4..]
        );
    }

    #[test]
    fn only_what_users_lose_is_a_changed_item() {
        let unchanged = [
            // Moved, laid out differently, a new body, more to use.
            (
                "a.rs",
                "pub fn a() {}\npub fn b(x: u8, y: u8) {}",
                "pub fn b(\n    x: u8,\n    y: u8,\n) { a() }\npub fn a() {}",
            ),
            (
                "a.rs",
                "pub struct S {\n    pub a: u8,\n    b: u8,\n}",
                "pub struct S {\n    /// New.\n    pub c: u8,\n    pub a: u8,\n    d: u8,\n}",
            ),
            (
                "a.rs",
                "pub enum E {\n    A,\n}",
                "pub enum E {\n    A,\n    B,\n}",
            ),
            ("a.rs", "fn private() {}", ""),
            (
                "a.rs",
                "pub const T: &[u8] = &[\n    1,\n    2,\n];",
                "pub const T: &[u8] = &[\n    3,\n];",
            ),
            (
                "a.ts",
                "export function f(a: string) { return 1 }",
                "export function f(a: string) { return 2 }",
            ),
            (
                "a.py",
                "def f(a):\n    return 1\ndef _g(): pass\n",
                "def f(a):\n    return {}\n",
            ),
        ];
        for (path, before, after) in unchanged {
            assert_eq!(compared(path, before, after), [], "{path}: {before}");
        }
        for (path, before, after) in [
            (
                "a.rs",
                "pub(crate) fn f(a: u8) {}",
                "pub(crate) fn f(a: u16) {}",
            ),
            (
                "a.rs",
                "pub struct f {\n    pub a: u8,\n}",
                "pub struct f {\n    a: u8,\n}",
            ),
            ("a.rs", "pub const f: u8 = 1;", "pub const f: u8 = 2;"),
            (
                "a.ts",
                "export function f(a: string) {}",
                "export function f(a: number) {}",
            ),
            ("a.py", "def f(a):\n    pass\n", "def f(a, b):\n    pass\n"),
        ] {
            let changed = [("f".to_owned(), ItemChange::Changed)];
            assert_eq!(compared(path, before, after), changed, "{path}: {before}");
            let removed = [("f".to_owned(), ItemChange::Removed)];
            assert_eq!(compared(path, before, ""), removed, "{path}: {before}");
        }
    }

    #[test]
    fn files_that_change_together_are_known_from_recent_commits() {
        let changed = BTreeSet::from(["api.rs"]);
        let log = |together: usize, alone: usize| {
            format!(
                "{}{}",
                "\0\n\napi.rs\ndocs.md\nCargo.lock\n".repeat(together),
                "\0\n\napi.rs\n".repeat(alone)
            )
        };
        assert_eq!(
            together(&log(5, 2), &changed),
            [Companion {
                path: "docs.md".to_owned(),
                with: "api.rs".to_owned(),
                together: 5,
                commits: 7,
            }]
        );
        // Too few, too rarely, and long ago.
        for log in [
            log(4, 0),
            log(5, 3),
            format!("{}{}", log(0, 10), log(50, 0)),
        ] {
            assert_eq!(together(&log, &changed), []);
        }
        let bulk: String = (0..BULK_COMMIT).map(|n| format!("{n}.rs\n")).collect();
        let bulk = format!("\0\n\napi.rs\n{bulk}").repeat(10);
        assert_eq!(together(&bulk, &changed), []);
        // The changed file itself, and what changed along, is no news.
        assert_eq!(
            together(&log(9, 0), &BTreeSet::from(["api.rs", "docs.md"])),
            []
        );
    }

    #[test]
    fn a_files_place_and_name_tell_whether_it_needs_more_care() {
        let file = |path: &str, is_new| DiffFile {
            is_new,
            ..DiffFile::at(path)
        };
        for (path, kind) in [
            (
                "db/migrate/20260101_users.rb",
                Some(Sensitive::ChangedMigration),
            ),
            (
                "alembic/versions/ab12_users.py",
                Some(Sensitive::ChangedMigration),
            ),
            ("src/migrations/mod.rs", None),
            ("migrations/README.md", None),
            ("api/user.proto", Some(Sensitive::Contract)),
            ("openapi.v2.yaml", Some(Sensitive::Contract)),
            ("docs/server-contract.json", Some(Sensitive::Contract)),
            ("schemas/user.schema.json", Some(Sensitive::Contract)),
            ("docs/contracts.md", None),
            ("web/package-lock.json", Some(Sensitive::Dependencies)),
            ("package.json", None),
            ("src/main.rs", None),
        ] {
            assert_eq!(Sensitive::of(&file(path, false)), kind, "{path}");
        }
        let new = file("migrations/0002_users.sql", true);
        assert_eq!(Sensitive::of(&new), Some(Sensitive::NewMigration));
    }

    #[tokio::test]
    async fn generated_files_are_known_by_their_first_lines() {
        let root = project(&[
            (
                "api.pb.go",
                "// Code generated by protoc. DO NOT EDIT.\npackage api\n",
            ),
            (
                "gen.rs",
                "fn main() {}\n\n\n\n\nconst MARK: &str = \"@generated\";\n",
            ),
        ]);
        let files = [DiffFile::at("api.pb.go"), DiffFile::at("gen.rs")];
        assert_eq!(
            generated(Place::checkout(root.path()), &files).await,
            ["api.pb.go"]
        );
    }
}
