//! Folders outside the project that the user opened for reading.
//!
//! Only the reading tools look here. Writing, the shell, trust and project
//! instructions stay bound to the project itself.

use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};

use thiserror::Error;

use crate::tool::risk::names_credentials;
use crate::util::paths::shown;

/// A larger folder is only looked at in part, so typing stays quick.
const MAX_SUGGESTED_ENTRIES: usize = 1_000;

/// Why a folder cannot be opened for reading.
#[derive(Debug, Error, PartialEq, Eq)]
pub(crate) enum ReadFolderError {
    #[error("No folder at {0}.")]
    Missing(String),
    #[error("{0} is not a folder.")]
    NotAFolder(PathBuf),
    #[error("{0} is part of this project, which can be read already.")]
    InsideProject(PathBuf),
    #[error("{0} contains this project or your home folder. Name the folder you need inside it.")]
    TooWide(PathBuf),
    #[error("{0} holds credentials or Bonsai's own data and cannot be opened.")]
    Private(PathBuf),
    #[error("The name of this folder has characters that cannot be shown safely.")]
    UnsafeName,
}

/// What adding a folder did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Opened {
    New(PathBuf),
    /// Readable before, through this folder.
    Already(PathBuf),
}

/// The places a session belongs to, which decide what may be added.
#[derive(Debug, Clone, Default)]
pub(crate) struct SessionPlaces {
    /// The folder the tools work in. In a worktree session this is the copy.
    pub(crate) workspace: PathBuf,
    /// The project the user started in. Relative folders start here.
    pub(crate) project: PathBuf,
    /// Bonsai's own data.
    pub(crate) state: PathBuf,
}

/// The folders one session may read besides its project. Clones share one list.
#[derive(Debug, Clone, Default)]
pub(crate) struct ReadFolders {
    places: Arc<SessionPlaces>,
    lists: Arc<RwLock<Lists>>,
}

#[derive(Debug, Default)]
struct Lists {
    /// Named when the program started, so they outlast a change of session.
    launched: Vec<PathBuf>,
    /// Added in the current session and saved with it.
    added: Vec<PathBuf>,
}

impl ReadFolders {
    /// `launched` are the folders named with `--add-dir`.
    ///
    /// # Errors
    ///
    /// Returns an error when one of them cannot be opened.
    pub(crate) fn new(
        places: SessionPlaces,
        launched: &[String],
    ) -> std::result::Result<Self, ReadFolderError> {
        let folders = Self {
            places: Arc::new(SessionPlaces {
                workspace: canonical(places.workspace),
                project: canonical(places.project),
                state: canonical(places.state),
            }),
            lists: Arc::default(),
        };
        for raw in launched {
            let folder = folders.check(raw)?;
            open(&mut folders.write().launched, folder);
        }
        Ok(folders)
    }

    /// Open the folder `raw` for the rest of this session.
    ///
    /// # Errors
    ///
    /// Returns an error when the folder is missing, private, or overlaps the
    /// project.
    pub(crate) fn add(&self, raw: &str) -> std::result::Result<Opened, ReadFolderError> {
        let folder = self.check(raw)?;
        if let Some(existing) = self.containing(&folder) {
            return Ok(Opened::Already(existing));
        }
        open(&mut self.write().added, folder.clone());
        Ok(Opened::New(folder))
    }

    /// Close a folder again. It may be gone from disk by now.
    pub(crate) fn remove(&self, raw: &str) -> Option<PathBuf> {
        let named = self.path_of(raw);
        let folder = named.canonicalize().unwrap_or(named);
        let mut lists = self.write();
        let Lists { launched, added } = &mut *lists;
        for list in [launched, added] {
            if let Some(index) = list.iter().position(|open| *open == folder) {
                return Some(list.remove(index));
            }
        }
        None
    }

    /// Every folder that is open, in the order they were opened.
    pub(crate) fn list(&self) -> Vec<PathBuf> {
        let lists = self.read();
        lists.launched.iter().chain(&lists.added).cloned().collect()
    }

    /// The folders that belong to the saved session.
    pub(crate) fn added(&self) -> Vec<PathBuf> {
        self.read().added.clone()
    }

