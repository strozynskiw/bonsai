//! Where the files of a command really are.
//!
//! The risk classifier reads a command as text, so `../notes.txt`, a symbolic
//! link and a `cd ..` in front all look like ordinary workspace paths to it.
//! This check follows them on disk. It can only add a prompt, never remove one,
//! and it does not replace the sandbox: a program can still open other files
//! than the ones its arguments name.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use super::command::{CommandAnalysis, PATH_SUBSTITUTION_PLACEHOLDER, SUBSTITUTION_PLACEHOLDER};
use crate::tool::risk::{
    Confinement, Operation, RiskTier, is_home_path, is_protected_file, is_scratch_path,
    names_credentials, scratch_folder,
};

/// Matches the limit Linux puts on links in one path.
const MAX_LINKS: usize = 40;
/// More possible directories than this count as an unknown one.
const MAX_PLACES: usize = 16;

/// Why a command that looks routine needs approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reach {
    WritesOutside,
    WritesProtected,
    RunsOutside,
    ReadsCredentials,
    ReadsOutside,
    DiscardsEdits,
    RunsProjectWrapper,
}

impl Reach {
    pub(super) fn tier(self) -> RiskTier {
        match self {
            // The same as an absolute path outside the project.
            Self::WritesOutside
            | Self::WritesProtected
            | Self::RunsOutside
            | Self::ReadsCredentials
            | Self::ReadsOutside => RiskTier::High,
            // The same as `git restore` and as any program chosen by a path.
            Self::DiscardsEdits | Self::RunsProjectWrapper => RiskTier::Destructive,
        }
    }

    pub(super) fn reason(self) -> &'static str {
        match self {
            Self::WritesOutside => "writes outside the project",
            Self::WritesProtected => "changes a protected file",
            Self::RunsOutside => "runs outside the project",
            Self::ReadsCredentials => "a link leads to credentials",
            Self::ReadsOutside => "a link leads outside the project",
            Self::DiscardsEdits => "a file has this name, so its edits would be lost",
            Self::RunsProjectWrapper => "the wrapper is a program in this project",
        }
    }
}

/// The weightiest reason `command` needs approval because of where its files are.
/// `cwd` and `root` are canonical paths.
pub(super) fn reach(
    analysis: &CommandAnalysis,
    command: &str,
    cwd: &Path,
    root: &Path,
    confinement: Confinement,
) -> Option<Reach> {
    let scratch_allowed = confinement == Confinement::Offline;
    // An earlier `cd` can have left the shell in a scratch folder.
    let start = scratch_folder(cwd)
        .filter(|folder| scratch_allowed && !folder_holds_project(folder, root))
        .map_or_else(
            || Place::At(cwd.to_path_buf()),
            |folder| Place::Scratch {
                folder: folder.to_path_buf(),
                path: cwd.to_path_buf(),
            },
        );
    let mut walk = Walk {
        root,
        start: cwd,
        scratch_allowed,
        places: vec![start.clone()],
        previous: vec![start],
        planned_links: Vec::new(),
        order: Order::of(command),
    };
    let mut found: Option<Reach> = None;
    for simple in analysis.commands_as_run() {
        let Some(operation) = Operation::read(analysis, simple) else {
            continue;
        };
        let tier = Confinement::Open.tier_in(analysis, &simple.arguments.join(" "));
        let reason = walk.visit(&operation, tier);
        if reason.map(Reach::tier) > found.map(Reach::tier) {
            found = reason;
        }
    }
    found
}

/// A working directory the command may have at some point.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Place {
    At(PathBuf),
    /// In a named folder below the temp folder, entered by its full path. An
    /// offline sandbox keeps what runs there inside the project and the temp
    /// folder.
    Scratch {
        folder: PathBuf,
        path: PathBuf,
    },
    /// Known to be elsewhere, or not known at all.
    Elsewhere,
}

impl Place {
    fn path(&self) -> Option<&Path> {
        match self {
            Self::At(path) | Self::Scratch { path, .. } => Some(path),
            Self::Elsewhere => None,
        }
    }

    /// What `target` is relative to. A full path is known from everywhere.
    fn base_of(&self, target: &str) -> Option<&Path> {
        self.path()
            .or_else(|| Path::new(target).is_absolute().then(|| Path::new("/")))
    }
}

