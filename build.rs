//! Compile the browser assets without a separate frontend toolchain.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::num::NonZeroU64;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use oxc::allocator::Allocator;
use oxc::ast::ast::{
    Argument, BinaryExpression, CallExpression, ExportAllDeclaration, ExportFromDeclaration,
    Expression, ImportDeclaration, ImportExpression, StaticMemberExpression,
};
use oxc::ast_visit::{
    Visit,
    walk::{walk_binary_expression, walk_call_expression, walk_static_member_expression},
};
use oxc::codegen::{Codegen, CodegenOptions, CommentOptions};
use oxc::minifier::{CompressOptions, CompressOptionsUnused, Minifier, MinifierOptions};
use oxc::parser::Source;
use oxc::span::{GetSpan, SourceType};

// Includes the chat timeline, split review, sidebar, Mission Control, Settings,
// context editing, responsive planning and the agent, skill and MCP pages.
const MAX_GZIP_BYTES: usize = 165_000;

/// The main thread runs the agent. Linux and macOS give it 8 MiB; the Windows
/// linker's 1 MiB is too little for a subagent.
const WINDOWS_MAIN_STACK_BYTES: usize = 8 * 1024 * 1024;

fn main() -> Result<()> {
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo::rustc-link-arg-bins=/STACK:{WINDOWS_MAIN_STACK_BYTES}");
    }
    let root = std::env::var_os("CARGO_MANIFEST_DIR").context("Missing CARGO_MANIFEST_DIR")?;
    let source_dir = Path::new(&root).join("src/server/ui/assets");
    let output = std::env::var_os("OUT_DIR").context("Missing OUT_DIR")?;
    let output = Path::new(&output);
    let target = output.join("ui");
    fs::create_dir_all(&target)?;
    println!("cargo::rerun-if-changed={}", source_dir.display());

    let mut files = fs::read_dir(&source_dir)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    files.sort();
    let mut sources = Vec::new();
    let mut modules = std::collections::BTreeMap::new();
    for path in files {
        let content_type = match path.extension().and_then(|extension| extension.to_str()) {
            Some("js") => "text/javascript; charset=utf-8",
            Some("css") => "text/css; charset=utf-8",
            Some("html") => "text/html; charset=utf-8",
            Some("svg") => "image/svg+xml",
            _ => continue,
        };
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .context("Invalid UI asset name")?;
        ensure!(
            name.bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.')),
            "Invalid UI asset name: {name}"
        );
        let original =
            fs::read_to_string(&path).with_context(|| format!("Read {}", path.display()))?;
        let body = match content_type {
            "text/javascript; charset=utf-8" => {
                let (code, imports) = minify(&original, CompressOptionsUnused::Keep)
                    .with_context(|| format!("Optimize {name}"))?;
                modules.insert(name.to_owned(), imports);
                code
            }
            "text/css; charset=utf-8" => compact_stylesheet(&original),
            // The static shell and icon contain no whitespace-sensitive text.
            "text/html; charset=utf-8" | "image/svg+xml" => original
                .lines()
                .map(str::trim_start)
                .collect::<Vec<_>>()
                .join("\n"),
            _ => original,
        };
        sources.push((name.to_owned(), content_type, body));
    }
    for required in ["index.html", "style.css", "app.js"] {
        ensure!(
            sources.iter().any(|(name, _, _)| name == required),
            "Missing required UI asset {required}"
        );
    }

    // Validate every edge before letting the bundler resolve anything. The
    // theme bootstrap is a separate, synchronous, import-free classic script.
    let mut reachable = BTreeSet::new();
    let mut pending = vec!["app.js"];
    while let Some(from) = pending.pop() {
        if !reachable.insert(from) {
            continue;
        }
        for specifier in &modules[from] {
            let name = specifier
                .strip_prefix("./")
                .with_context(|| format!("{from} imports {specifier} outside the UI"))?;
            ensure!(
                modules.contains_key(name),
                "{from} imports missing JavaScript asset {specifier}"
            );
            ensure!(
                name != "theme-init.js",
                "Theme bootstrap cannot be imported"
            );
            pending.push(name);
        }
    }
    for (name, imports) in &modules {
        if name == "theme-init.js" {
            ensure!(imports.is_empty(), "Theme bootstrap cannot import modules");
        } else {
            ensure!(
                reachable.contains(name.as_str()),
                "Unreachable UI module {name}"
            );
        }
    }

    let mut assets = String::from("pub(crate) const ASSETS: &[Asset] = &[\n");
    let external = sources
        .iter()
        .filter(|(name, _, _)| name != "style.css")
        .map(|(_, _, body)| body.as_str())
        .collect::<String>();
    let mut gzip_bytes = 0;
    for (name, content_type, mut body) in sources {
        if name == "app.js" {
            body = bundle(&source_dir)?;
        } else if name == "style.css" {
            body = pack_theme(&body, &external);
        } else if reachable.contains(name.as_str()) {
            // Keep individual optimized modules for the Node checks. Only the
            // linked entry ships, so the browser cannot mix module versions.
            write_changed(&target.join(name), body.as_bytes())?;
            continue;
        }
        // Keep the linked UI within the embedded size budget.
        let mut compressed = Vec::new();
        zopfli::compress(
            zopfli::Options {
                iteration_count: NonZeroU64::new(35)
                    .context("Zopfli needs a positive pass count")?,
                ..Default::default()
            },
            zopfli::Format::Gzip,
            body.as_bytes(),
            &mut compressed,
        )
        .with_context(|| format!("Compress {name}"))?;
        gzip_bytes += compressed.len();
        write_changed(&target.join(&name), body.as_bytes())?;
        write_changed(&target.join(format!("{name}.gz")), &compressed)?;
        let route = if name == "index.html" {
            "/".to_owned()
        } else {
            format!("/ui/{name}")
        };
        assets.push_str(&format!("Asset {{ path: {route:?}, content_type: {content_type:?}, body: include_bytes!(concat!(env!(\"OUT_DIR\"), \"/ui/{name}\")), gzip: include_bytes!(concat!(env!(\"OUT_DIR\"), \"/ui/{name}.gz\")), etag: {:?}, gzip_etag: {:?} }},\n", etag(body.as_bytes()), etag(&compressed)));
    }
    ensure!(
        gzip_bytes < MAX_GZIP_BYTES,
        "Embedded UI is {gzip_bytes} gzip bytes; budget is below {MAX_GZIP_BYTES}. Optimize the assets before shipping."
    );
    assets.push_str("];\n");
    write_changed(&output.join("ui-assets.rs"), assets.as_bytes())?;
    Ok(())
}

