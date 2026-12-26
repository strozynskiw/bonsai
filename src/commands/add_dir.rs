//! `/add-dir`: folders outside the project that the session may read.

use crate::tool::{Opened, ReadFolders};

const ADD_DIR_USAGE: &str = "Usage: /add-dir [<folder>|remove <folder>]";

#[derive(Debug, Clone, PartialEq, Eq)]
enum AddDirRequest<'a> {
    List,
    Add(&'a str),
    Remove(&'a str),
}

/// The folder is the rest of the line, so its name can have spaces.
fn parse(input: &str) -> Result<AddDirRequest<'_>, String> {
    let rest = input
        .trim()
        .strip_prefix("/add-dir")
        .filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
        .ok_or(ADD_DIR_USAGE)?
        .trim();
    let (word, folder) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    match (word, folder.trim()) {
        ("", _) => Ok(AddDirRequest::List),
        ("remove", "") => Err(ADD_DIR_USAGE.to_string()),
        ("remove", folder) => Ok(AddDirRequest::Remove(folder)),
        _ => Ok(AddDirRequest::Add(rest)),
    }
}

/// Carry out the command on the folders of a session and return what to show.
///
/// # Errors
///
/// Returns the text to show when nothing was changed.
pub(crate) fn add_dir(input: &str, folders: &ReadFolders) -> Result<String, String> {
    match parse(input)? {
        AddDirRequest::List => Ok(listing(folders)),
        AddDirRequest::Add(folder) => {
            match folders.add(folder).map_err(|error| error.to_string())? {
                Opened::New(folder) => Ok(format!(
                    "Opened `{}` for reading. Bonsai can search and read there, not edit.",
                    folder.display()
                )),
                Opened::Already(folder) => Ok(format!("`{}` is open already.", folder.display())),
            }
        }
        AddDirRequest::Remove(folder) => folders
            .remove(folder)
            .map(|folder| {
                format!(
                    "Closed `{}`. What was read there stays in the conversation.",
                    folder.display()
                )
            })
            .ok_or_else(|| format!("`{folder}` is not open. `/add-dir` lists the open folders.")),
    }
}

fn listing(folders: &ReadFolders) -> String {
    let open = folders.list();
    if open.is_empty() {
        return "No folder outside the project is open. `/add-dir <folder>` opens one for reading."
            .to_string();
    }
    let open = open
        .iter()
        .map(|folder| format!("- `{}`", folder.display()))
        .collect::<Vec<_>>()
        .join("\n");
    format!("Open for reading:\n\n{open}\n\n`/add-dir remove <folder>` closes one.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_answer_says_what_is_open_now() {
        let base = tempfile::tempdir().unwrap();
        for folder in ["app", "api"] {
            std::fs::create_dir(base.path().join(folder)).unwrap();
        }
        let places = crate::tool::SessionPlaces {
            workspace: base.path().join("app"),
            project: base.path().join("app"),
            state: base.path().join("state"),
        };
        let folders = ReadFolders::new(places, &[]).unwrap();
        let api = base.path().canonicalize().unwrap().join("api");
        let api = api.display();
        for (input, expected) in [
            (
                "/add-dir",
                "No folder outside the project is open.".to_string(),
            ),
            ("/add-dir ../api", format!("Opened `{api}` for reading.")),
            ("/add-dir ../api", format!("`{api}` is open already.")),
            ("/add-dir", format!("Open for reading:\n\n- `{api}`\n\n")),
            ("/add-dir remove ../api", format!("Closed `{api}`.")),
        ] {
            let answer = add_dir(input, &folders).unwrap();
            assert!(answer.starts_with(&expected), "{input}: {answer}");
        }
        for input in ["/add-dir remove ../api", "/add-dir ../gone", "/add-dir .."] {
            assert!(add_dir(input, &folders).is_err(), "{input}");
        }
    }

    #[test]
    fn the_rest_of_the_line_is_the_folder() {
        for (input, expected) in [
            ("/add-dir", AddDirRequest::List),
            (" /add-dir  ", AddDirRequest::List),
            ("/add-dir ../web", AddDirRequest::Add("../web")),
            ("/add-dir ../my shop", AddDirRequest::Add("../my shop")),
            ("/add-dir ./remove", AddDirRequest::Add("./remove")),
            (
                "/add-dir remove ../my shop",
                AddDirRequest::Remove("../my shop"),
            ),
        ] {
            assert_eq!(parse(input), Ok(expected), "{input}");
        }
        for input in ["/add-dir remove", "/add-dirs ../web"] {
            assert!(parse(input).is_err(), "{input}");
        }
    }
}