/// A project can lie in the temp folder itself. What is around it is not
/// scratch then.
fn folder_holds_project(folder: &Path, root: &Path) -> bool {
    root.starts_with(folder)
}

/// Whether every `cd` in a request surely took effect for what follows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Order {
    /// Only `&&`: nothing later runs unless the `cd` worked.
    Chain,
    /// Only `;` or line breaks: a `cd` to an existing folder works.
    Sequence,
    /// Pipes, subshells or conditions: a `cd` may not reach the next command.
    Unclear,
}

impl Order {
    /// Quoted text counts too, which can only make the answer less certain.
    fn of(command: &str) -> Self {
        let background = command
            .replace("&&", "")
            .replace(">&", "")
            .replace("&>", "")
            .contains('&');
        let conditional = command.split_whitespace().any(|word| {
            matches!(
                word.trim_end_matches(';'),
                "if" | "for" | "while" | "until" | "case" | "then" | "do"
            )
        });
        let sequence = command.trim().contains([';', '\n']);
        let chain = command.contains("&&");
        if background || conditional || command.contains(['|', '(', '`']) || (sequence && chain) {
            Self::Unclear
        } else if sequence {
            Self::Sequence
        } else {
            Self::Chain
        }
    }
}

struct Walk<'a> {
    root: &'a Path,
    start: &'a Path,
    scratch_allowed: bool,
    places: Vec<Place>,
    previous: Vec<Place>,
    /// Links an earlier part of the same request creates, with their targets.
    planned_links: Vec<(PathBuf, PathBuf)>,
    order: Order,
}

