//! Opening files for a checkpoint on Windows; `secure_fs` does it on Unix.

use std::fs::{File, Metadata, OpenOptions};
use std::io::ErrorKind;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use anyhow::{Context, Result, ensure};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
};

/// Links, junctions and cloud placeholders.
fn redirects(metadata: &Metadata) -> bool {
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// Open a regular file beneath the checkpoint root without following links.
///
/// # Errors
///
/// Fails if a folder on the way or the file itself is a link, or on I/O errors.
pub(crate) fn open_checkpoint_file(
    project_root: &Path,
    relative_path: &Path,
) -> Result<Option<File>> {
    let mut folder = project_root.to_path_buf();
    for part in relative_path.parent().into_iter().flatten() {
        folder.push(part);
        match std::fs::symlink_metadata(&folder) {
            Ok(metadata) => ensure!(
                metadata.is_dir() && !redirects(&metadata),
                "{} is not a plain folder",
                folder.display()
            ),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("failed to open checkpoint folder"),
        }
    }
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(project_root.join(relative_path))
    {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("failed to open checkpoint file"),
    };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && !redirects(&metadata),
        "{} is not a regular file",
        relative_path.display()
    );
    Ok(Some(file))
}
