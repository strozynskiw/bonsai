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
use oxc::minifier::{CompressOptions, Minifier, MinifierOptions};
use oxc::parser::Source;
use oxc::span::SourceType;

const MAX_GZIP_BYTES: usize = 100_000;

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
    let mut assets = String::from("pub(crate) const ASSETS: &[Asset] = &[\n");
    let mut graph = String::from("#[cfg(test)] const MODULE_IMPORTS: &[(&str, &[&str])] = &[\n");
    let mut names = BTreeSet::new();
    let mut imports = Vec::new();
    let mut gzip_bytes = 0;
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
        let (body, modules) = if path.extension().is_some_and(|extension| extension == "js") {
            minify(&original).with_context(|| format!("Optimize {name}"))?
        } else if path.extension().is_some_and(|extension| extension == "css") {
            (compact_stylesheet(&original), BTreeSet::new())
        } else {
            (original, BTreeSet::new())
        };
        // Three passes keep the UI within the embedded size budget while
        // avoiding the cost of the default fifteen on every UI rebuild.
        let mut compressed = Vec::new();
        zopfli::compress(
            zopfli::Options {
                iteration_count: NonZeroU64::new(3)
                    .context("Zopfli needs a positive pass count")?,
                ..Default::default()
            },
            zopfli::Format::Gzip,
            body.as_bytes(),
            &mut compressed,
        )
        .with_context(|| format!("Compress {name}"))?;
        gzip_bytes += compressed.len();
        write_changed(&target.join(name), body.as_bytes())?;
        write_changed(&target.join(format!("{name}.gz")), &compressed)?;
        let route = if name == "index.html" {
            "/".to_owned()
        } else {
            format!("/ui/{name}")
        };
        assets.push_str(&format!("Asset {{ path: {route:?}, content_type: {content_type:?}, body: include_bytes!(concat!(env!(\"OUT_DIR\"), \"/ui/{name}\")), gzip: include_bytes!(concat!(env!(\"OUT_DIR\"), \"/ui/{name}.gz\")), etag: {:?}, gzip_etag: {:?} }},\n", etag(body.as_bytes()), etag(&compressed)));
        if content_type.starts_with("text/javascript") {
            graph.push_str(&format!(
                "({route:?}, &{:?}),\n",
                modules.iter().collect::<Vec<_>>()
            ));
            imports.extend(modules.into_iter().map(|module| (name.to_owned(), module)));
        }
        names.insert(name.to_owned());
    }
    for required in ["index.html", "style.css", "app.js"] {
        ensure!(
            names.contains(required),
            "Missing required UI asset {required}"
        );
    }
    for (from, module) in imports {
        let target = module
            .strip_prefix("./")
            .with_context(|| format!("{from} imports {module} outside the UI"))?;
        ensure!(
            target.ends_with(".js") && names.contains(target),
            "{from} imports missing JavaScript asset {module}"
        );
    }
    ensure!(
        gzip_bytes < MAX_GZIP_BYTES,
        "Embedded UI is {gzip_bytes} gzip bytes; budget is below {MAX_GZIP_BYTES}. Optimize the assets before shipping."
    );
    assets.push_str("];\n");
    graph.push_str("];\n");
    assets.push_str(&graph);
    write_changed(&output.join("ui-assets.rs"), assets.as_bytes())?;
    Ok(())
}

// Only skip whitespace between complete rules or declarations. In particular,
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
        loop {
            let start = parser.position().byte_index();
            let Ok(token) = parser.next_including_whitespace_and_comments() else {
                break;
            };
            match token {
                Token::WhiteSpace(_) if between => {}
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

fn minify(text: &str) -> Result<(String, BTreeSet<String>)> {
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
    // Keep names and unused declarations during compression. The conservative
    // preset treats global and property reads as observable (browser getters).
    // Only local bindings are mangled, never public properties.
    let result = Minifier::new(MinifierOptions {
        compress: Some(CompressOptions::safest()),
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