impl Walk<'_> {
    fn visit(&mut self, operation: &Operation<'_>, tier: RiskTier) -> Option<Reach> {
        if matches!(operation.program, "cd" | "pushd" | "popd") {
            self.change_directory(operation);
            return self.check_writes(&self.places, operation);
        }
        if operation.prefix.contains(&"rtk") && self.is_project_program("rtk") {
            return Some(Reach::RunsProjectWrapper);
        }
        let places = self.places_of(operation);
        if let Some(name) = operation.checked_out_name()
            && places.iter().any(|place| {
                place
                    .path()
                    .is_none_or(|base| base.join(name).symlink_metadata().is_ok())
            })
        {
            return Some(Reach::DiscardsEdits);
        }
        if tier > RiskTier::ReadOnly && places.iter().any(|place| !self.is_inside(place)) {
            return Some(Reach::RunsOutside);
        }
        let found = self
            .check_writes(&places, operation)
            .or_else(|| self.check_reads(&places, operation));
        if operation.program == "ln" {
            self.plan_links(&places, operation);
        }
        found
    }

    fn is_inside(&self, place: &Place) -> bool {
        match place {
            Place::At(path) => path.starts_with(self.root),
            Place::Scratch { .. } => true,
            Place::Elsewhere => false,
        }
    }

    /// Whether the shell would find `name` in the project before the real one.
    fn is_project_program(&self, name: &str) -> bool {
        std::env::var_os("PATH")
            .iter()
            .flat_map(std::env::split_paths)
            // A relative entry, `.` included, depends on the folder.
            .map(|folder| self.start.join(folder).join(name))
            .find(|program| program.is_file())
            .and_then(|program| program.canonicalize().ok())
            .is_some_and(|program| program.starts_with(self.root))
    }

    fn change_directory(&mut self, operation: &Operation<'_>) {
        let mut operands = operation
            .arguments
            .iter()
            .copied()
            .skip_while(|argument| *argument != "-" && argument.starts_with('-'));
        let mut operand = operands.next().map(str::trim);
        // Without quotes, `cd $(pwd)/../other` arrives as two words.
        let joined = operand
            .filter(|first| first.starts_with(SUBSTITUTION_PLACEHOLDER))
            .zip(operands.next())
            .map(|(first, rest)| format!("{first}{rest}"));
        if let Some(joined) = &joined {
            operand = Some(joined);
        }
        let mut next = match (operation.program, operand) {
            ("popd", _) | (_, Some("-")) => self.previous.clone(),
            (_, None) => vec![Place::Elsewhere],
            (_, Some(target)) => self.enter(&self.places, target),
        };
        let took_effect = match self.order {
            Order::Chain => true,
            Order::Sequence => next
                .iter()
                .all(|place| place.path().is_some_and(Path::is_dir)),
            Order::Unclear => false,
        };
        if !took_effect {
            next.extend(self.places.iter().cloned());
        }
        let mut unique: Vec<Place> = Vec::new();
        for place in next {
            if !unique.contains(&place) {
                unique.push(place);
            }
        }
        if unique.len() > MAX_PLACES {
            unique = vec![Place::Elsewhere];
        }
        self.previous = std::mem::replace(&mut self.places, unique);
    }

    /// The directories `target` leads to from each of `places`.
    fn enter(&self, places: &[Place], target: &str) -> Vec<Place> {
        // `cd "$(git rev-parse --show-toplevel)/src"` and `cd "$(pwd)"`.
        if let Some(rest) = target.strip_prefix(PATH_SUBSTITUTION_PLACEHOLDER) {
            // With quotes, a space stands between the two.
            let rest = rest.trim_start().trim_start_matches('/');
            return [Some(self.start), repository_of(self.start)]
                .into_iter()
                .flatten()
                .map(|base| self.step(&Place::At(base.to_path_buf()), rest))
                .collect();
        }
        places
            .iter()
            .map(|place| self.step(place, target))
            .collect()
    }

    fn step(&self, place: &Place, target: &str) -> Place {
        if is_home_path(target) || !is_literal(target) {
            return Place::Elsewhere;
        }
        let Some(base) = place.base_of(target) else {
            return Place::Elsewhere;
        };
        let Some(path) = self.resolve(&base.join(target)) else {
            return Place::Elsewhere;
        };
        let folder = match place {
            // `cd ../..` can lead anywhere, the folder next to this one too.
            Place::Scratch { folder, .. } if path.starts_with(folder) => Some(folder.clone()),
            _ if self.scratch_allowed && is_scratch_path(target) => scratch_folder(&path)
                .filter(|folder| !folder_holds_project(folder, self.root))
                .map(Path::to_path_buf),
            _ => None,
        };
        match folder {
            Some(folder) => Place::Scratch { folder, path },
            None => Place::At(path),
        }
    }

    /// `git -C dir` and `make -C dir` choose a directory for one command.
    fn places_of(&self, operation: &Operation<'_>) -> Vec<Place> {
        let mut places = self.places.clone();
        if !matches!(operation.program, "git" | "make") {
            return places;
        }
        let mut arguments = operation.arguments.iter().copied();
        while let Some(argument) = arguments.next() {
            let folder = if argument == "-C" || argument == "--directory" {
                arguments.next()
            } else if operation.program == "git" && !argument.starts_with('-') {
                // Later `-C` options belong to the subcommand.
                break;
            } else {
                argument
                    .strip_prefix("--directory=")
                    .or_else(|| argument.strip_prefix("-C").filter(|rest| !rest.is_empty()))
            };
            if let Some(folder) = folder {
                places = self.enter(&places, folder);
            }
            if operation.program == "git" && matches!(argument, "-c" | "--namespace") {
                arguments.next();
            }
        }
        places
    }

    fn check_writes(&self, places: &[Place], operation: &Operation<'_>) -> Option<Reach> {
        operation
            .writes
            .iter()
            .filter(|target| !target.is_empty() && !target.starts_with("/dev/"))
            .find_map(|target| {
                if is_home_path(target) {
                    return Some(Reach::WritesOutside);
                }
                places
                    .iter()
                    .find_map(|place| self.check_write(place, target))
            })
    }

    fn check_write(&self, place: &Place, target: &str) -> Option<Reach> {
        let Some(base) = place.base_of(target) else {
            return Some(Reach::WritesOutside);
        };
        let scratch = is_scratch_path(target);
        let folder = match place {
            Place::Scratch { folder, .. } => Some(folder),
            _ => None,
        };
        let (known, rest) = split_literal(target);
        // `$name/../..` could be anywhere, and `$name/link/file` could go
        // through a link this request makes.
        if rest.split('/').any(|part| part.contains(".."))
            || (rest.contains('/') && !self.planned_links.is_empty())
        {
            return Some(Reach::WritesOutside);
        }
        let mut candidates = vec![base.join(known)];
        if let Some(pattern) = rest.split('/').next().filter(|part| !part.is_empty()) {
            candidates.extend(matching_links(&base.join(known), pattern));
        }
        candidates.iter().find_map(|path| {
            let Some(resolved) = self.resolve(path) else {
                return Some(Reach::WritesOutside);
            };
            match resolved.strip_prefix(self.root) {
                // Only a path that names the temp folder itself may end there.
                Err(_)
                    if folder.is_some_and(|folder| resolved.starts_with(folder))
                        || scratch && resolved.to_str().is_some_and(is_scratch_path) =>
                {
                    resolved
                        .to_str()
                        .is_none_or(is_protected_file)
                        .then_some(Reach::WritesProtected)
                }
                Err(_) => Some(Reach::WritesOutside),
                Ok(inside) => inside
                    .to_str()
                    .is_none_or(is_protected_file)
                    .then_some(Reach::WritesProtected),
            }
        })
    }

    /// Reads are judged by name elsewhere, so only links are followed here.
    fn check_reads(&self, places: &[Place], operation: &Operation<'_>) -> Option<Reach> {
        operation.reads.iter().find_map(|target| {
            places.iter().find_map(|place| {
                let base = place.base_of(target)?;
                let (known, rest) = split_literal(target);
                let mut candidates = vec![base.join(known)];
                if let Some(pattern) = rest.split('/').next().filter(|part| !part.is_empty()) {
                    candidates.extend(matching_links(&base.join(known), pattern));
                }
                candidates.iter().find_map(|path| self.check_read(path))
            })
        })
    }

    fn check_read(&self, path: &Path) -> Option<Reach> {
        let resolved = self.resolve(path)?;
        let named = without_dots(path);
        if resolved == named {
            return None;
        }
        let inside = resolved.strip_prefix(self.root);
        let shown = inside.as_ref().map_or(resolved.as_path(), |path| *path);
        if shown.to_str().is_none_or(names_credentials) {
            return Some(Reach::ReadsCredentials);
        }
        let leaves_scratch = named.to_str().is_some_and(is_scratch_path)
            && !resolved.to_str().is_some_and(is_scratch_path);
        (inside.is_err() && (named.starts_with(self.root) || leaves_scratch))
            .then_some(Reach::ReadsOutside)
    }

    /// Remember what `ln -s` is about to create, so that a later part of the
    /// same request cannot use the link before it exists on disk.
    fn plan_links(&mut self, places: &[Place], operation: &Operation<'_>) {
        let symbolic = operation.arguments.iter().any(|argument| {
            *argument == "--symbolic"
                || (argument.starts_with('-')
                    && !argument.starts_with("--")
                    && argument.contains('s'))
        });
        if !symbolic {
            return;
        }
        let operands: Vec<&str> = operation
            .arguments
            .iter()
            .copied()
            .filter(|argument| !argument.starts_with('-'))
            .collect();
        let (sources, name) = match operands.as_slice() {
            [] => return,
            [source] => (std::slice::from_ref(source), None),
            [sources @ .., name] => (sources, Some(*name)),
        };
        for place in places {
            let Some(base) = place.path() else { continue };
            for source in sources {
                let target = if is_home_path(source) || !is_literal(source) {
                    PathBuf::from("/")
                } else {
                    PathBuf::from(source)
                };
                let file = Path::new(source).file_name().unwrap_or_default();
                let link = base.join(name.unwrap_or_default());
                // The last operand can be the link or the folder it goes to.
                for link in [link.join(file), link] {
                    if let Some(link) = self.resolve_parent(&link) {
                        self.planned_links.push((link, target.clone()));
                    }
                }
            }
        }
    }

    fn resolve_parent(&self, path: &Path) -> Option<PathBuf> {
        let name = path.file_name()?;
        Some(self.resolve(path.parent()?)?.join(name))
    }

    fn resolve(&self, path: &Path) -> Option<PathBuf> {
        follow_links(path, &self.planned_links)
    }
}