// Only discard unused declarations after validating and linking the whole
// graph. Standalone checks still need the exports used only by tests.
fn bundle(source: &Path) -> Result<String> {
    use rolldown::{Bundler, BundlerOptions, CodeSplittingMode, TreeshakeOptions};

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let output = runtime.block_on(async {
        let mut bundler = Bundler::new(BundlerOptions {
            input: Some(vec!["./app.js".to_owned().into()]),
            cwd: Some(source.to_owned()),
            code_splitting: Some(CodeSplittingMode::Bool(false)),
            treeshake: TreeshakeOptions::Boolean(false),
            ..Default::default()
        })
        .map_err(|error| anyhow::anyhow!("Configure UI bundle: {error:?}"))?;
        bundler
            .generate()
            .await
            .map_err(|error| anyhow::anyhow!("Link UI modules: {error:?}"))
    })?;
    ensure!(
        output.warnings.is_empty(),
        "UI bundle warnings: {:?}",
        output.warnings
    );
    let [entry] = output.assets.as_slice() else {
        anyhow::bail!("Expected a single UI bundle");
    };
    let (body, imports) = minify(
        std::str::from_utf8(entry.content_as_bytes())?,
        CompressOptionsUnused::Remove,
    )?;
    ensure!(imports.is_empty(), "Unresolved UI imports: {imports:?}");
    share_names(&body)
}