    /// Switch to the folders of another session. A folder that moved or was
    /// replaced by a link since then is left out.
    pub(crate) fn restore(&self, saved: &[PathBuf]) {
        let mut added = Vec::new();
        for folder in saved {
            match self.check(&folder.to_string_lossy()) {
                Ok(found) if found == *folder => open(&mut added, found),
                _ => tracing::warn!(folder = %folder.display(), "a saved folder is not available"),
            }
        }
        self.write().added = added;
    }

    /// The open folder that holds `path`, which has to be canonical.
    pub(crate) fn containing(&self, path: &Path) -> Option<PathBuf> {
        let lists = self.read();
        lists
            .launched
            .iter()
            .chain(&lists.added)
            .find(|folder| path.starts_with(folder))
            .cloned()
    }

    /// The folder `raw` names, when it is open or part of an open one.
    pub(crate) fn opened(&self, raw: &str) -> Option<PathBuf> {
        let folder = self.path_of(raw).canonicalize().ok()?;
        (folder.is_dir() && self.containing(&folder).is_some()).then_some(folder)
    }

    /// What a task may read besides its own files when it works in `folder`:
    /// the project, and the other open folders.
    pub(crate) fn seen_from(&self, folder: &Path) -> Self {
        let mut open = vec![self.places.workspace.clone()];
        open.extend(self.list());
        open.retain(|other| !other.starts_with(folder) && !folder.starts_with(other));
        Self {
            places: Arc::new(SessionPlaces {
                workspace: folder.to_owned(),
                project: folder.to_owned(),
                state: self.places.state.clone(),
            }),
            lists: Arc::new(RwLock::new(Lists {
                launched: open,
                added: Vec::new(),
            })),
        }
    }