/// Where every word of the command would lead as a path right now, also below
/// every other word, as after a `cd`. Equal answers mean that no link changed.
pub(super) fn destinations(
    analysis: &CommandAnalysis,
    command: &str,
    cwd: &Path,
) -> Vec<Option<PathBuf>> {
    // Splitting the text as well finds redirect targets and `--name=path`.
    let mut words: Vec<&str> = command
        .split(|c: char| c.is_whitespace() || "'\"`=;&|<>(){}".contains(c))
        .collect();
    words.extend(
        analysis
            .simple_commands()
            .iter()
            .flat_map(|simple| simple.arguments.iter().map(String::as_str)),
    );
    words.retain(|word| !word.is_empty());
    words.sort_unstable();
    words.dedup();
    let mut bases = vec![cwd.to_path_buf()];
    bases.extend(words.iter().map(|word| cwd.join(word)));
    bases
        .iter()
        .flat_map(|base| words.iter().map(move |word| base.join(word)))
        .map(|path| follow_links(&path, &[]))
        .collect()
}

/// Follow every link in `path`, also when its end does not exist yet.
/// Returns `None` when the links go round in a circle.
fn follow_links(path: &Path, planned_links: &[(PathBuf, PathBuf)]) -> Option<PathBuf> {
    let mut resolved = PathBuf::new();
    let mut pending: Vec<OsString> = Vec::new();
    push_components(&mut pending, &mut resolved, path);
    let mut links = 0;
    while let Some(part) = pending.pop() {
        if part == ".." {
            resolved.pop();
            continue;
        }
        resolved.push(&part);
        let planned = planned_links
            .iter()
            .find(|(link, _)| *link == resolved)
            .map(|(_, target)| target.clone());
        if let Some(target) = planned.or_else(|| std::fs::read_link(&resolved).ok()) {
            links += 1;
            if links > MAX_LINKS {
                return None;
            }
            resolved.pop();
            push_components(&mut pending, &mut resolved, &target);
        }
    }
    Some(resolved)
}

