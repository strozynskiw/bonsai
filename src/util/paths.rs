//! Paths as people, models and the shell write them.
//!
//! Only Windows needs a translation: a resolved path starts with `\\?\` there,
//! and Git's Bash writes `C:\shop` as `/c/shop`.

use std::path::{Path, PathBuf};

/// `path` without the `\\?\` that Windows puts in front of a resolved path.
/// Few programs accept it as a folder to work in.
pub(crate) fn plain(path: &Path) -> PathBuf {
    if cfg!(windows)
        && let Some(short) = path.to_str().and_then(|path| path.strip_prefix(r"\\?\"))
        && starts_with_drive(short)
    {
        return PathBuf::from(short);
    }
    path.to_path_buf()
}

/// `path` to show, with `/` on every system.
pub(crate) fn shown(path: &Path) -> PathBuf {
    if !cfg!(windows) {
        return path.to_path_buf();
    }
    PathBuf::from(plain(path).to_string_lossy().replace('\\', "/"))
}

/// The folder or file that `path` names in a shell command.
pub(crate) fn from_shell(path: &str) -> PathBuf {
    if cfg!(windows)
        && let Some(full) = from_git_bash(path)
    {
        return PathBuf::from(full);
    }
    PathBuf::from(path)
}

/// `/c/shop` as `c:/shop`. `None` for anything that names no drive.
fn from_git_bash(path: &str) -> Option<String> {
    let rest = path.strip_prefix('/')?;
    let (drive, below) = rest.split_once('/').unwrap_or((rest, ""));
    (drive.len() == 1 && drive.as_bytes()[0].is_ascii_alphabetic())
        .then(|| format!("{drive}:/{below}"))
}

/// Whether `path` names a Windows drive, such as `C:/shop` or `C:\shop`.
pub(crate) fn starts_with_drive(path: &str) -> bool {
    matches!(path.as_bytes(), [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic())
}

/// Whether both name the same folder, even if they are written differently.
pub(crate) fn same_folder(left: &Path, right: &Path) -> bool {
    left == right
        || matches!((left.canonicalize(), right.canonicalize()), (Ok(left), Ok(right)) if left == right)
}

/// Every way to write `path`, in a fixed order. One, except on Windows.
pub(crate) fn spellings(path: &Path) -> Vec<String> {
    let given = path.to_string_lossy().into_owned();
    if !cfg!(windows) {
        return vec![given];
    }
    let plain = plain(path).to_string_lossy().replace('/', r"\");
    let shown = shown(path).to_string_lossy().into_owned();
    vec![format!(r"\\?\{plain}"), plain, shown, in_shell(path)]
}

/// `path` as `pwd` prints it.
pub(crate) fn in_shell(path: &Path) -> String {
    let path = shown(path).display().to_string();
    match path.split_once(":/") {
        Some((drive, below)) if cfg!(windows) => {
            format!("/{}/{below}", drive.to_ascii_lowercase())
        }
        _ => path,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drives_are_recognised_in_both_spellings() {
        for path in ["C:/shop", r"d:\shop", "C:/"] {
            assert!(starts_with_drive(path), "{path}");
        }
        for path in ["src/a.rs", "/c/shop", "HEAD:/a", "C:", "1:/a", ""] {
            assert!(!starts_with_drive(path), "{path}");
        }
        assert_eq!(from_git_bash("/c/shop/a").as_deref(), Some("c:/shop/a"));
        assert_eq!(from_git_bash("/c").as_deref(), Some("c:/"));
        for path in ["/etc/passwd", "c/shop", "/", "//server/share", "/1/a"] {
            assert_eq!(from_git_bash(path), None, "{path}");
        }
    }

    #[test]
    fn a_resolved_folder_survives_the_way_through_the_shell() {
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path().canonicalize().unwrap();
        let back = from_shell(&in_shell(&folder));
        assert_eq!(back.canonicalize().unwrap(), folder);
        assert_eq!(plain(&folder).canonicalize().unwrap(), folder);
        assert!(same_folder(&plain(&folder), &folder));
        assert!(!same_folder(folder.parent().unwrap(), &folder));
        assert!(!shown(&folder).display().to_string().contains(r"\\?\"));
    }
}