    /// Folders that continue what was typed. A bare name means the folders next
    /// to the project.
    pub(crate) fn suggestions(&self, typed: &str) -> Vec<String> {
        let (parent, name) = match typed.rsplit_once('/') {
            Some((parent, name)) => (format!("{parent}/"), name),
            None if typed.starts_with(['.', '~']) => return Vec::new(),
            None => ("../".to_string(), typed),
        };
        let Ok(entries) = std::fs::read_dir(self.path_of(&parent)) else {
            return Vec::new();
        };
        let mut folders: Vec<String> = entries
            .take(MAX_SUGGESTED_ENTRIES)
            .filter_map(std::result::Result::ok)
            .filter(|entry| entry.path().is_dir())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|folder| folder.starts_with(name))
            .filter(|folder| !folder.starts_with('.') || name.starts_with('.'))
            .map(|folder| format!("{parent}{folder}"))
            .filter(|folder| self.check(folder).is_ok())
            .collect();
        folders.sort();
        folders
    }

    fn path_of(&self, raw: &str) -> PathBuf {
        let raw = super::normalize_path_arg(raw);
        let raw = raw.trim();
        if let Some(home) = crate::sandbox::home_dir() {
            if raw == "~" {
                return home;
            }
            if let Some(rest) = raw.strip_prefix("~/") {
                return home.join(rest);
            }
        }
        self.places.project.join(raw)
    }

    fn check(&self, raw: &str) -> std::result::Result<PathBuf, ReadFolderError> {
        let named = self.path_of(raw);
        // The model is told these names, so they must not carry extra lines.
        let safe = |path: &Path| {
            path.to_str()
                .is_some_and(|text| !text.chars().any(char::is_control))
        };
        if !safe(&named) {
            return Err(ReadFolderError::UnsafeName);
        }
        let folder = named
            .canonicalize()
            .map_err(|_| ReadFolderError::Missing(named.display().to_string()))?;
        if !safe(&folder) {
            return Err(ReadFolderError::UnsafeName);
        }
        if !folder.is_dir() {
            return Err(ReadFolderError::NotAFolder(folder));
        }
        let SessionPlaces {
            workspace,
            project,
            state,
        } = &*self.places;
        if folder.starts_with(workspace) || folder.starts_with(project) {
            return Err(ReadFolderError::InsideProject(folder));
        }
        let holds = |place: &Path| place.starts_with(&folder);
        if holds(workspace)
            || holds(project)
            || crate::sandbox::home_dir().is_some_and(|home| holds(&home))
        {
            return Err(ReadFolderError::TooWide(folder));
        }
        // The credential check of the tools looks only below the folder.
        if folder.starts_with(state)
            || holds(state)
            || names_credentials(&shown(&folder).to_string_lossy().to_ascii_lowercase())
        {
            return Err(ReadFolderError::Private(folder));
        }
        Ok(folder)
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, Lists> {
        self.lists.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, Lists> {
        self.lists.write().unwrap_or_else(PoisonError::into_inner)
    }
}

fn canonical(path: PathBuf) -> PathBuf {
    path.canonicalize().unwrap_or(path)
}

/// A wider folder replaces the ones inside it.
fn open(list: &mut Vec<PathBuf>, folder: PathBuf) {
    if list.iter().any(|open| folder.starts_with(open)) {
        return;
    }
    list.retain(|open| !open.starts_with(&folder));
    list.push(folder);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::glob::GlobTool;
    use crate::tool::grep::GrepTool;
    use crate::tool::symbol_search::SymbolSearchTool;
    use crate::tool::test_utils::TestFixture;
    use crate::tool::{ReadTool, Tool, ToolOutput};
    use serde_json::json;

    /// A project `app` with the folders `web` and `web-old` next to it.
    struct Places {
        base: tempfile::TempDir,
        folders: ReadFolders,
    }

    impl Places {
        fn new() -> Self {
            let base = tempfile::tempdir().unwrap();
            for folder in [
                "app/src",
                "copy",
                "state",
                "web/src",
                "web-old",
                ".ssh/keys",
            ] {
                std::fs::create_dir_all(base.path().join(folder)).unwrap();
            }
            for (file, text) in [
                ("app/src/lib.rs", "pub fn app() {}\n"),
                ("web/src/lib.rs", "pub fn shop_page() {}\n"),
                ("web/.env", "TOKEN=shop_page\n"),
                ("web-old/lib.rs", "pub fn shop_page() {}\n"),
            ] {
                std::fs::write(base.path().join(file), text).unwrap();
            }
            let folders = ReadFolders::new(
                SessionPlaces {
                    workspace: base.path().join("copy"),
                    project: base.path().join("app"),
                    state: base.path().join("state"),
                },
                &[],
            )
            .unwrap();
            Self { base, folders }
        }

        fn path(&self, name: &str) -> PathBuf {
            self.base.path().canonicalize().unwrap().join(name)
        }
    }

    #[test]
    fn only_a_separate_folder_can_be_opened() {
        let places = Places::new();
        let add = |raw: &str| places.folders.add(raw);
        assert_eq!(add("../web"), Ok(Opened::New(places.path("web"))));
        assert_eq!(add("../web/src"), Ok(Opened::Already(places.path("web"))));
        assert!(matches!(add("src"), Err(ReadFolderError::InsideProject(_))));
        assert!(matches!(
            add("../copy"),
            Err(ReadFolderError::InsideProject(_))
        ));
        assert!(matches!(add(".."), Err(ReadFolderError::TooWide(_))));
        assert!(matches!(add("/"), Err(ReadFolderError::TooWide(_))));
        assert!(matches!(add("~"), Err(ReadFolderError::TooWide(_))));
        assert!(matches!(add("../state"), Err(ReadFolderError::Private(_))));
        assert!(matches!(
            add("../.ssh/keys"),
            Err(ReadFolderError::Private(_))
        ));
        assert!(matches!(add("../none"), Err(ReadFolderError::Missing(_))));
        assert!(matches!(
            add("../web/src/lib.rs"),
            Err(ReadFolderError::NotAFolder(_))
        ));
        assert_eq!(places.folders.list(), [places.path("web")]);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_judged_by_where_it_leads() {
        let places = Places::new();
        for (link, target) in [("keys", ".ssh/keys"), ("shop", "web")] {
            std::os::unix::fs::symlink(places.path(target), places.path(link)).unwrap();
        }
        assert!(matches!(
            places.folders.add("../keys"),
            Err(ReadFolderError::Private(_))
        ));
        assert_eq!(
            places.folders.add("../shop"),
            Ok(Opened::New(places.path("web")))
        );
        std::fs::create_dir(places.path("two\nlines")).unwrap();
        assert_eq!(
            places.folders.add("../two\nlines"),
            Err(ReadFolderError::UnsafeName)
        );
    }

    #[test]
    fn suggestions_name_only_folders_that_can_be_opened() {
        let places = Places::new();
        for (typed, expected) in [
            ("", vec!["../web", "../web-old"]),
            ("web-", vec!["../web-old"]),
            ("../w", vec!["../web", "../web-old"]),
            ("../web/", vec!["../web/src"]),
            ("../.s", vec![]),
            ("..", vec![]),
            ("../none/", vec![]),
        ] {
            assert_eq!(places.folders.suggestions(typed), expected, "{typed:?}");
        }
    }

    #[test]
    fn a_wider_folder_replaces_the_ones_inside_it() {
        let places = Places::new();
        places.folders.add("../web/src").unwrap();
        places.folders.add("../web-old").unwrap();
        places.folders.add("../web").unwrap();
        assert_eq!(
            places.folders.list(),
            [places.path("web-old"), places.path("web")]
        );
        assert_eq!(places.folders.remove("../web"), Some(places.path("web")));
        assert_eq!(places.folders.remove("../web"), None);
        // The names share a beginning, not a folder.
        assert_eq!(places.folders.containing(&places.path("web/src")), None);
    }

    #[test]
    fn another_session_brings_its_own_folders() {
        let places = Places::new();
        let folders = ReadFolders::new(
            (*places.folders.places).clone(),
            &[places.path("web-old").display().to_string()],
        )
        .unwrap();
        folders.add("../web").unwrap();
        assert_eq!(folders.added(), [places.path("web")]);

        folders.restore(&[
            places.path("web/src"),
            places.path("gone"),
            places.path("app"),
        ]);
        assert_eq!(
            folders.list(),
            [places.path("web-old"), places.path("web/src")]
        );
        folders.restore(&[]);
        assert_eq!(folders.list(), [places.path("web-old")]);
    }

    fn text(output: ToolOutput) -> String {
        match output {
            ToolOutput::Text(text) => text,
            other => format!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn the_reading_tools_see_an_open_folder_under_its_full_path() {
        let places = Places::new();
        let root = places.path("app");
        let web = places.path("web");
        let file = web.join("src/lib.rs");
        let tracker = crate::tool::ReadTracker::new();
        let tools: Vec<(Box<dyn Tool>, serde_json::Value)> = vec![
            (
                Box::new(
                    ReadTool::new(root.clone(), tracker.clone())
                        .with_folders(places.folders.clone()),
                ),
                json!({"path": file}),
            ),
            (
                Box::new(
                    GrepTool::new(root.clone(), tracker.clone())
                        .with_folders(places.folders.clone()),
                ),
                json!({"pattern": "shop_page", "path": web, "mode": "content"}),
            ),
            (
                Box::new(GlobTool::new(root.clone()).with_folders(places.folders.clone())),
                json!({"pattern": "**/*.rs", "path": web}),
            ),
            (
                Box::new(SymbolSearchTool::new(root).with_folders(places.folders.clone())),
                json!({"query": "shop_page", "path": web}),
            ),
        ];
        for (tool, args) in &tools {
            let error = tool.execute(args.clone()).await.unwrap_err().to_string();
            assert!(error.contains("/add-dir"), "{}: {error}", tool.name());
        }
        places.folders.add("../web").unwrap();
        for (tool, args) in &tools {
            let shown = text(tool.execute(args.clone()).await.unwrap());
            if tool.name() == "read" {
                assert!(shown.contains("shop_page"), "{shown}");
            } else {
                assert!(
                    shown.contains(&crate::util::paths::shown(&file).display().to_string()),
                    "{}: {shown}",
                    tool.name()
                );
            }
            assert!(!shown.contains("TOKEN"), "{}: {shown}", tool.name());
        }
        // Nobody can be asked here, so its credential file stays closed.
        let error = tools[0]
            .0
            .execute(json!({"path": web.join(".env")}))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("credential"), "{error}");
        places.folders.remove("../web").unwrap();
        for (tool, args) in &tools {
            assert!(tool.execute(args.clone()).await.is_err(), "{}", tool.name());
        }
    }

    #[tokio::test]
    async fn writing_stays_in_the_project() {
        let fixture = TestFixture::new();
        let places = Places::new();
        places.folders.add("../web").unwrap();
        let file = places.path("web/src/lib.rs").display().to_string();
        let resolver =
            crate::tool::ProjectPathResolver::new(&fixture.project_root).folders(&places.folders);
        assert!(resolver.resolve_existing(&file).is_ok());
        assert!(resolver.resolve(&file).is_err());
    }
}