/// Queue the parts of `path`, last one first. An absolute path starts over.
fn push_components(pending: &mut Vec<OsString>, resolved: &mut PathBuf, path: &Path) {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Prefix(drive) => *resolved = PathBuf::from(drive.as_os_str()),
            Component::RootDir => {
                // Only Windows has a drive, which a path from the root keeps.
                let drive = match resolved.components().next() {
                    Some(Component::Prefix(drive)) => PathBuf::from(drive.as_os_str()),
                    _ => PathBuf::new(),
                };
                *resolved = drive.join(component);
            }
            Component::CurDir => {}
            Component::ParentDir => parts.push(OsString::from("..")),
            Component::Normal(name) => parts.push(name.to_owned()),
        }
    }
    pending.extend(parts.into_iter().rev());
}

/// Take `.` and `..` out of a path without looking at the disk.
fn without_dots(path: &Path) -> PathBuf {
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                clean.pop();
            }
            component => clean.push(component),
        }
    }
    clean
}

fn is_literal(text: &str) -> bool {
    split_literal(text).1.is_empty()
}

/// Split a path in front of the first folder or file name the shell fills in.
fn split_literal(path: &str) -> (&str, &str) {
    let mut start = 0;
    for part in path.split_inclusive('/') {
        if part.contains(['$', '`', '*', '?', '[', '{']) || part.contains(SUBSTITUTION_PLACEHOLDER)
        {
            return path.split_at(start);
        }
        start += part.len();
    }
    (path, "")
}

/// Links in `folder` that a file name pattern can stand for.
fn matching_links(folder: &Path, pattern: &str) -> Vec<PathBuf> {
    if !pattern.contains(['*', '?', '[']) {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    // A pattern this library cannot read, braces included, may match anything.
    let pattern = (!pattern.contains(['{', '$', '`']))
        .then(|| glob::Pattern::new(pattern).ok())
        .flatten();
    entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_symlink()))
        .filter(|entry| {
            pattern.as_ref().is_none_or(|pattern| {
                entry
                    .file_name()
                    .to_str()
                    .is_none_or(|name| pattern.matches(name))
            })
        })
        .map(|entry| entry.path())
        .collect()
}

/// The top folder of the Git checkout that holds `path`.
fn repository_of(path: &Path) -> Option<&Path> {
    path.ancestors().find(|folder| folder.join(".git").exists())
}

#[cfg(test)]
mod path_tests {
    use super::*;