/// Frequently used property names in the linked page, with the constant that
/// holds each: `node.textContent` becomes `node[$c]`, which means the same.
const SHARED_NAMES: [(&str, &str); 52] = [
    ("addEventListener", "$a"),
    ("setAttribute", "$b"),
    ("textContent", "$c"),
    ("replaceChildren", "$d"),
    ("preventDefault", "$e"),
    ("disabled", "$f"),
    ("querySelector", "$g"),
    ("querySelectorAll", "$h"),
    ("classList", "$i"),
    ("toLowerCase", "$j"),
    ("isSafeInteger", "$k"),
    ("defaultPrevented", "$l"),
    ("getBoundingClientRect", "$m"),
    ("append", "$n"),
    ("length", "$o"),
    ("dataset", "$p"),
    ("includes", "$q"),
    ("scrollIntoView", "$r"),
    ("stringify", "$s"),
    ("filter", "$t"),
    ("firstChild", "$u"),
    ("isComposing", "$v"),
    ("placeholder", "$w"),
    ("isConnected", "$x"),
    ("pending_interactions", "$y"),
    ("provider_id", "$z"),
    ("activeElement", "$A"),
    ("getAttribute", "$B"),
    ("startsWith", "$C"),
    ("replace", "$D"),
    ("scrollTop", "$E"),
    ("session", "$F"),
    ("hidden", "$G"),
    ("status", "$H"),
    ("message", "$I"),
    ("sessionId", "$J"),
    ("value", "$K"),
    ("actions", "$L"),
    ("readOnly", "$M"),
    ("sessions", "$N"),
    ("reviewFocus", "$O"),
    ("title", "$P"),
    ("current", "$Q"),
    ("settings", "$R"),
    ("worktree", "$S"),
    ("request_id", "$T"),
    ("focus", "$U"),
    ("state", "$V"),
    ("library", "$W"),
    ("error", "$X"),
    ("pending", "$Y"),
    ("completion_status", "$Z"),
];

#[derive(Debug, Default)]
struct Rewrites<'a> {
    literals: BTreeMap<&'a str, Vec<oxc::span::Span>>,
    names: Vec<(&'static str, &'static str)>,
    /// Start, end and what to write instead. They never overlap.
    edits: Vec<(usize, usize, String)>,
}

impl<'a> Rewrites<'a> {
    // Limit this to whole arguments and the right side of equality
    // tests. These positions accept a variable without changing parsing.
    fn literal(&mut self, value: &Expression<'a>) {
        let text = match value {
            Expression::StringLiteral(s) => Some(s.value),
            Expression::TemplateLiteral(t) => t.single_quasi(),
            _ => None,
        };
        // Only names that can be emitted verbatim inside a template.
        if let Some(text) = text.and_then(|s| s.as_str())
            && text.len() >= 4
            && text
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'-'))
        {
            self.literals.entry(text).or_default().push(value.span());
        }
    }
}

impl<'a> Visit<'a> for Rewrites<'a> {
    fn visit_binary_expression(&mut self, binary: &BinaryExpression<'a>) {
        if binary.operator.is_equality() {
            self.literal(&binary.right);
        }
        walk_binary_expression(self, binary);
    }

    fn visit_static_member_expression(&mut self, member: &StaticMemberExpression<'a>) {
        let name = member.property.name.as_str();
        if let Some((_, constant)) = self.names.iter().find(|(long, _)| *long == name) {
            let optional = if member.optional { "?." } else { "" };
            self.edits.push((
                member.object.span().end as usize,
                member.property.span.end as usize,
                format!("{optional}[{constant}]"),
            ));
        }
        walk_static_member_expression(self, member);
    }

    /// `setAttribute` turns its value into text by itself.
    fn visit_call_expression(&mut self, call: &CallExpression<'a>) {
        for argument in &call.arguments {
            if let Some(value) = argument.as_expression() {
                self.literal(value);
            }
        }
        if let Expression::StaticMemberExpression(callee) = &call.callee
            && callee.property.name == "setAttribute"
            && let [_, Argument::CallExpression(value)] = call.arguments.as_slice()
            && value.callee.is_specific_id("String")
            && let [text] = value.arguments.as_slice()
        {
            let (outer, inner) = (value.span, text.span());
            for (start, end) in [(outer.start, inner.start), (inner.end, outer.end)] {
                self.edits
                    .push((start as usize, end as usize, String::new()));
            }
        }
        walk_call_expression(self, call);
    }
}

