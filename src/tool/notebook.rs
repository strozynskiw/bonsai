//! Jupyter notebooks as plain text.
//!
//! A notebook is JSON with escaped source lines and often megabytes of images.
//! The model reads and edits it as text instead:
//!
//! ```text
//! # %% cell 1 [markdown]
//! # Sales
//! # %% cell 2 [code]
//! df.describe()
//! # %% output of cell 2 (read-only)
//!   count  4.0
//! ```
//!
//! Changed text goes back into the JSON in place, so every byte of a cell that
//! was not changed stays as it was.

use std::borrow::Cow;
use std::fmt::Write as _;
use std::ops::Range;
use std::path::Path;

use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::Value;
use serde_json::value::RawValue;

/// A notebook is large because of its images, and is parsed as a whole.
pub(crate) const MAX_NOTEBOOK_BYTES: u64 = 100 * 1024 * 1024;
const MAX_OUTPUT_LINES: usize = 20;
const MAX_OUTPUT_LINE_CHARS: usize = 300;
/// Output lines are indented, so none can be taken for the start of a cell.
const OUTPUT_INDENT: &str = "  ";
const EMPTY_NOTEBOOK: &str =
    "{\n \"cells\": [],\n \"metadata\": {},\n \"nbformat\": 4,\n \"nbformat_minor\": 5\n}\n";
const NO_CELLS: &str = "# %% notebook without cells";
const NEW_CELL_HINT: &str = "To add a cell, insert a line `# %% new cell [code]` or \
`# %% new cell [markdown]` with its source below.";

#[derive(Deserialize)]
struct RawNotebook<'a> {
    #[serde(borrow)]
    cells: &'a RawValue,
    #[serde(default)]
    nbformat: u32,
    #[serde(default)]
    nbformat_minor: u32,
    #[serde(default)]
    metadata: Value,
}

#[derive(Deserialize)]
struct RawCell<'a> {
    #[serde(borrow)]
    cell_type: Cow<'a, str>,
    #[serde(borrow)]
    source: &'a RawValue,
    #[serde(borrow, default)]
    outputs: Option<&'a RawValue>,
    #[serde(borrow, default)]
    execution_count: Option<&'a RawValue>,
}

/// Text that nbformat keeps as one string or as a list of lines.
#[derive(Deserialize)]
#[serde(untagged)]
enum Lines {
    One(String),
    Many(Vec<String>),
}

impl Lines {
    fn join(self) -> String {
        match self {
            Self::One(text) => text,
            Self::Many(lines) => lines.concat(),
        }
    }
}

#[derive(Debug)]
struct Cell {
    /// The cell's JSON, as a range of the file.
    span: Range<usize>,
    kind: String,
    source: String,
    source_span: Range<usize>,
    source_is_list: bool,
    outputs_span: Option<Range<usize>>,
    count_span: Option<Range<usize>>,
    /// What is shown of the outputs, one indented line each.
    output: String,
}

/// How the file is laid out, to write new JSON the same way.
#[derive(Debug)]
struct Layout {
    /// Before a cell, such as a line break and two spaces. Empty on one line.
    before_cell: String,
    /// One level of indentation.
    unit: String,
}

/// A parsed notebook and the text that stands for it.
#[derive(Debug)]
pub(crate) struct Notebook<'a> {
    raw: &'a str,
    /// The JSON list of cells, with its brackets.
    list: Range<usize>,
    cells: Vec<Cell>,
    layout: Layout,
    needs_ids: bool,
    language: String,
    text: String,
}

/// One part of the text form.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Header<'t> {
    Cell(usize, &'t str),
    Output(usize),
    New(&'t str),
}

impl<'t> Header<'t> {
    fn parse(line: &'t str) -> Option<Self> {
        let rest = line.trim_end().strip_prefix("# %% ")?;
        let kind = |text: &'t str| text.strip_prefix('[')?.strip_suffix(']');
        if let Some(rest) = rest.strip_prefix("new cell") {
            return match rest.trim() {
                "" => Some(Self::New("code")),
                rest => kind(rest).map(Self::New),
            };
        }
        if let Some(rest) = rest.strip_prefix("output of cell ") {
            return rest
                .strip_suffix(" (read-only)")?
                .parse()
                .ok()
                .map(Self::Output);
        }
        let (number, rest) = rest.strip_prefix("cell ")?.split_once(' ')?;
        Some(Self::Cell(number.parse().ok()?, kind(rest)?))
    }
}

/// A cell of the edited text.
#[derive(Debug)]
struct Part<'t> {
    /// `None` below a header for a new cell.
    number: Option<usize>,
    kind: &'t str,
    body: String,
    /// The number and text of the output below the cell.
    output: Option<(usize, String)>,
}

impl<'t> Part<'t> {
    fn new(number: Option<usize>, kind: &'t str, body: String) -> Self {
        Self {
            number,
            kind,
            body,
            output: None,
        }
    }
}

fn misplaced_output(number: usize) -> anyhow::Error {
    anyhow::anyhow!(
        "The output of cell {number} is not below that cell. Outputs are read-only: leave them \
         where they are or remove them."
    )
}

/// Whether the name is that of a notebook.
pub(crate) fn is_notebook(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("ipynb"))
}

/// The text to edit for a file, and the way back to what it stores.
#[derive(Debug)]
pub(crate) struct EditableText<'a> {
    raw: &'a str,
    notebook: Option<Notebook<'a>>,
}

impl<'a> EditableText<'a> {
    /// A notebook that cannot be parsed is edited like any other file.
    pub(crate) fn new(path: &Path, raw: &'a str) -> Self {
        let notebook = is_notebook(path).then(|| Notebook::parse(raw)).flatten();
        Self { raw, notebook }
    }

    pub(crate) fn text(&self) -> &str {
        self.notebook
            .as_ref()
            .map_or(self.raw, |notebook| &notebook.text)
    }

