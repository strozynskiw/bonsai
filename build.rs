//! Compile the browser assets without a separate frontend toolchain.
use std::collections::BTreeSet;
use std::fs;
use std::num::NonZeroU64;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use oxc::allocator::Allocator;
use oxc::ast::ast::{
    ExportAllDeclaration, ExportFromDeclaration, Expression, ImportDeclaration, ImportExpression,
};
use oxc::ast_visit::Visit;
use oxc::codegen::{Codegen, CodegenOptions, CommentOptions};
use oxc::minifier::{CompressOptions, CompressOptionsUnused, Minifier, MinifierOptions};
use oxc::parser::Source;
use oxc::span::SourceType;

// Includes the chat timeline, split review, sidebar, Mission Control, Settings,
// context editing, responsive planning and the agent, skill and MCP pages.
const MAX_GZIP_BYTES: usize = 157_000;

fn main() -> Result<()> {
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
    let mut gzip_bytes = 0;
    for (name, content_type, mut body) in sources {
        if name == "app.js" {
            body = bundle(&source_dir)?;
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
    Ok(body)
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
        loop {
            let start = parser.position().byte_index();
            let Ok(token) = parser.next_including_whitespace_and_comments() else {
                break;
            };
            let trim = std::mem::take(&mut trim_space);
            match token {
                Token::WhiteSpace(_) if between || trim => {}
                // Selector lists can break across lines. Keep spaces inside
                // selectors and leave commas in declaration values alone.
                Token::Comma if rules => {
                    trim_space = true;
                    continue;
                }
                // Trim leading whitespace only after an ordinary declaration
                // name. Custom properties keep their exact token stream.
                Token::Ident(name) if between && !rules && !name.starts_with("--") => {
                    between = false;
                    trim_space = parser.try_parse(|p| p.expect_colon()).is_ok();
                    continue;
                }
                Token::Comment(comment)
                    if rules && between && !comment.starts_with(['!', '#', '@']) => {}
                Token::Comment(_) => continue,
                Token::CurlyBracketBlock if rules => {
                    parser
                        .parse_nested_block(|inner| compact(inner, source, output, kept, group))?;
                    group = false;
                    between = true;
                    continue;
                }
                Token::Semicolon => {
                    group = false;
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
    output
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