/// Share property names and literal strings in the linked script.
fn share_names(body: &str) -> Result<String> {
    let allocator = Allocator::default();
    let parsed = Source::from_str(body, SourceType::mjs(), &allocator).parse();
    ensure!(
        parsed.diagnostics.is_empty(),
        "JavaScript parse errors: {:?}",
        parsed.diagnostics
    );
    // Never shadow a name the linked code already uses. A match in a
    // string or comment just leaves that property uncompressed.
    let mut rewrites = Rewrites {
        names: SHARED_NAMES
            .into_iter()
            .filter(|(name, key)| body.contains(name) && !body.contains(key))
            .collect(),
        ..Default::default()
    };
    rewrites.visit_program(&parsed.program);
    let mut constants = rewrites
        .names
        .iter()
        .map(|(long, constant)| format!("{constant}=`{long}`"))
        .collect::<Vec<_>>();

    // Reuse a property constant where possible. For the other most
    // frequent strings, allocate short names absent from the source.
    // Rare strings cost more to declare than they save under gzip.
    const MIN_USES: usize = 16;
    let mut keys = ('0'..='9')
        .map(|c| format!("${c}"))
        .chain(('A'..='Z').map(|c| format!("_{c}")))
        .filter(|key| !body.contains(key));
    let mut literals = rewrites.literals.into_iter().collect::<Vec<_>>();
    literals.sort_by_key(|(text, spans)| std::cmp::Reverse(spans.len() * text.len()));
    for (text, spans) in literals {
        let key = if let Some((_, name)) = rewrites.names.iter().find(|(name, _)| *name == text) {
            (*name).to_owned()
        } else if spans.len() >= MIN_USES
            && let Some(key) = keys.next()
        {
            constants.push(format!("{key}=`{text}`"));
            key
        } else {
            continue;
        };
        for span in spans {
            rewrites
                .edits
                .push((span.start as usize, span.end as usize, key.clone()));
        }
    }
    if rewrites.edits.is_empty() {
        return Ok(body.to_owned());
    }
    rewrites.edits.sort_unstable();
    let mut output = format!("const {};", constants.join(","));
    let mut kept = 0;
    for (start, end, read) in rewrites.edits {
        output.push_str(&body[kept..start]);
        output.push_str(&read);
        kept = end;
    }
    output.push_str(&body[kept..]);
    Ok(output)
}

