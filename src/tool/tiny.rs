//! Short definitions of the four tools of the tiny mode.
//!
//! Only what the model is told changes. Calls run through the same tools, so
//! permissions, the sandbox and read-before-edit stay as they are, and an
//! argument that is not listed here still works.

use super::Tool;

/// The tools of the tiny mode, in the order they are advertised.
pub(crate) const TOOLS: [&str; 4] = ["read", "write", "edit", "bash"];

struct Definition {
    description: &'static str,
    fields: &'static [(&'static str, &'static str)],
    required: &'static [&'static str],
}

fn definition(name: &str) -> Option<Definition> {
    Some(match name {
        "read" => Definition {
            description: "Read a file or list a folder.",
            fields: &[
                ("path", "File or folder"),
                ("offset", "First line"),
                ("limit", "Number of lines"),
            ],
            required: &["path"],
        },
        "write" => Definition {
            description: "Create a file. Read an existing file before replacing it.",
            fields: &[("path", "File"), ("content", "Full text")],
            required: &["path", "content"],
        },
        "edit" => Definition {
            description: "Replace text in a file you have read.",
            fields: &[
                ("path", "File"),
                ("old_string", "Exact current text"),
                ("new_string", "New text"),
            ],
            required: &["path", "old_string", "new_string"],
        },
        "bash" => Definition {
            description: "Run a shell command in the project folder.",
            fields: &[
                ("command", "Command"),
                ("timeout", "Seconds"),
                ("escape_sandbox", "Ask to run outside the sandbox"),
            ],
            required: &["command"],
        },
        _ => return None,
    })
}

/// The short description and schema of `tool`, if it has them.
pub(super) fn shorten(tool: &dyn Tool) -> Option<(&'static str, serde_json::Value)> {
    let short = definition(tool.name())?;
    let mut schema = tool.parameters_schema();
    let fields = schema.get_mut("properties")?.as_object_mut()?;
    fields.retain(|name, _| short.fields.iter().any(|(kept, _)| kept == name));
    for (name, help) in short.fields {
        if let Some(field) = fields.get_mut(*name) {
            field["description"] = (*help).into();
        }
    }
    schema["required"] = short.required.into();
    Some((short.description, schema))
}