    #[test]
    fn a_resolved_path_without_links_stays_as_it_is() {
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path().canonicalize().unwrap();
        std::fs::write(folder.join("a.txt"), "").unwrap();
        for path in ["a.txt", "new/b.txt", "new/../a.txt"] {
            let expected = without_dots(&folder.join(path));
            let found = follow_links(&folder.join(path), &[]).unwrap();
            assert_eq!(found, expected, "{path}");
            assert!(found.starts_with(&folder), "{path}");
        }
        let outside = follow_links(&folder.join("../a.txt"), &[]).unwrap();
        assert!(!outside.starts_with(&folder));
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::tool::bash::command::analyze_command;
    use std::os::unix::fs::symlink;

    struct Project {
        _parent: tempfile::TempDir,
        root: PathBuf,
    }

    impl Project {
        fn new() -> Self {
            let parent = tempfile::tempdir().unwrap();
            let base = parent.path().canonicalize().unwrap();
            let root = base.join("project");
            std::fs::create_dir_all(root.join("src/deep")).unwrap();
            std::fs::create_dir_all(root.join("docs")).unwrap();
            std::fs::create_dir_all(base.join("other")).unwrap();
            std::fs::write(base.join("other/notes.txt"), "text").unwrap();
            for file in ["src/a.rs", "src/b.rs", ".env"] {
                std::fs::write(root.join(file), "text").unwrap();
            }
            symlink(base.join("other"), root.join("away")).unwrap();
            symlink("../other", root.join("away-relative")).unwrap();
            symlink("away", root.join("hop")).unwrap();
            symlink("src", root.join("near")).unwrap();
            symlink(".env", root.join("settings")).unwrap();
            symlink("loop-b", root.join("loop-a")).unwrap();
            symlink("loop-a", root.join("loop-b")).unwrap();
            symlink(base.join("other/new.txt"), root.join("dangling")).unwrap();
            Self {
                _parent: parent,
                root,
            }
        }

        fn reach(&self, command: &str) -> Option<Reach> {
            self.reach_in(command, Confinement::Open)
        }

        fn reach_in(&self, command: &str, confinement: Confinement) -> Option<Reach> {
            let analysis = analyze_command(command);
            reach(&analysis, command, &self.root, &self.root, confinement)
        }

        fn assert_all(&self, expected: Option<Reach>, commands: &[&str]) {
            for command in commands {
                assert_eq!(self.reach(command), expected, "{command}");
            }
        }
    }

    #[test]
    fn writes_are_followed_out_of_the_project() {
        Project::new().assert_all(
            Some(Reach::WritesOutside),
            &[
                "echo x > ../out.txt",
                "echo x >> ../out.txt",
                "make >& ../out.txt",
                "echo x > src/../../out.txt",
                "echo x > away/out.txt",
                "echo x > away-relative/out.txt",
                "echo x > hop/out.txt",
                "echo x > dangling",
                "echo x > loop-a",
                "echo x > near/../../out.txt",
                "echo x > $HOME/out.txt",
                "echo x > ${HOME}/out.txt",
                "echo x > $name/../../out.txt",
                "echo x > away/$name",
                "touch ../a ok",
                "mkdir -p ../dir",
                "cp src/a.rs away/",
                "cp -t ../ src/a.rs",
                "mv src/a.rs ../a.rs",
                "mv ../other/notes.txt src/",
                "echo x | tee src/ok ../out.txt",
                "sed -i s/a/b/ aw*",
                "sed -i s/a/b/ away/notes.txt",
                "sed -n 'w ../out.txt' src/a.rs",
                "sort -o ../out.txt src/a.rs",
                "uniq src/a.rs ../out.txt",
                "git worktree add ../tree",
                "git worktree add -b topic ../tree main",
                "git init ../new",
                "ln -s ../other up && echo x > up/out.txt",
                "ln -s ../other; echo x > other/out.txt",
                "ln -s /etc src && touch src/etc/hosts",
            ],
        );
    }

    #[test]
    fn commands_are_followed_into_other_folders() {
        let project = Project::new();
        project.assert_all(
            Some(Reach::RunsOutside),
            &[
                "cd .. && touch out.txt",
                "cd .. && git commit -m x",
                "cd ../other; cargo build",
                "cd ..; echo x > out.txt",
                "cd $(pwd)/../other && make",
                "cd \"$(pwd)/../other\" && make",
                "cd away && make",
                "cd && touch out.txt",
                "cd ~ && touch out.txt",
                "cd \"$HOME\" && touch out.txt",
                "cd \"$folder\" && make",
                "pushd .. && make",
                "git -C ../other commit -am x",
                "git -C .. -C other commit -am x",
                "git -c a.b=c -C ../other commit -am x",
                "make -C ../other",
                "make -C../other all",
                "make --directory=../other",
                "(cd ..; make)",
                "if true; then cd ..; fi; make",
                "ls | cd src; cd ..; make",
            ],
        );
        // The first `cd` may not have happened, so `..` may be outside.
        project.assert_all(
            Some(Reach::WritesOutside),
            &[
                "cd src | cat; echo x > ../out.txt",
                "cd missing; echo x > ../out.txt",
                "false && cd src; echo x > ../out.txt",
            ],
        );
    }

    #[test]
    fn protected_files_are_found_behind_links() {
        let project = Project::new();
        project.assert_all(
            Some(Reach::WritesProtected),
            &[
                "echo x > settings",
                "sed -i s/a/b/ settings",
                "echo x > .env",
                "cd src && echo x > ../.env",
                "echo x > .git/hooks/pre-commit",
                "ln -s .git g && echo x > g/config",
            ],
        );
        project.assert_all(
            Some(Reach::ReadsCredentials),
            &[
                "cat settings",
                "head -5 ./settings",
                "grep KEY settings",
                "wc -c < settings",
                "cd src && cat ../settings",
                "cat sett*",
                "grep -e KEY settings",
                "grep -A 3 KEY settings",
                "rg --files settings",
                "sed -n p settings",
                "ln -s .env x && cat x",
            ],
        );
        project.assert_all(
            Some(Reach::ReadsOutside),
            &["cat away/notes.txt", "rg text hop", "find away-relative"],
        );
    }

    #[test]
    fn work_inside_the_project_is_left_alone() {
        Project::new().assert_all(
            None,
            &[
                "echo x > out.txt",
                "echo x > ./src/../out.txt",
                "echo x > near/out.txt",
                "echo x > src/$name.txt",
                "echo x > \"$name\"",
                "cargo test > /dev/null 2>&1",
                "make 2>&1 | tail -5",
                "cp src/a.rs src/c.rs",
                "mv src/a.rs docs/",
                "sed -i s/a/b/ src/*.rs",
                "cd src && cp a.rs ../docs/",
                "cd src && cd .. && touch out.txt",
                "cd src; cp a.rs ../docs/",
                "cd src/deep && touch ../../out.txt",
                "cd src && cd - && make",
                "cd \"$(git rev-parse --show-toplevel)\" && cargo test",
                "cd src && cargo test | tail -5",
                "(cd src && make)",
                "mkdir -p build && cd build && touch ../out.txt",
                "for f in src/*.rs; do mv \"$f\" \"docs/x\"; done",
                "git -C src commit -m x",
                "make -C src",
                "git worktree add tree",
                "ln -s ../other up",
                "ln -s src code && echo x > code/a.rs",
                "cat near/a.rs",
                "cat src/a.rs",
                "cat ../other/notes.txt",
                "cd .. && ls",
                "git -C ../other status",
                "grep -rn settings src",
            ],
        );
    }

    #[test]
    fn variables_are_followed_to_their_files() {
        let project = Project::new();
        project.assert_all(
            Some(Reach::WritesOutside),
            &[
                "f=away/x; touch $f",
                "f=../x; touch \"$f\"",
                "f=src/x; f=away/x; touch $f",
                "D=away; echo x > ${D}/x",
                "a=aw; b=ay; touch $a$b/x",
            ],
        );
        project.assert_all(
            Some(Reach::RunsOutside),
            &[
                "D=away; cd $D && make",
                "D=..; cd \"$D\"; cargo test",
                // It is not certain that these have the value.
                "false && D=src; cd $D && make",
                "(D=src); cd $D && make",
                "D=src; read -r D < docs/x; cd $D && make",
                "D=src; unset D; cd $D && make",
                "D=src; D=docs; cd $D && make",
                "true | D=src; cd $D && make",
            ],
        );
        project.assert_all(Some(Reach::ReadsCredentials), &["f=settings; cat $f"]);
        project.assert_all(
            None,
            &[
                "f=src/x; touch $f",
                "D=src; cd $D && touch x",
                "D=src/deep\ncd \"$D\"\nmake",
            ],
        );
    }

    #[test]
    fn a_checkout_of_an_existing_file_discards_its_edits() {
        let project = Project::new();
        project.assert_all(
            Some(Reach::DiscardsEdits),
            &[
                "git checkout src",
                "git checkout src/a.rs",
                "git checkout -q src/a.rs",
                "git checkout dangling",
                "cd src && git checkout a.rs",
                "f=src/a.rs; git checkout $f",
                // The weightiest reason counts, wherever it is.
                "touch away/x; git checkout src",
            ],
        );
        project.assert_all(
            None,
            &["git checkout main", "git checkout -", "git checkout HEAD~1"],
        );
    }

    #[test]
    fn only_real_paths_in_the_temp_folder_are_scratch_files() {
        let project = Project::new();
        let scratch = tempfile::tempdir_in("/tmp").unwrap();
        let base = scratch.path().to_str().unwrap();
        symlink("/etc", scratch.path().join("up")).unwrap();
        symlink(project.root.join(".env"), scratch.path().join("env")).unwrap();
        symlink(project.root.join("src"), scratch.path().join("src")).unwrap();
        std::fs::write(scratch.path().join("log"), "text").unwrap();

        for command in [
            format!("echo x > {base}/new"),
            format!("cat {base}/log"),
            format!("cd src && cat {base}/log"),
            format!("echo x > {base}/src/x"),
            format!("D={base}; echo x > $D/new"),
        ] {
            assert_eq!(project.reach(&command), None, "{command}");
        }
        for (command, expected) in [
            (format!("echo x > {base}/up/hosts"), Reach::WritesOutside),
            (format!("cat {base}/up/hosts"), Reach::ReadsOutside),
            (format!("echo x > {base}/env"), Reach::WritesProtected),
            (format!("cat {base}/env"), Reach::ReadsCredentials),
        ] {
            assert_eq!(project.reach(&command), Some(expected), "{command}");
        }
    }

    #[test]
    fn an_offline_sandbox_makes_a_scratch_folder_a_place_to_work() {
        let project = Project::new();
        let scratch = tempfile::Builder::new()
            .prefix("bonsai-test-")
            .tempdir_in("/tmp")
            .unwrap();
        let base = scratch.path().to_str().unwrap();
        std::fs::create_dir(scratch.path().join("sub")).unwrap();
        symlink("/etc", scratch.path().join("up")).unwrap();
        symlink(&project.root, scratch.path().join("project")).unwrap();
        for command in [
            format!("cd {base} && make"),
            format!("cd {base} && touch a 'b c' && sh a"),
            format!("(cd {base} && make)"),
            format!("cd {base}; cd sub; make; cd ..; make"),
            format!("cd {base} && echo x > sub/../a"),
        ] {
            assert_eq!(
                project.reach_in(&command, Confinement::Offline),
                None,
                "{command}"
            );
            for confinement in [Confinement::Open, Confinement::Networked] {
                assert!(
                    project.reach_in(&command, confinement).is_some(),
                    "{command}"
                );
            }
        }
        for (command, expected) in [
            ("cd /tmp && make".to_string(), Reach::RunsOutside),
            ("cd /tmp/.X11-unix && make".to_string(), Reach::RunsOutside),
            (format!("cd {base}/.. && make"), Reach::RunsOutside),
            (format!("cd {base} && cd .. && make"), Reach::RunsOutside),
            (format!("cd {base}/up && make"), Reach::RunsOutside),
            (format!("cd {base} && echo x > ../a"), Reach::WritesOutside),
            (
                format!("cd {base} && echo x > up/hosts"),
                Reach::WritesOutside,
            ),
            (
                format!("cd {base} && echo x > project/.env"),
                Reach::WritesProtected,
            ),
            (
                format!("cd {base} && ln -s /etc new && echo x > new/hosts"),
                Reach::WritesOutside,
            ),
            // The project of this test lies in the temp folder as well.
            ("cd .. && make".to_string(), Reach::RunsOutside),
            (
                format!("cd {} && make", project.root.parent().unwrap().display()),
                Reach::RunsOutside,
            ),
        ] {
            assert_eq!(
                project.reach_in(&command, Confinement::Offline),
                Some(expected),
                "{command}"
            );
        }
    }

    #[test]
    fn a_checkout_above_the_project_is_outside() {
        let project = Project::new();
        std::fs::create_dir(project.root.parent().unwrap().join(".git")).unwrap();
        assert_eq!(
            project.reach("cd \"$(git rev-parse --show-toplevel)\" && make"),
            Some(Reach::RunsOutside)
        );
    }
}