// Trim between rules and declarations and before ordinary values. In particular,
// keep descendant combinators, calc() operators and custom property values.
fn compact_stylesheet(source: &str) -> String {
    use cssparser::{ParseError, Parser, Token};

    fn compact(
        parser: &mut Parser<'_>,
        source: &str,
        output: &mut String,
        kept: &mut usize,
        rules: bool,
    ) -> Result<(), ParseError<()>> {
        let mut between = true;
        let mut group = false;
        let mut trim_space = false;
        // Whether an ordinary declaration's value is being read.
        let mut value = false;
        // Whether only whitespace followed the last semicolon.
        let mut closed = false;
        let mut space = None;
        loop {
            let start = parser.position().byte_index();
            let Ok(token) = parser.next_including_whitespace_and_comments() else {
                // The last declaration of a block needs no semicolon.
                if closed && !rules {
                    output.push_str(&source[*kept..start]);
                    *kept = start;
                    output.pop();
                }
                break;
            };
            let before = space.take();
            if !matches!(token, Token::WhiteSpace(_)) {
                closed = matches!(token, Token::Semicolon);
            }
            let trim = std::mem::take(&mut trim_space);
            match token {
                Token::WhiteSpace(_) if between || trim => {}
                // No space counts after the comma of a selector list or of an
                // ordinary value. Keep the other spaces inside both.
                Token::Comma if rules || value => {
                    trim_space = true;
                    continue;
                }
                // Trim leading whitespace only after an ordinary declaration
                // name. Custom properties keep their exact token stream.
                Token::Ident(name) if between && !rules && !name.starts_with("--") => {
                    between = false;
                    trim_space = parser.try_parse(|p| p.expect_colon()).is_ok();
                    value = trim_space;
                    continue;
                }
                Token::Comment(comment)
                    if rules && between && !comment.starts_with(['!', '#', '@']) => {}
                Token::Comment(_) => continue,
                Token::WhiteSpace(text) if rules => {
                    // Counted from the end: a `[…]` before the space is only
                    // skipped on the way to it, so `start` is inside it.
                    space = Some(text.len());
                    continue;
                }
                Token::Function(_) | Token::ParenthesisBlock | Token::SquareBracketBlock
                    if rules || value =>
                {
                    between = false;
                    parser
                        .parse_nested_block(|inner| compact_inside(inner, source, output, kept))?;
                    continue;
                }
                Token::CurlyBracketBlock if rules => {
                    // A selector or condition ends at the brace by itself.
                    if let Some(length) = before {
                        output.push_str(&source[*kept..start - length]);
                        *kept = start;
                    }
                    parser
                        .parse_nested_block(|inner| compact(inner, source, output, kept, group))?;
                    group = false;
                    between = true;
                    continue;
                }
                Token::Semicolon => {
                    group = false;
                    value = false;
                    between = true;
                    continue;
                }
                other => {
                    if let Token::AtKeyword(name) = other {
                        group = matches!(&**name, "media" | "container" | "supports");
                    }
                    between = false;
                    continue;
                }
            };
            let end = parser.position().byte_index();
            output.push_str(&source[*kept..start]);
            *kept = end;
        }
        Ok(())
    }

    /// Arguments and attribute selectors: no space after a comma or colon and
    /// no quotes around a plain name.
    fn compact_inside(
        parser: &mut Parser<'_>,
        source: &str,
        output: &mut String,
        kept: &mut usize,
    ) -> Result<(), ParseError<()>> {
        let mut trim = false;
        loop {
            let start = parser.position().byte_index();
            let Ok(token) = parser.next_including_whitespace_and_comments() else {
                return Ok(());
            };
            let name = match token {
                Token::WhiteSpace(_) if std::mem::take(&mut trim) => String::new(),
                Token::QuotedString(text)
                    if source[..start].ends_with('=')
                        && text.starts_with(|c: char| c.is_ascii_alphabetic())
                        && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') =>
                {
                    text.to_string()
                }
                Token::Function(_) | Token::ParenthesisBlock | Token::SquareBracketBlock => {
                    trim = false;
                    parser
                        .parse_nested_block(|inner| compact_inside(inner, source, output, kept))?;
                    continue;
                }
                other => {
                    trim = matches!(other, Token::Comma | Token::Colon);
                    continue;
                }
            };
            output.push_str(&source[*kept..start]);
            output.push_str(&name);
            *kept = parser.position().byte_index();
        }
    }

    let mut output = String::with_capacity(source.len());
    let mut kept = 0;
    if compact(
        &mut Parser::new(source),
        source,
        &mut output,
        &mut kept,
        true,
    )
    .is_err()
    {
        return source.to_owned();
    }
    output.push_str(&source[kept..]);
    group_declarations(&output)
}