    /// The file's content for the edited text.
    ///
    /// # Errors
    ///
    /// Explains which part of a notebook's text cannot be stored.
    pub(crate) fn stored(&self, edited: &str) -> Result<String> {
        match &self.notebook {
            Some(notebook) => notebook.with_text(edited),
            None => Ok(edited.to_string()),
        }
    }

    /// What the model should know after this change, because later edits see
    /// the cells numbered anew.
    pub(crate) fn note(&self, edited: &str) -> Option<String> {
        self.notebook.as_ref()?;
        let numbers: Vec<_> = edited
            .lines()
            .filter_map(Header::parse)
            .filter_map(|header| match header {
                Header::Cell(number, _) => Some(number),
                Header::New(_) => Some(0),
                Header::Output(_) => None,
            })
            .collect();
        let count = numbers.len();
        (numbers != (1..=count).collect::<Vec<_>>()
            || self
                .notebook
                .as_ref()
                .is_some_and(|old| old.cells.len() != count))
        .then(|| {
            format!(
                "The notebook now has {count} cells, numbered anew by position. Read it again \
                 before you use a cell header in an edit."
            )
        })
    }
}

/// The file to store when a whole file is written. A notebook may be given as
/// its JSON or as the text of its cells.
///
/// # Errors
///
/// Refuses anything else, which Jupyter could not open.
pub(crate) fn stored_file<'t>(
    path: &Path,
    old: Option<&str>,
    content: &'t str,
) -> Result<Cow<'t, str>> {
    if !is_notebook(path)
        || content.trim().is_empty()
        || serde_json::from_str::<serde::de::IgnoredAny>(content).is_ok()
    {
        return Ok(Cow::Borrowed(content));
    }
    let first = content.lines().find(|line| !line.trim().is_empty());
    anyhow::ensure!(
        first.is_some_and(|line| Header::parse(line).is_some()),
        "A notebook is written as its JSON or as cells. {NEW_CELL_HINT}"
    );
    old.and_then(Notebook::parse)
        .or_else(|| Notebook::parse(EMPTY_NOTEBOOK))
        .context("The empty notebook cannot be parsed")?
        .with_text(content)
        .map(Cow::Owned)
}

/// The change to show when a whole file is written. It is about cells only if
/// they tell all of it: nobody should approve an output they cannot see.
pub(crate) fn whole_file_diff(
    path: &Path,
    shown_path: &str,
    old: Option<&str>,
    new: &str,
) -> crate::diff::FileDiff {
    let shown_path = shown_path.to_string();
    if !is_notebook(path) || !cells_tell_all(old, new) {
        return crate::diff::build_file_diff(shown_path, old, new);
    }
    let old = old.map(|old| EditableText::new(path, old));
    crate::diff::build_file_diff(
        shown_path,
        old.as_ref().map(EditableText::text),
        EditableText::new(path, new).text(),
    )
}

/// Whether the new notebook holds nothing beyond its cells' type and source
/// that the old one did not hold already.
fn cells_tell_all(old: Option<&str>, new: &str) -> bool {
    /// The file without its cells, and what each cell holds besides its text.
    fn rest(raw: &str) -> Option<(Value, Vec<Value>)> {
        Notebook::parse(raw)?;
        let mut file: Value = serde_json::from_str(raw).ok()?;
        let Value::Array(mut cells) = file.as_object_mut()?.remove("cells")? else {
            return None;
        };
        for cell in &mut cells {
            cell.as_object_mut()?
                .retain(|key, value| match key.as_str() {
                    "cell_type" | "source" | "id" | "execution_count" => false,
                    "outputs" => value.as_array().is_none_or(|all| !all.is_empty()),
                    "metadata" => value.as_object().is_none_or(|all| !all.is_empty()),
                    _ => true,
                });
        }
        cells.retain(|cell| cell.as_object().is_none_or(|all| !all.is_empty()));
        Some((file, cells))
    }
    let Some((new_file, new_cells)) = rest(new) else {
        return false;
    };
    let Some(old) = old else {
        let usual = |file: &Value| {
            let keys = |value: &Value, known: &[&str]| {
                let known = |key: &String| known.contains(&key.as_str());
                value.as_object().is_none_or(|all| all.keys().all(known))
            };
            keys(file, &["metadata", "nbformat", "nbformat_minor"])
                && keys(&file["metadata"], &["kernelspec", "language_info"])
        };
        return new_cells.is_empty() && usual(&new_file);
    };
    let Some((old_file, mut old_cells)) = rest(old) else {
        return false;
    };
    // Each old one counts once, so a copied output is shown as well.
    new_file == old_file
        && new_cells.iter().all(|cell| {
            let found = old_cells.iter().position(|old| {
                let (Some(cell), Some(old)) = (cell.as_object(), old.as_object()) else {
                    return false;
                };
                cell.iter().all(|(key, value)| old.get(key) == Some(value))
            });
            found.map(|index| old_cells.swap_remove(index)).is_some()
        })
}

impl<'a> Notebook<'a> {
    /// Reads a notebook of format 4. `None` for anything else.
    pub(crate) fn parse(raw: &'a str) -> Option<Self> {
        let file: RawNotebook<'_> = serde_json::from_str(raw).ok()?;
        let list = span(raw, file.cells);
        let items: Vec<&RawValue> = serde_json::from_str(file.cells.get()).ok()?;
        let cells = items
            .into_iter()
            .map(|item| Cell::parse(raw, item))
            .collect::<Option<Vec<_>>>()?;
        let layout = Layout::of(raw, &list, &cells);
        let language = ["/kernelspec/language", "/language_info/name"]
            .iter()
            .find_map(|path| file.metadata.pointer(path)?.as_str())
            .unwrap_or_default()
            .to_string();
        let mut notebook = Self {
            raw,
            list,
            cells,
            layout,
            needs_ids: (file.nbformat, file.nbformat_minor) >= (4, 5),
            language,
            text: String::new(),
        };
        notebook.text = notebook.render();
        Some(notebook)
    }

    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    /// Tells the model what it is looking at and how to change it.
    pub(crate) fn hint(&self) -> String {
        let language = if self.language.is_empty() {
            String::new()
        } else {
            format!(" ({})", self.language)
        };
        format!(
            "\n[Notebook{language} shown as cells, not as its JSON. Use edit on this text. \
             {NEW_CELL_HINT} To delete a cell, remove its header and everything below it up to \
             the next cell. Outputs are shortened and can only be removed.]\n"
        )
    }

