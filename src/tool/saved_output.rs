//! Command output too long for the chat, kept in the project so the agent and
//! the user can still read all of it.

use std::io::Read;
use std::path::Path;

/// Folder of the saved files, relative to the project.
pub(crate) const FOLDER: &str = ".bonsai/tool-output";

/// Keeps the folder out of Git without touching the project's own rules, so
/// no status, diff, commit or merge mistakes these files for project work.
pub(crate) const IGNORE_FILE: &str = ".bonsai/tool-output/.gitignore";
pub(crate) const IGNORE_RULES: &str = "# Long command output saved by bonsai.\n*\n";

/// Most bytes returned to a reader at once.
const MAX_READ_BYTES: u64 = 4 * 1024 * 1024;
/// Left out before a cut. A secret the cut runs through, up to a whole
/// private key, no longer looks like one and would not be masked.
const CUT_MARGIN: usize = 8 * 1024;

/// Is this the name of a file Bonsai saves command output in?
pub(crate) fn is_file_name(name: &str) -> bool {
    let Some(stamp) = name
        .strip_prefix("bash_")
        .and_then(|name| name.strip_suffix(".txt"))
    else {
        return false;
    };
    let fields = stamp.split('_').collect::<Vec<_>>();
    (1..=3).contains(&fields.len())
        && fields
            .iter()
            .all(|field| !field.is_empty() && field.bytes().all(|byte| byte.is_ascii_digit()))
}

/// Saved output prepared for display.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SavedOutput {
    /// Without terminal controls, and with secrets masked.
    pub(crate) text: String,
    /// Later lines were left out.
    pub(crate) truncated: bool,
}

/// Read one saved file below `root` without following links. `None` when it is
/// no longer there.
pub(crate) fn read(root: &Path, name: &str) -> Option<SavedOutput> {
    read_up_to(root, name, MAX_READ_BYTES, CUT_MARGIN)
}

fn read_up_to(root: &Path, name: &str, limit: u64, margin: usize) -> Option<SavedOutput> {
    if !is_file_name(name) {
        return None;
    }
    let root = root.canonicalize().ok()?;
    let file = crate::agent::open_project_file(&root, &root.join(FOLDER).join(name)).ok()?;
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes).ok()?;
    let truncated = bytes.len() as u64 > limit;
    let mut text = crate::session_export::sanitize(&String::from_utf8_lossy(&bytes));
    if truncated {
        let end = text.floor_char_boundary(text.len().saturating_sub(margin));
        // One enormous line has no better place to end.
        let end = text[..end].rfind('\n').map_or(end, |line| line + 1);
        text.truncate(end);
    }
    Some(SavedOutput { text, truncated })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAME: &str = "bash_1798703387_402681000_0.txt";

    #[test]
    fn reading_masks_secrets_and_ends_on_a_whole_line() {
        let project = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(project.path().join(FOLDER)).unwrap();
        let text = "\u{1b}[32mok\u{1b}[0m\nAuthorization: Bearer abcdefghijklmnopqrstuvwxyz\n";
        std::fs::write(project.path().join(FOLDER).join(NAME), text).unwrap();

        let all = read(project.path(), NAME).unwrap();
        assert!(!all.truncated);
        assert!(all.text.starts_with("ok\n"), "{}", all.text);
        assert!(!all.text.contains("abcdefghijklmnopqrstuvwxyz"));

        // The cut leaves half a token, which the pattern no longer matches.
        let part = read_up_to(project.path(), NAME, 40, 20).unwrap();
        assert_eq!((part.text.as_str(), part.truncated), ("ok\n", true));

        std::fs::write(project.path().join(FOLDER).join(NAME), "é".repeat(100)).unwrap();
        let line = read_up_to(project.path(), NAME, 100, 11).unwrap();
        assert_eq!((line.text, line.truncated), ("é".repeat(46), true));
        assert_eq!(read(project.path(), "bash_1_2_3.txt"), None);
    }

    #[cfg(unix)]
    #[test]
    fn reading_stays_inside_the_folder() {
        let project = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join(NAME), "outside").unwrap();
        for name in ["../../key.txt", ".gitignore", "bash_.txt", "bash_1/2.txt"] {
            assert_eq!(read(project.path(), name), None, "{name}");
        }
        std::fs::create_dir_all(project.path().join(FOLDER)).unwrap();
        let link = project.path().join(FOLDER).join(NAME);
        std::os::unix::fs::symlink(outside.path().join(NAME), &link).unwrap();
        assert_eq!(read(project.path(), NAME), None);
        std::fs::remove_dir_all(project.path().join(FOLDER)).unwrap();
        std::os::unix::fs::symlink(outside.path(), project.path().join(FOLDER)).unwrap();
        assert_eq!(read(project.path(), NAME), None);
    }
}