/// Orders the declarations of every plain rule by property family, so that
/// rules repeat each other's text and compress better. Declarations that can
/// override one another are of one family and keep their order.
fn group_declarations(css: &str) -> String {
    fn family(declaration: &str) -> &str {
        let name = declaration.split(':').next().unwrap_or_default();
        let name = name.strip_prefix("-webkit-").unwrap_or(name);
        match name.split('-').next().unwrap_or_default() {
            "line" | "letter" => "font",
            "top" | "right" | "bottom" | "left" => "inset",
            "row" | "column" | "columns" => "gap",
            "align" | "justify" => "place",
            "inline" => "width",
            "block" => "height",
            "white" => "text",
            family => family,
        }
    }

    let mut output = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(open) = rest.find(['{', '}']) {
        let (head, tail) = rest.split_at(open + 1);
        output.push_str(head);
        rest = tail;
        if !head.ends_with('{') {
            continue;
        }
        let end = rest.find(['{', '}']).unwrap_or(rest.len());
        let block = &rest[..end];
        // Leave nested rules, custom properties, text and `all` as they are.
        if rest[end..].starts_with('}')
            && !block.contains(['"', '\'', '\\'])
            && !block
                .split(';')
                .any(|part| part.starts_with("--") || part.contains("url("))
            && !block.contains("all:")
            && !block.contains("/*")
        {
            let mut declarations = block.split(';').collect::<Vec<_>>();
            declarations.sort_by_key(|declaration| family(declaration));
            output.push_str(&declarations.join(";"));
            rest = &rest[end..];
        }
    }
    output.push_str(rest);
    output
}

/// Give frequently repeated, stylesheet-only custom properties local names.
/// Scripts and SVG can also consume theme variables, so leave their names
/// alone. Never rewrite a string, URL, selector or an escaped identifier.
fn pack_theme(css: &str, external: &str) -> String {
    use cssparser::{ParseError, Parser, Token};
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct Property {
        declared: bool,
        other_use: bool,
        positions: Vec<usize>,
    }

    fn collect<'a>(
        parser: &mut Parser<'_>,
        css: &'a str,
        properties: &mut BTreeMap<&'a str, Property>,
    ) -> Result<(), ParseError<()>> {
        loop {
            let start = parser.position().byte_index();
            let Ok(token) = parser.next_including_whitespace_and_comments() else {
                return Ok(());
            };
            match token {
                Token::Ident(name) if name.starts_with("--") => {
                    let end = parser.position().byte_index();
                    let property = properties.entry(&css[start..end]).or_default();
                    if css[..start].ends_with(['{', ';']) && css[end..].starts_with(':') {
                        property.declared = true;
                    } else if !css[..start].ends_with("var(") {
                        property.other_use = true;
                    }
                    property.positions.push(start);
                }
                Token::Function(_)
                | Token::ParenthesisBlock
                | Token::CurlyBracketBlock
                | Token::SquareBracketBlock => {
                    parser.parse_nested_block(|inner| collect(inner, css, properties))?;
                }
                _ => {}
            }
        }
    }

    let mut properties = BTreeMap::new();
    if css.contains('\\') || collect(&mut Parser::new(css), css, &mut properties).is_err() {
        return css.to_owned();
    }
    let aliases = ('A'..='Z').filter(|letter| {
        let short = format!("--{letter}");
        !css.contains(&short) && !external.contains(&short)
    });
    let mut private: Vec<_> = properties
        .into_iter()
        .filter(|(name, property)| {
            property.declared
                && !property.other_use
                && property.positions.len() >= 4
                && !external.contains(*name)
        })
        .collect();
    // Distribute the short names to the most frequent variables. Ties
    // retain the sorted map order, so repeated builds are deterministic.
    private.sort_by_key(|(_, property)| std::cmp::Reverse(property.positions.len()));
    let mut edits = Vec::new();
    for ((name, property), short) in private.into_iter().zip(aliases) {
        for start in property.positions {
            edits.push((start, name.len(), short));
        }
    }
    edits.sort_unstable();
    let mut packed = String::with_capacity(css.len());
    let mut kept = 0;
    for (start, width, short) in edits {
        packed.push_str(&css[kept..start]);
        packed.push_str("--");
        packed.push(short);
        kept = start + width;
    }
    packed.push_str(&css[kept..]);
    packed
}