    fn render(&self) -> String {
        if self.cells.is_empty() {
            return format!("{NO_CELLS}\n");
        }
        let mut text = String::new();
        for (index, cell) in self.cells.iter().enumerate() {
            let number = index + 1;
            let _ = writeln!(text, "# %% cell {number} [{}]\n{}", cell.kind, cell.source);
            if !cell.output.is_empty() {
                let _ = writeln!(
                    text,
                    "# %% output of cell {number} (read-only)\n{}",
                    cell.output
                );
            }
        }
        text
    }

    /// The notebook's JSON after its text was changed to `edited`.
    fn with_text(&self, edited: &str) -> Result<String> {
        anyhow::ensure!(
            !self.cells.iter().any(|cell| cell
                .source
                .lines()
                .any(|line| Header::parse(line).is_some())),
            "This notebook has a source line that looks like one of the cell headers, so its \
             cells cannot be told apart. Change that line in Jupyter first."
        );
        self.reject_unknown_header(edited)?;
        let mut parts: Vec<Part<'_>> = Vec::new();
        for (header, body) in split(edited)? {
            match (header, parts.last_mut()) {
                (Header::New(kind), _) => parts.push(Part::new(None, kind, body)),
                (Header::Cell(number, kind), _) => parts.push(Part::new(Some(number), kind, body)),
                (Header::Output(number), Some(part)) if part.output.is_none() => {
                    part.output = Some((number, body));
                }
                (Header::Output(number), _) => return Err(misplaced_output(number)),
            }
        }
        let origins = self.origins(&parts);
        let mut cells: Vec<(Option<usize>, Cow<'_, str>)> = Vec::new();
        for (part, origin) in parts.iter().zip(origins) {
            if let Some((number, _)) = &part.output {
                let own = [part.number, origin.map(|index| index + 1)];
                anyhow::ensure!(own.contains(&Some(*number)), misplaced_output(*number));
            }
            let text = match origin {
                Some(index) => self.changed_cell(&self.cells[index], part)?,
                None => Cow::Owned(self.new_cell(part)?),
            };
            cells.push((origin, text));
        }
        let stored = self.assemble(&cells);
        anyhow::ensure!(
            Notebook::parse(&stored).is_some_and(|notebook| notebook.cells.len() == cells.len()),
            "The change would damage the notebook. Nothing was written."
        );
        Ok(stored)
    }

    /// A header that is almost right would silently become part of a cell.
    fn reject_unknown_header(&self, edited: &str) -> Result<()> {
        let known = |line: &str| {
            line.trim_end() == NO_CELLS
                || Header::parse(line).is_some()
                || (self.cells.iter()).any(|cell| cell.source.lines().any(|old| old == line))
        };
        let unknown = |line: &&str| line.starts_with("# %%") && !known(line);
        if let Some(line) = edited.lines().find(unknown) {
            anyhow::bail!("'{line}' is not a cell header of this notebook. {NEW_CELL_HINT}");
        }
        Ok(())
    }

    /// Which cell of the file each part stands for. `None` is a new cell.
    ///
    /// Models number the headers anew when they move, copy or insert cells, so
    /// the source decides first and the number only for a cell that changed.
    fn origins(&self, parts: &[Part<'_>]) -> Vec<Option<usize>> {
        let mut origins = vec![None; parts.len()];
        let mut free = vec![true; self.cells.len()];
        let same = |part: &Part<'_>, cell: &Cell| {
            part.kind == cell.kind
                && part.body.trim_end_matches('\n') == cell.source.trim_end_matches('\n')
        };
        let own = |part: &Part<'_>| part.number.and_then(|number| number.checked_sub(1));
        type Fits<'f> = &'f dyn Fn(&Part<'_>, usize, &Cell) -> bool;
        let passes: [Fits<'_>; 3] = [
            &|part, index, cell| own(part) == Some(index) && same(part, cell),
            &|part, _, cell| {
                part.number.is_some() && !part.body.trim().is_empty() && same(part, cell)
            },
            &|part, index, cell| own(part) == Some(index) && part.kind == cell.kind,
        ];
        for fits in passes {
            for (part, origin) in parts.iter().zip(&mut origins) {
                if origin.is_some() {
                    continue;
                }
                let found = self
                    .cells
                    .iter()
                    .enumerate()
                    .position(|(index, cell)| free[index] && fits(part, index, cell));
                if let Some(index) = found {
                    free[index] = false;
                    *origin = Some(index);
                }
            }
        }
        origins
    }

    fn changed_cell(&self, cell: &Cell, part: &Part<'_>) -> Result<Cow<'a, str>> {
        let body = part.body.as_str();
        let mut replacements = Vec::new();
        // An edit next to a cell easily adds or drops an empty line at its end.
        if body.trim_end_matches('\n') != cell.source.trim_end_matches('\n') {
            let source = if cell.source.ends_with('\n') {
                body
            } else {
                body.trim_end_matches('\n')
            };
            let text = if cell.source_is_list {
                self.layout
                    .list_of_lines(source, self.key_indent(cell.source_span.start))
            } else {
                json_string(source)
            };
            replacements.push((cell.source_span.clone(), text));
        }
        match &part.output {
            Some((number, output)) => anyhow::ensure!(
                output.trim_end() == cell.output.trim_end(),
                "The output of cell {number} is read-only. Change the cell's source instead, or \
                 remove the whole output."
            ),
            None if !cell.output.is_empty() => {
                let empty = [
                    (cell.outputs_span.clone(), "[]"),
                    (cell.count_span.clone(), "null"),
                ];
                for (span, text) in empty {
                    replacements.extend(span.map(|span| (span, text.to_string())));
                }
            }
            None => {}
        }
        let old = &self.raw[cell.span.clone()];
        if replacements.is_empty() {
            return Ok(Cow::Borrowed(old));
        }
        replacements.sort_by_key(|(span, _)| std::cmp::Reverse(span.start));
        let mut new = old.to_string();
        for (span, text) in replacements {
            let start = cell.span.start;
            new.replace_range(span.start - start..span.end - start, &text);
        }
        Ok(Cow::Owned(new))
    }

    /// The indentation of the line with this position, if a key starts it.
    fn key_indent(&self, position: usize) -> Option<&'a str> {
        let line = &self.raw[self.raw[..position].rfind('\n')? + 1..position];
        let indent = &line[..line.len() - line.trim_start().len()];
        line[indent.len()..].starts_with('"').then_some(indent)
    }

    fn new_cell(&self, part: &Part<'_>) -> Result<String> {
        let Part { kind, body, .. } = part;
        anyhow::ensure!(
            part.output.is_none(),
            "A new cell, or one with a new type, has no output yet. Remove the output below it."
        );
        anyhow::ensure!(
            matches!(*kind, "code" | "markdown" | "raw"),
            "Unknown cell type '{kind}'. {NEW_CELL_HINT}"
        );
        let layout = &self.layout;
        let inner = layout.multiline().then(|| {
            let cell = layout.before_cell.trim_start_matches(['\r', '\n']);
            format!("{cell}{}", layout.unit)
        });
        let source = layout.list_of_lines(body.trim_matches('\n'), inner.as_deref());
        let mut fields = vec![format!("\"cell_type\": \"{kind}\"")];
        if *kind == "code" {
            fields.push("\"execution_count\": null".to_string());
        }
        if self.needs_ids {
            let id = uuid::Uuid::now_v7().simple().to_string();
            // The end of it is random, the start is the time.
            fields.push(format!("\"id\": \"{}\"", &id[id.len() - 8..]));
        }
        fields.push("\"metadata\": {}".to_string());
        if *kind == "code" {
            fields.push("\"outputs\": []".to_string());
        }
        fields.push(format!("\"source\": {source}"));
        Ok(match inner {
            Some(inner) => format!(
                "{{\n{inner}{}{}}}",
                fields.join(&format!(",\n{inner}")),
                layout.before_cell
            ),
            None => format!("{{{}}}", fields.join(", ")),
        })
    }

    /// Joins the cells. What stood before a cell stays before it.
    fn assemble(&self, cells: &[(Option<usize>, Cow<'_, str>)]) -> String {
        let old = &self.cells;
        let before = |index: usize| match index.checked_sub(1) {
            Some(previous) => &self.raw[old[previous].span.end..old[index].span.start],
            None => "",
        };
        let usual = if old.len() > 1 {
            before(1).to_string()
        } else if self.layout.multiline() {
            format!(",{}", self.layout.before_cell)
        } else {
            ", ".to_string()
        };
        let mut new = self.raw[..self.list.start].to_string();
        new.push('[');
        for (position, (index, text)) in cells.iter().enumerate() {
            match (position, index) {
                (0, _) => new.push_str(&self.layout.before_cell),
                (_, Some(index)) if *index > 0 => new.push_str(before(*index)),
                _ => new.push_str(&usual),
            }
            new.push_str(text);
        }
        if let (Some(last), false) = (old.last(), cells.is_empty()) {
            new.push_str(&self.raw[last.span.end..self.list.end]);
        } else {
            if !cells.is_empty() && self.layout.multiline() {
                let before = &self.layout.before_cell;
                new.push_str(before.strip_suffix(&self.layout.unit).unwrap_or(before));
            }
            new.push(']');
        }
        new.push_str(&self.raw[self.list.end..]);
        new
    }
}

impl Cell {
    fn parse(raw: &str, item: &RawValue) -> Option<Self> {
        let cell: RawCell<'_> = serde_json::from_str(item.get()).ok()?;
        let source: Lines = serde_json::from_str(cell.source.get()).ok()?;
        Some(Self {
            span: span(raw, item),
            kind: cell.cell_type.into_owned(),
            source_is_list: matches!(source, Lines::Many(_)),
            source: source.join(),
            source_span: span(raw, cell.source),
            outputs_span: cell.outputs.map(|outputs| span(raw, outputs)),
            count_span: cell.execution_count.map(|count| span(raw, count)),
            output: match cell.outputs {
                Some(outputs) => render_outputs(&serde_json::from_str(outputs.get()).ok()?),
                None => String::new(),
            },
        })
    }
}

impl Layout {
    fn of(raw: &str, list: &Range<usize>, cells: &[Cell]) -> Self {
        // The list's own line tells one level: `cells` is a key of the file.
        let line = raw[..list.start]
            .rfind('\n')
            .map_or("", |at| &raw[at + 1..]);
        let unit = &line[..line.len() - line.trim_start_matches([' ', '\t']).len()];
        let before_cell = match cells.first() {
            Some(first) => raw[list.start + 1..first.span.start].to_string(),
            None if unit.is_empty() => String::new(),
            None => format!("\n{unit}{unit}"),
        };
        Self {
            before_cell,
            unit: unit.to_string(),
        }
    }

    fn multiline(&self) -> bool {
        self.before_cell.contains('\n')
    }

    /// Source as Jupyter stores it: one string for each line.
    fn list_of_lines(&self, source: &str, key_indent: Option<&str>) -> String {
        let lines: Vec<_> = source.split_inclusive('\n').map(json_string).collect();
        match key_indent {
            _ if lines.is_empty() => "[]".to_string(),
            Some(indent) => {
                let inner = format!("\n{indent}{}", self.unit);
                format!("[{inner}{}\n{indent}]", lines.join(&format!(",{inner}")))
            }
            None => format!("[{}]", lines.join(", ")),
        }
    }
}

/// Where a borrowed value stands in the text it was parsed from.
fn span(raw: &str, value: &RawValue) -> Range<usize> {
    let start = (value.get().as_ptr() as usize).saturating_sub(raw.as_ptr() as usize);
    start..start + value.get().len()
}

fn json_string(text: &str) -> String {
    Value::from(text).to_string()
}

/// Cuts the text at its headers. A part ends with its last line's text.
fn split(text: &str) -> Result<Vec<(Header<'_>, String)>> {
    let mut parts: Vec<(Header<'_>, String)> = Vec::new();
    for line in text.split_inclusive('\n') {
        if let Some(header) = Header::parse(line) {
            parts.push((header, String::new()));
        } else if let Some((_, body)) = parts.last_mut() {
            body.push_str(line);
        } else {
            anyhow::ensure!(
                line.trim().is_empty() || line.trim_end() == NO_CELLS,
                "There is text above the first cell. {NEW_CELL_HINT}"
            );
        }
    }
    for (_, body) in &mut parts {
        if body.ends_with('\n') {
            body.pop();
        }
    }
    Ok(parts)
}

/// The text of the outputs, shortened. Images and other data are only named.
fn render_outputs(outputs: &Value) -> String {
    let mut lines = Vec::new();
    for output in outputs.as_array().into_iter().flatten() {
        let text = |value: &Value| {
            Lines::deserialize(value)
                .map(Lines::join)
                .unwrap_or_default()
        };
        let mut add = |text: String| {
            let text = crate::util::ansi::strip_terminal_controls(&text).into_owned();
            lines.extend(text.lines().map(str::to_string));
        };
        match output["output_type"].as_str().unwrap_or_default() {
            "stream" => {
                // A progress bar redraws one line; its last state is enough.
                let text = text(&output["text"]).replace("\r\n", "\n");
                let last = |line: &str| {
                    let line = line.trim_end_matches('\r');
                    line.rsplit('\r').next().unwrap_or_default().to_string()
                };
                add(text.lines().map(last).collect::<Vec<_>>().join("\n"));
            }
            "error" => add(format!(
                "{}: {}",
                output["ename"].as_str().unwrap_or("Error"),
                output["evalue"].as_str().unwrap_or_default()
            )),
            _ => {
                let data = output["data"].as_object();
                let plain = data.and_then(|data| data.get("text/plain"));
                if let Some(plain) = plain {
                    add(text(plain));
                }
                for (kind, value) in data.into_iter().flatten() {
                    if kind.starts_with("image/") || (plain.is_none() && kind != "text/plain") {
                        let size = match value {
                            Value::String(text) => text.len(),
                            other => other.to_string().len(),
                        };
                        add(format!("[{kind}, {} KB, not shown]", size.div_ceil(1024)));
                    }
                }
            }
        }
    }
    if lines.is_empty() && outputs.as_array().is_some_and(|all| !all.is_empty()) {
        lines.push("[empty output]".to_string());
    }
    if lines.len() > MAX_OUTPUT_LINES {
        // The end matters as much as the start: that is where errors are.
        let half = MAX_OUTPUT_LINES / 2;
        let hidden = lines.len() - 2 * half;
        let tail = half + hidden;
        lines.splice(half..tail, [format!("[{hidden} more lines]")]);
    }
    for line in &mut lines {
        if let Some((end, _)) = line.char_indices().nth(MAX_OUTPUT_LINE_CHARS) {
            line.truncate(end);
            line.push('…');
        }
        line.insert_str(0, OUTPUT_INDENT);
    }
    lines.join("\n")
}

#[cfg(test)]
pub(crate) mod sample {
    /// A notebook as Jupyter saves it: one space of indentation, list sources,
    /// an image, and keys this module does not know.
    pub(crate) const SALES: &str = r##"{
 "cells": [
  {
   "cell_type": "markdown",
   "id": "intro",
   "metadata": {},
   "source": [
    "# Sales\n",
    "Per month é"
   ]
  },
  {
   "cell_type": "code",
   "execution_count": 3,
   "id": "load",
   "metadata": {"tags": ["keep",   "spacing"]},
   "outputs": [
    {
     "name": "stdout",
     "output_type": "stream",
     "text": [
      "10%\r100%\n",
      "\u001b[31mdone\u001b[0m\n"
     ]
    },
    {
     "data": {
      "image/png": "iVBORw0KGgoAAAANSUhEUg==",
      "text/plain": [
       "<Figure size 640x480>"
      ]
     },
     "metadata": {},
     "output_type": "display_data"
    }
   ],
   "source": [
    "total = 1\n",
    "print(\"total\", total)"
   ]
  },
  {
   "cell_type": "code",
   "execution_count": null,
   "id": "last",
   "metadata": {},
   "outputs": [],
   "source": []
  }
 ],
 "metadata": {
  "kernelspec": {"display_name": "Python 3", "language": "python", "name": "python3"}
 },
 "nbformat": 4,
 "nbformat_minor": 5
}
"##;
}

#[cfg(test)]
mod tests {
    use super::sample::SALES;
    use super::*;

    fn edit(raw: &str, old: &str, new: &str) -> Result<String> {
        let notebook = Notebook::parse(raw).unwrap();
        assert!(notebook.text.contains(old), "{}", notebook.text);
        notebook.with_text(&notebook.text.replacen(old, new, 1))
    }

    #[test]
    fn cells_are_shown_with_short_outputs_and_without_images() {
        let notebook = Notebook::parse(SALES).unwrap();
        assert_eq!(
            notebook.text,
            "# %% cell 1 [markdown]\n# Sales\nPer month é\n\
             # %% cell 2 [code]\ntotal = 1\nprint(\"total\", total)\n\
             # %% output of cell 2 (read-only)\n  100%\n  done\n  <Figure size 640x480>\n\
             \x20 [image/png, 1 KB, not shown]\n\
             # %% cell 3 [code]\n\n"
        );
        assert!(notebook.hint().contains("(python)"));
    }

    #[test]
    fn replacing_a_line_changes_only_that_source() {
        let new = edit(SALES, "total = 1", "total = \"2\"\nextra = 3").unwrap();
        assert_eq!(
            new,
            SALES.replace(
                "    \"total = 1\\n\",\n",
                "    \"total = \\\"2\\\"\\n\",\n    \"extra = 3\\n\",\n"
            )
        );
    }

    #[test]
    fn an_empty_cell_can_be_filled() {
        let new = edit(SALES, "# %% cell 3 [code]\n", "# %% cell 3 [code]\nx = 1").unwrap();
        let expected = SALES.replace("\"source\": []", "\"source\": [\n    \"x = 1\"\n   ]");
        assert_eq!(new, expected);
    }

    #[test]
    fn unchanged_text_gives_back_the_same_bytes() {
        let notebook = Notebook::parse(SALES).unwrap();
        assert_eq!(notebook.with_text(&notebook.text).unwrap(), SALES);
        // Empty lines around a cell are not a change of it.
        let spaced = notebook.text.replace("# %% cell 2", "\n\n# %% cell 2");
        assert_eq!(notebook.with_text(&spaced).unwrap(), SALES);
    }

    #[test]
    fn a_cell_can_be_added_anywhere_and_deleted_again() {
        for place in ["# %% cell 1", "# %% cell 2", "# %% cell 3"] {
            let with = format!("# %% new cell [code]\na = 1\n\nb = 2\n\n{place}");
            let added = edit(SALES, place, &with).unwrap();
            let notebook = Notebook::parse(&added).unwrap();
            assert_eq!(notebook.cells.len(), 4);
            let number: usize = place.rsplit(' ').next().unwrap().parse().unwrap();
            assert_eq!(notebook.cells[number - 1].source, "a = 1\n\nb = 2");
            let id = added.lines().filter(|line| line.contains("\"id\"")).count();
            assert_eq!(id, 4, "format 4.5 needs an id in each cell");

            let header = format!("# %% cell {number} [code]\na = 1\n\nb = 2\n");
            assert_eq!(edit(&added, &header, "").unwrap(), SALES);
        }
        let text = Notebook::parse(SALES).unwrap().text + "# %% new cell [markdown]\nEnd";
        let added = Notebook::parse(SALES).unwrap().with_text(&text).unwrap();
        assert!(added.starts_with(&SALES[..SALES.find("\"source\": []").unwrap()]));
        assert!(
            added.contains("   \"source\": [\n    \"End\"\n   ]\n  }\n ],\n"),
            "{added}"
        );
    }

    #[test]
    fn cells_can_be_moved() {
        let notebook = Notebook::parse(SALES).unwrap();
        let second = notebook.text.find("# %% cell 2").unwrap();
        let third = notebook.text.find("# %% cell 3").unwrap();
        let (first, rest) = notebook.text.split_at(second);
        let (code, last) = rest.split_at(third - second);
        for order in [
            [code, first, last],
            [last, code, first],
            [first, last, code],
        ] {
            let moved = notebook.with_text(&order.concat()).unwrap();
            assert_eq!(moved.len(), SALES.len(), "{moved}");
            let moved = Notebook::parse(&moved).unwrap();
            let sources = |cells: &[Cell]| {
                let mut all: Vec<_> = cells.iter().map(|cell| cell.source.clone()).collect();
                all.sort();
                all
            };
            assert_eq!(sources(&moved.cells), sources(&notebook.cells));
        }
    }

    /// What models write when they move, insert or copy a cell.
    #[test]
    fn cells_numbered_anew_keep_their_identity() {
        let ids = |text: &str| -> Vec<String> {
            let stored = Notebook::parse(SALES).unwrap().with_text(text).unwrap();
            let file: Value = serde_json::from_str(&stored).unwrap();
            let cells = file["cells"].as_array().unwrap();
            let id = |cell: &Value| match cell["id"].as_str().unwrap() {
                id @ ("intro" | "load" | "last") => id.to_string(),
                _ => "new".to_string(),
            };
            cells.iter().map(id).collect()
        };
        let code = "total = 1\nprint(\"total\", total)\n";
        let intro = "# Sales\nPer month é\n";

        let moved = format!("# %% cell 1 [code]\n{code}# %% cell 2 [markdown]\n{intro}");
        assert_eq!(ids(&moved), ["load", "intro"]);
        let inserted = format!(
            "# %% cell 1 [markdown]\n{intro}# %% cell 2 [code]\nx = 1\n# %% cell 3 [code]\n\
             {code}# %% cell 4 [code]\ny = 2\n"
        );
        assert_eq!(ids(&inserted), ["intro", "new", "load", "new"]);
        let copied = format!("# %% cell 2 [code]\n{code}# %% cell 2 [code]\n{code}");
        assert_eq!(ids(&copied), ["load", "new"]);
        let retyped = format!("# %% cell 1 [markdown]\n{intro}# %% cell 2 [markdown]\nText\n");
        assert_eq!(ids(&retyped), ["intro", "new"]);
        let changed = "# %% cell 1 [markdown]\nOther\n# %% cell 2 [code]\nz\n";
        assert_eq!(ids(changed), ["intro", "load"]);
    }

    #[test]
    fn all_cells_can_be_deleted_and_the_first_one_added() {
        let empty = Notebook::parse(SALES).unwrap().with_text("").unwrap();
        assert!(empty.contains("\"cells\": []"), "{empty}");
        let notebook = Notebook::parse(&empty).unwrap();
        assert_eq!(notebook.text, format!("{NO_CELLS}\n"));
        let one = notebook
            .with_text("# %% notebook without cells\n# %% new cell\nx")
            .unwrap();
        assert!(one.starts_with("{\n \"cells\": [\n  {\n   \"cell_type\": \"code\",\n"));
        assert!(one.contains("    \"x\"\n   ]\n  }\n ],\n"), "{one}");
    }

    #[test]
    fn outputs_can_be_cleared_but_not_rewritten() {
        let text = Notebook::parse(SALES).unwrap().text;
        let start = text.find("# %% output of cell 2").unwrap();
        let end = text.find("# %% cell 3").unwrap();
        let cleared = edit(SALES, &text[start..end], "").unwrap();
        assert!(!cleared.contains("image/png"));
        assert!(!cleared.contains("\"execution_count\": 3"));
        assert_eq!(Notebook::parse(&cleared).unwrap().cells.len(), 3);

        let error = edit(SALES, "  done", "  fine").unwrap_err().to_string();
        assert!(error.contains("read-only"), "{error}");
    }

    #[test]
    fn wrong_headers_are_refused_with_the_way_to_do_it() {
        for (old, new, reason) in [
            (
                "# %% cell 2 [code]",
                "# %% cell 2 [markdown]",
                "no output yet",
            ),
            ("# %% cell 2 [code]", "# %% [code]", "not a cell header"),
            (
                "# %% cell 3 [code]",
                "# %% new cell [sql]",
                "Unknown cell type",
            ),
            ("# %% cell 2 [code]\n", "", "not below that cell"),
            ("# %% cell 1 [markdown]\n", "", "above the first cell"),
        ] {
            let error = edit(SALES, old, new).unwrap_err().to_string();
            assert!(error.contains(reason), "{new}: {error}");
        }
    }

    #[test]
    fn other_layouts_stay_as_they_are() {
        let compact = r#"{"cells":[{"cell_type":"code","source":"a\nb","outputs":[],"metadata":{}},{"cell_type":"raw","source":["x"],"metadata":{}}],"nbformat":4,"nbformat_minor":2}"#;
        assert_eq!(
            edit(compact, "a\nb", "a\nc").unwrap(),
            compact.replace(r"a\nb", r"a\nc")
        );
        let added = edit(compact, "# %% cell 2", "# %% new cell\nz\n# %% cell 2").unwrap();
        assert!(!added.contains('\n'));
        assert!(!added.contains("\"id\""), "older formats have no ids");

        let windows = SALES.replace('\n', "\r\n");
        let new = edit(&windows, "total = 1", "total = 2").unwrap();
        assert!(new.contains("total = 2") && Notebook::parse(&new).is_some());
    }

    #[test]
    fn long_outputs_keep_their_start_and_end() {
        let lines: Vec<String> = (1..=100).map(|n| format!("{n}\n")).collect();
        let outputs = serde_json::json!([
            {"output_type": "stream", "text": lines},
            {"output_type": "error", "ename": "KeyError", "evalue": "'month'", "traceback": ["long"]},
        ]);
        let text = render_outputs(&outputs);
        assert!(text.starts_with("  1\n"));
        assert!(text.contains("\n  [81 more lines]\n"), "{text}");
        assert!(text.ends_with("\n  KeyError: 'month'"));
    }

    #[test]
    fn a_whole_notebook_can_be_written_as_cells_or_json() {
        let path = Path::new("new.ipynb");
        let cells = "# %% new cell [markdown]\n# Title\n# %% new cell [code]\nx = 1\n";
        let new = stored_file(path, None, cells).unwrap();
        assert_eq!(Notebook::parse(&new).unwrap().cells.len(), 2);
        assert_eq!(stored_file(path, None, SALES).unwrap(), SALES);
        assert!(stored_file(path, Some(SALES), "print(1)").is_err());
        assert_eq!(stored_file(Path::new("a.py"), None, cells).unwrap(), cells);
    }

    #[test]
    fn a_change_outside_the_cells_is_shown_as_it_is_stored() {
        let shown = |old: Option<&str>, new: &str| {
            whole_file_diff(Path::new("a.ipynb"), "a.ipynb", old, new).render_for_hook()
        };
        let cells = shown(Some(SALES), &SALES.replace("total = 1", "total = 2"));
        assert!(
            cells.contains("+total = 2") && !cells.contains("\\n"),
            "{cells}"
        );
        let cleared = edit(SALES, "# %% cell 3 [code]\n", "").unwrap();
        assert!(shown(Some(SALES), &cleared).contains("-# %% cell 3 [code]"));

        let output = SALES.replace("iVBORw0KGgo", "AAAAAAAAAAA");
        assert!(shown(Some(SALES), &output).contains("AAAAAAAAAAA"));
        let metadata = SALES.replace("\"language\": \"python\"", "\"language\": \"x\"");
        assert!(shown(Some(SALES), &metadata).contains("\"language\": \"x\""));

        assert!(
            shown(None, SALES).contains("\"cell_type\""),
            "it has outputs"
        );
        let new = stored_file(Path::new("a.ipynb"), None, "# %% new cell\nx = 1").unwrap();
        assert!(shown(None, &new).contains("+# %% cell 1 [code]"));
    }

    #[test]
    fn a_note_says_when_the_numbers_changed() {
        let editable = EditableText::new(Path::new("a.ipynb"), SALES);
        let text = editable.text();
        assert_eq!(editable.note(&text.replace("total = 1", "total = 2")), None);
        let replaced = text.replace("# %% cell 3 [code]", "# %% new cell [code]");
        assert!(editable.note(&replaced).is_some());
        let fewer = text.replace("# %% cell 3 [code]\n", "");
        assert!(editable.note(&fewer).unwrap().contains("2 cells"));
    }

    #[test]
    fn a_broken_or_old_notebook_is_edited_as_plain_text() {
        for raw in ["{", "[]", r#"{"nbformat":3,"worksheets":[]}"#] {
            let editable = EditableText::new(Path::new("a.ipynb"), raw);
            assert_eq!(editable.text(), raw);
            assert_eq!(editable.stored("x").unwrap(), "x");
        }
    }

    /// The same rules as for any file, through the tools the model calls.
    mod tools {
        use serde_json::json;

        use super::*;
        use crate::tool::test_utils::TestFixture;
        use crate::tool::{Tool, ToolOutput};

        fn tools(fixture: &TestFixture) -> (crate::tool::ReadTool, crate::tool::EditTool) {
            (
                crate::tool::ReadTool::new(
                    fixture.project_root.clone(),
                    fixture.read_tracker.clone(),
                ),
                crate::tool::EditTool::new(
                    fixture.project_root.clone(),
                    fixture.read_tracker.clone(),
                ),
            )
        }

        fn text_of(output: &ToolOutput) -> &str {
            match output {
                ToolOutput::Read { text, .. } | ToolOutput::Text(text) => text,
                ToolOutput::Edit { summary, .. } => summary,
                other => panic!("unexpected output {other:?}"),
            }
        }

        #[tokio::test]
        async fn a_notebook_is_read_and_edited_as_cells() {
            let fixture = TestFixture::new();
            let path = fixture.create_file("sales.ipynb", SALES);
            let (read, edit) = tools(&fixture);
            let change = json!({
                "path": "sales.ipynb",
                "old_string": "total = 1",
                "new_string": "total = 2",
            });

            let error = edit.execute(change.clone()).await.unwrap_err().to_string();
            assert!(error.contains("must be read"), "{error}");

            let shown = read.execute(json!({"path": "sales.ipynb"})).await.unwrap();
            let shown = text_of(&shown);
            assert!(
                shown.contains("4: # %% cell 2 [code]\n5: total = 1"),
                "{shown}"
            );
            assert!(!shown.contains("iVBOR"), "{shown}");

            let output = edit.execute(change).await.unwrap();
            let ToolOutput::Edit { summary, diff } = output else {
                panic!("expected an edit");
            };
            let diff = diff.render_for_hook();
            assert!(
                diff.contains("-total = 1") && diff.contains("+total = 2"),
                "{diff}"
            );
            assert!(!diff.contains("\\n\""), "{diff}");
            assert!(!summary.contains("numbered anew"), "{summary}");
            assert_eq!(
                std::fs::read_to_string(path).unwrap(),
                SALES.replace("total = 1", "total = 2")
            );
        }

        #[tokio::test]
        async fn a_wrong_edit_leaves_the_file_alone() {
            let fixture = TestFixture::new();
            let path = fixture.create_file("sales.ipynb", SALES);
            let (read, edit) = tools(&fixture);
            read.execute(json!({"path": "sales.ipynb"})).await.unwrap();
            let error = edit
                .execute(json!({
                    "path": "sales.ipynb",
                    "old_string": "# %% cell 2 [code]",
                    "new_string": "# %% cell two [code]",
                }))
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains("not a cell header"), "{error}");
            assert_eq!(std::fs::read_to_string(path).unwrap(), SALES);
        }

        #[tokio::test]
        async fn a_patch_adds_a_cell_and_a_new_notebook() {
            let fixture = TestFixture::new();
            let path = fixture.create_file("sales.ipynb", SALES);
            let (read, _) = tools(&fixture);
            read.execute(json!({"path": "sales.ipynb"})).await.unwrap();
            let patch = crate::tool::apply_patch::ApplyPatchTool::new(
                fixture.project_root.clone(),
                fixture.read_tracker.clone(),
            );
            let input = "*** Begin Patch\n*** Update File: sales.ipynb\n@@\n \
                         # %% cell 3 [code]\n+x = 5\n+# %% new cell [markdown]\n+Done\n\
                         *** Add File: new.ipynb\n+# %% new cell [code]\n+y = 1\n*** End Patch";
            let output = patch.execute(json!({"input": input})).await.unwrap();
            let output = text_of(&output);
            assert!(output.contains("4 cells"), "{output}");

            let raw = std::fs::read_to_string(path).unwrap();
            let changed = Notebook::parse(&raw).unwrap();
            assert_eq!(changed.cells[2].source, "x = 5");
            assert_eq!(changed.cells[3].source, "Done");
            let raw = std::fs::read_to_string(fixture.project_root.join("new.ipynb")).unwrap();
            assert_eq!(Notebook::parse(&raw).unwrap().cells[0].source, "y = 1");
        }

        #[tokio::test]
        async fn write_takes_cells_and_keeps_the_ones_it_repeats() {
            let fixture = TestFixture::new();
            let path = fixture.create_file("sales.ipynb", SALES);
            let (read, _) = tools(&fixture);
            read.execute(json!({"path": "sales.ipynb"})).await.unwrap();
            let write = crate::tool::WriteTool::new(
                fixture.project_root.clone(),
                fixture.read_tracker.clone(),
            );
            let text = Notebook::parse(SALES).unwrap().text;
            let content = text.replace("Per month é", "Per year");
            write
                .execute(json!({"path": "sales.ipynb", "content": content}))
                .await
                .unwrap();
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                SALES.replace("Per month é", "Per year")
            );
            let error = write
                .execute(json!({"path": "sales.ipynb", "content": "total = 1"}))
                .await;
            assert!(error.is_err());
        }

        #[tokio::test]
        async fn a_mention_brings_the_cells() {
            let fixture = TestFixture::new();
            fixture.create_file("sales.ipynb", SALES);
            let text = crate::mention::expand_mentions_for_context(
                &fixture.project_root,
                &fixture.read_tracker,
                "see @sales.ipynb",
            )
            .await
            .unwrap();
            assert!(text.contains("# %% cell 2 [code]"), "{text}");
            assert!(!text.contains("iVBOR"), "{text}");
        }
    }
}