fn write_changed(path: &Path, bytes: &[u8]) -> Result<()> {
    if fs::read(path).ok().as_deref() != Some(bytes) {
        fs::write(path, bytes).with_context(|| format!("Write {}", path.display()))?;
    }
    Ok(())
}

fn etag(body: &[u8]) -> String {
    let hash = body.iter().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("\"{hash:016x}\"")
}

fn minify(text: &str, unused: CompressOptionsUnused) -> Result<(String, BTreeSet<String>)> {
    let allocator = Allocator::default();
    let parsed = Source::from_str(text, SourceType::mjs(), &allocator).parse();
    ensure!(
        parsed.diagnostics.is_empty(),
        "JavaScript parse errors: {:?}",
        parsed.diagnostics
    );
    let mut program = parsed.program;
    let mut imports = Imports::default();
    imports.visit_program(&program);
    ensure!(!imports.computed, "UI imports must name a literal module");
    // Keep global and property reads observable, including browser getters.
    // Only local bindings are mangled, never public properties.
    let result = Minifier::new(MinifierOptions {
        compress: Some(CompressOptions {
            unused,
            // Local function and class names are already mangled below.
            // Allow the compressor to fold such bindings as well.
            keep_names: CompressOptions::smallest().keep_names,
            ..CompressOptions::safest()
        }),
        mangle: Some(Default::default()),
        mangle_properties: None,
    })
    .minify(&allocator, &mut program);
    let code = Codegen::new()
        .with_options(CodegenOptions {
            minify: true,
            comments: CommentOptions::disabled(),
            ..CodegenOptions::default()
        })
        .with_scoping(result.scoping)
        .with_private_member_mappings(result.class_private_mappings)
        .build(&program)
        .code;
    let check_allocator = Allocator::default();
    let checked = Source::from_str(&code, SourceType::mjs(), &check_allocator).parse();
    ensure!(
        checked.diagnostics.is_empty(),
        "Optimized JavaScript parse errors: {:?}",
        checked.diagnostics
    );
    let mut checked_imports = Imports::default();
    checked_imports.visit_program(&checked.program);
    ensure!(
        !checked_imports.computed && checked_imports.modules == imports.modules,
        "Optimization changed the module graph: {:?} -> {:?}; computed imports: {}",
        imports.modules,
        checked_imports.modules,
        checked_imports.computed
    );
    Ok((code, imports.modules))
}

#[derive(Debug, Default)]
struct Imports {
    modules: BTreeSet<String>,
    computed: bool,
}

impl Imports {
    fn add(&mut self, value: oxc::str::JSStr<'_>) {
        if let Some(value) = value.as_str() {
            self.modules.insert(value.to_owned());
        } else {
            self.computed = true;
        }
    }

    fn module_expression(&mut self, source: &Expression<'_>) {
        match source {
            Expression::StringLiteral(source) => self.add(source.value),
            Expression::TemplateLiteral(template)
                if template.expressions.is_empty() && template.quasis.len() == 1 =>
            {
                if let Some(value) = template.quasis[0].value.cooked {
                    self.add(value);
                } else {
                    self.computed = true;
                }
            }
            Expression::ParenthesizedExpression(expression) => {
                self.module_expression(&expression.expression)
            }
            _ => self.computed = true,
        }
    }
}

impl<'a> Visit<'a> for Imports {
    fn visit_import_declaration(&mut self, declaration: &ImportDeclaration<'a>) {
        self.add(declaration.source.value);
    }

    fn visit_export_from_declaration(&mut self, declaration: &ExportFromDeclaration<'a>) {
        self.add(declaration.source.value);
    }

    fn visit_export_all_declaration(&mut self, declaration: &ExportAllDeclaration<'a>) {
        self.add(declaration.source.value);
    }

    fn visit_import_expression(&mut self, expression: &ImportExpression<'a>) {
        self.module_expression(&expression.source);
        oxc::ast_visit::walk::walk_import_expression(self, expression);
    }
}
