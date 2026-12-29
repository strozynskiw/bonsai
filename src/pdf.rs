//! Text from PDF files.
//!
//! A PDF can come from anywhere, and a broken or hostile one can make a parser
//! panic, overflow its stack, loop, or fill the memory. So the file is parsed by
//! a second, short-lived bonsai process with limits on memory and time. Whatever
//! happens there, the session only sees an error.

use std::fmt::Write as _;
use std::io::Read;
use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::time::Duration;

use pdf_extract::{ConvertToFmt, Document, Error as ParserError, PlainTextOutput};
use serde::{Deserialize, Serialize};

/// First argument that turns this binary into the parser process.
const HELPER_ARG: &str = "__pdf-text";
/// Most pages one call returns.
pub(crate) const MAX_PAGES: usize = 20;
const MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;
#[cfg(unix)]
const MAX_MEMORY_BYTES: u64 = 1024 * 1024 * 1024;
const TIME_LIMIT: Duration = Duration::from_secs(20);
/// Enough of the start to find the header, which may follow other bytes.
const HEADER_WINDOW: u64 = 1024;
const HEADER: &[u8] = b"%PDF-";

#[derive(Debug, thiserror::Error)]
pub(crate) enum PdfError {
    #[error("The PDF has {size} bytes, more than the limit of {MAX_FILE_BYTES}")]
    TooLarge { size: u64 },
    #[error("The PDF is encrypted and needs a password. Save a copy without one to read it")]
    Encrypted,
    #[error("The PDF is damaged or incomplete: {0}")]
    Damaged(String),
    #[error("There is no page {first}. The last page of the PDF is {total}")]
    NoSuchPage { first: usize, total: usize },
    #[cfg_attr(test, expect(dead_code, reason = "unit tests parse in this process"))]
    #[error("The PDF took longer than {} seconds to read. Ask for fewer pages", TIME_LIMIT.as_secs())]
    TooSlow,
    #[error("The PDF could not be read: it is broken, or needs too much memory")]
    ParserDied,
    #[error("The PDF could not be opened: {0}")]
    Io(#[from] std::io::Error),
}

/// Which part of a file to return.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PageRequest {
    /// 1-based.
    pub(crate) first: usize,
    pub(crate) count: usize,
    pub(crate) max_chars: usize,
}

/// The pages that were read, in order. They end early where the next page would
/// exceed [`PageRequest::max_chars`].
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct PdfText {
    total_pages: usize,
    pages: Vec<Page>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Page {
    number: usize,
    text: String,
    state: PageState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum PageState {
    Complete,
    /// This page alone exceeds the character limit.
    Cut,
    /// The parser gave up part way.
    Broken,
}

/// What the parser process prints.
#[derive(Debug, Serialize, Deserialize)]
enum Reply {
    Text(PdfText),
    Encrypted,
    Damaged(String),
    NoSuchPage { total: usize },
}

/// Whether the file starts like a PDF, whatever its name.
pub(crate) async fn is_pdf(path: &Path) -> std::io::Result<bool> {
    use tokio::io::AsyncReadExt;
    let mut start = Vec::new();
    tokio::fs::File::open(path)
        .await?
        .take(HEADER_WINDOW)
        .read_to_end(&mut start)
        .await?;
    Ok(has_pdf_header(path, &start))
}

/// Apply the same PDF detection window to a prefix buffered by another reader.
pub(crate) fn has_pdf_header(path: &Path, prefix: &[u8]) -> bool {
    let start = &prefix[..prefix.len().min(HEADER_WINDOW as usize)];
    let named_pdf = path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("pdf"));
    start.starts_with(HEADER)
        || (named_pdf && start.windows(HEADER.len()).any(|window| window == HEADER))
}

/// Read the text of some pages.
///
/// # Errors
/// When the file is too large, encrypted or damaged, has no such page, or the
/// parser ran into its time or memory limit.
pub(crate) async fn read(path: &Path, request: PageRequest) -> Result<PdfText, PdfError> {
    let file = tokio::fs::File::open(path).await?;
    let size = file.metadata().await?.len();
    if size > MAX_FILE_BYTES {
        return Err(PdfError::TooLarge { size });
    }
    match parse_apart(file.into_std().await, request).await? {
        Reply::Text(text) => Ok(text),
        Reply::Encrypted => Err(PdfError::Encrypted),
        Reply::Damaged(reason) => Err(PdfError::Damaged(reason)),
        Reply::NoSuchPage { total } => Err(PdfError::NoSuchPage {
            first: request.first,
            total,
        }),
    }
}

/// Run the parser in its own process. The file is its standard input, so it
/// needs no path and no rights of its own.
#[cfg(not(test))]
async fn parse_apart(file: std::fs::File, request: PageRequest) -> Result<Reply, PdfError> {
    use std::process::Stdio;
    use tokio::io::AsyncReadExt;

    // An update can replace the file behind `current_exe`; Linux still has the
    // running one here.
    let program = if cfg!(target_os = "linux") {
        "/proc/self/exe".into()
    } else {
        std::env::current_exe()?
    };
    let mut child = tokio::process::Command::new(program)
        .arg(HELPER_ARG)
        .args([request.first, request.count, request.max_chars].map(|value| value.to_string()))
        .env_clear()
        .stdin(Stdio::from(file))
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let stdout = child.stdout.take().ok_or(PdfError::ParserDied)?;
    // JSON needs at most six bytes for a character of four bytes or fewer.
    let reply_limit = request
        .max_chars
        .saturating_mul(6)
        .saturating_add(64 * 1024);
    let answer = async {
        let mut reply = Vec::new();
        stdout
            .take(reply_limit as u64)
            .read_to_end(&mut reply)
            .await?;
        Ok::<_, std::io::Error>((child.wait().await?, reply))
    };
    let (status, reply) = tokio::time::timeout(TIME_LIMIT, answer)
        .await
        .map_err(|_elapsed| PdfError::TooSlow)??;
    if !status.success() {
        return Err(PdfError::ParserDied);
    }
    serde_json::from_slice(&reply).map_err(|_error| PdfError::ParserDied)
}

/// The unit test binary cannot start itself as the parser. The separate process
/// is covered by `tests/surface_smoke.rs`.
#[cfg(test)]
async fn parse_apart(file: std::fs::File, request: PageRequest) -> Result<Reply, PdfError> {
    tokio::task::spawn_blocking(move || parse(file, request))
        .await
        .map_err(|_error| PdfError::ParserDied)?
        .map_err(PdfError::Io)
}

/// Become the parser when this process was started as one. Returns only when it
/// was not, or with an exit code.
pub(crate) fn run_helper() -> Option<i32> {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() != Some(HELPER_ARG) {
        return None;
    }
    let mut number = || args.next()?.parse::<usize>().ok();
    let request = (|| {
        Some(PageRequest {
            first: number()?,
            count: number()?,
            max_chars: number()?,
        })
    })();
    let Some(request) = request else {
        return Some(2);
    };
    if limit_resources().is_err() {
        return Some(3);
    }
    // The parent reports the failure; a panic message would go nowhere.
    std::panic::set_hook(Box::new(|_panic| {}));
    let reply = parse(std::io::stdin().lock(), request);
    let written =
        reply.and_then(|reply| Ok(serde_json::to_writer(std::io::stdout().lock(), &reply)?));
    Some(i32::from(written.is_err()))
}

#[cfg(unix)]
fn limit_resources() -> nix::Result<()> {
    use nix::sys::resource::{Resource, setrlimit};
    setrlimit(Resource::RLIMIT_CORE, 0, 0)?;
    let seconds = TIME_LIMIT.as_secs();
    setrlimit(Resource::RLIMIT_CPU, seconds, seconds)?;
    let memory = setrlimit(Resource::RLIMIT_AS, MAX_MEMORY_BYTES, MAX_MEMORY_BYTES);
    // macOS may refuse this one. The time limit still holds there.
    if cfg!(target_os = "macos") {
        return Ok(());
    }
    memory
}

#[cfg(not(unix))]
fn limit_resources() -> std::io::Result<()> {
    Ok(())
}

fn parse(mut file: impl Read, request: PageRequest) -> std::io::Result<Reply> {
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let reply = std::panic::catch_unwind(AssertUnwindSafe(|| parse_document(&bytes, request)));
    Ok(reply.unwrap_or_else(|_panic| Reply::Damaged("its structure makes no sense".to_owned())))
}

fn parse_document(bytes: &[u8], request: PageRequest) -> Reply {
    let document = match Document::load_mem(bytes) {
        Ok(document) => document,
        Err(ParserError::InvalidPassword | ParserError::Decryption(_)) => return Reply::Encrypted,
        Err(error) => return Reply::Damaged(error.to_string()),
    };
    // Many files are encrypted only to restrict printing. Loading decrypts those
    // and drops this entry.
    if document.trailer.get(b"Encrypt").is_ok() {
        return Reply::Encrypted;
    }
    // A rebuilt cross-reference table can silently restore old revisions
    // or omit pages. Only trust the document's own index.
    if document.xref_recovery.is_some() {
        return Reply::Damaged("its cross-reference table is missing or invalid".to_owned());
    }
    let total_pages = document.get_pages().len();
    if total_pages == 0 {
        return Reply::Damaged("it has no pages".to_owned());
    }
    if request.first == 0 || request.first > total_pages {
        return Reply::NoSuchPage { total: total_pages };
    }
    let last = request
        .first
        .saturating_add(request.count.saturating_sub(1))
        .min(total_pages);
    let mut left = request.max_chars;
    let mut pages = Vec::new();
    for number in request.first..=last {
        let page = parse_page(&document, number, left);
        // A page that no longer fits comes whole with the next call.
        if page.state == PageState::Cut && !pages.is_empty() {
            break;
        }
        left = left.saturating_sub(page.text.chars().count());
        pages.push(page);
        if left == 0 {
            break;
        }
    }
    // An unreadable page keeps its number in a mixed range. If no page
    // yielded even a partial result, the read itself failed.
    if pages
        .iter()
        .all(|page| page.state == PageState::Broken && page.text.is_empty())
    {
        return Reply::Damaged(format!(
            "none of the requested pages could be read ({total_pages} in the file)"
        ));
    }
    Reply::Text(PdfText { total_pages, pages })
}

fn parse_page(document: &Document, number: usize, max_chars: usize) -> Page {
    let mut raw = LimitedText {
        text: String::new(),
        // Layout adds blank lines that `tidy` removes again.
        left: max_chars.saturating_mul(2),
    };
    let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let mut output = PlainTextOutput::new(&mut raw);
        u32::try_from(number)
            .is_ok_and(|page| pdf_extract::output_doc_page(document, &mut output, page).is_ok())
    }));
    let overflowed = raw.left == 0;
    let mut text = tidy(&raw.text);
    let cut = text.char_indices().nth(max_chars).map(|(at, _)| at);
    if let Some(at) = cut {
        text.truncate(at);
    }
    let state = if cut.is_some() || overflowed {
        PageState::Cut
    } else if matches!(outcome, Ok(true)) {
        PageState::Complete
    } else {
        PageState::Broken
    };
    Page {
        number,
        text,
        state,
    }
}

/// Collects text and refuses more once it is full, which stops the parser.
struct LimitedText {
    text: String,
    left: usize,
}

impl std::fmt::Write for LimitedText {
    fn write_str(&mut self, part: &str) -> std::fmt::Result {
        for character in part.chars() {
            self.left = self.left.checked_sub(1).ok_or(std::fmt::Error)?;
            self.text.push(character);
        }
        Ok(())
    }
}

impl<'a> ConvertToFmt for &'a mut LimitedText {
    type Writer = &'a mut LimitedText;

    fn convert(self) -> Self::Writer {
        self
    }
}

/// Drop control characters, trailing spaces and repeated blank lines.
fn tidy(raw: &str) -> String {
    let mut text = String::with_capacity(raw.len());
    let mut blank = 0;
    for line in raw.lines() {
        let line: String = line
            .chars()
            .filter(|character| *character == '\t' || !character.is_control())
            .collect();
        let line = line.trim_end();
        if line.is_empty() {
            blank += 1;
            continue;
        }
        if !text.is_empty() {
            text.push_str(if blank > 0 { "\n\n" } else { "\n" });
        }
        blank = 0;
        text.push_str(line);
    }
    text
}

impl PdfText {
    /// The text with page numbers, what is missing, and how to get it.
    pub(crate) fn render(&self) -> String {
        let mut out = String::new();
        let (first, last) = match (self.pages.first(), self.pages.last()) {
            (Some(first), Some(last)) => (first.number, last.number),
            _ => return format!("[PDF with {} pages]", self.total_pages),
        };
        let range = if first == last {
            format!("page {first}")
        } else {
            format!("pages {first}-{last}")
        };
        let _ = writeln!(out, "[PDF, {range} of {}]", self.total_pages);
        let no_text = self.pages.iter().all(|page| page.text.is_empty());
        for page in &self.pages {
            if no_text && page.state == PageState::Complete {
                continue;
            }
            let _ = writeln!(out, "\n--- page {} ---", page.number);
            if !page.text.is_empty() {
                let _ = writeln!(out, "{}", page.text);
            }
            match page.state {
                PageState::Complete if page.text.is_empty() => {
                    out.push_str("[No text on this page. It may be an image.]\n");
                }
                PageState::Complete => {}
                PageState::Cut => out.push_str("[This page is longer; its end is missing.]\n"),
                PageState::Broken => out.push_str("[Part of this page could not be read.]\n"),
            }
        }
        if no_text
            && self
                .pages
                .iter()
                .all(|page| page.state == PageState::Complete)
        {
            out.push_str(
                "\n[These pages have no text. They are probably scanned images, which bonsai \
                 cannot turn into text.]\n",
            );
        }
        if last < self.total_pages {
            let _ = writeln!(
                out,
                "\n[There are more pages. Read this file with offset {} to go on.]",
                last + 1
            );
        }
        out
    }
}

#[cfg(test)]
#[path = "../tests/support/pdf.rs"]
pub(crate) mod sample;

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: PageRequest = PageRequest {
        first: 1,
        count: MAX_PAGES,
        max_chars: 30_000,
    };

    async fn read_bytes(bytes: &[u8], request: PageRequest) -> Result<String, PdfError> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file.pdf");
        std::fs::write(&path, bytes).unwrap();
        read(&path, request).await.map(|text| text.render())
    }

    #[tokio::test]
    async fn positioned_words_keep_spaces_lines_and_the_character_budget() {
        // WinAnsi text in three separate runs, with no literal spaces or newlines.
        let stream =
            b"BT /F1 12 Tf 72 720 Td (Caf\xe9) Tj 72 0 Td (bleu) Tj -72 -14 Td (fin) Tj ET";
        let bytes = sample::document(&[stream.to_vec()], "", "/MediaBox [0 0 612 792]");
        let text = read_bytes(&bytes, ALL).await.unwrap();
        assert_eq!(
            text,
            "[PDF, page 1 of 1]\n\n--- page 1 ---\nCafé bleu\nfin\n"
        );

        let cut = read_bytes(
            &bytes,
            PageRequest {
                max_chars: 4,
                ..ALL
            },
        )
        .await
        .unwrap();
        assert_eq!(
            cut,
            "[PDF, page 1 of 1]\n\n--- page 1 ---\nCafé\n[This page is longer; its end is missing.]\n"
        );
    }

    #[tokio::test]
    async fn every_page_comes_with_its_number() {
        let text = read_bytes(&sample::pages(&["Alpha one", "Beta two"]), ALL)
            .await
            .unwrap();
        assert_eq!(
            text,
            "[PDF, pages 1-2 of 2]\n\n--- page 1 ---\nAlpha one\n\n--- page 2 ---\nBeta two\n"
        );
    }

    #[tokio::test]
    async fn page_streams_follow_the_contents_array_and_share_text_state() {
        let text = read_bytes(&sample::split_contents(), ALL).await.unwrap();
        assert_eq!(text, "[PDF, page 1 of 1]\n\n--- page 1 ---\nNorth South\n");
    }

    #[tokio::test]
    async fn a_range_returns_only_those_pages_and_names_the_next() {
        let request = PageRequest {
            first: 2,
            count: 1,
            ..ALL
        };
        let text = read_bytes(&sample::pages(&["Alpha", "Beta", "Gamma"]), request)
            .await
            .unwrap();
        assert!(text.contains("--- page 2 ---\nBeta"), "{text}");
        assert!(!text.contains("Alpha") && !text.contains("Gamma"), "{text}");
        assert!(text.contains("Read this file with offset 3"), "{text}");

        let beyond = PageRequest { first: 9, ..ALL };
        let error = read_bytes(&sample::pages(&["Alpha"]), beyond)
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "There is no page 9. The last page of the PDF is 1"
        );
    }

    #[tokio::test]
    async fn a_page_that_does_not_fit_waits_for_the_next_call() {
        let long = "word ".repeat(100);
        let bytes = sample::pages(&[&long, &long, &long]);
        let request = PageRequest {
            max_chars: 700,
            ..ALL
        };
        let text = read_bytes(&bytes, request).await.unwrap();
        assert!(text.starts_with("[PDF, page 1 of 3]"), "{text}");
        assert!(!text.contains("its end is missing"), "{text}");
        assert!(text.contains("offset 2 to go on"), "{text}");

        let request = PageRequest {
            max_chars: 100,
            ..ALL
        };
        let text = read_bytes(&bytes, request).await.unwrap();
        assert!(text.contains("its end is missing"), "{text}");
    }

    #[tokio::test]
    async fn a_scan_says_that_it_has_no_text() {
        let text = read_bytes(&sample::pages(&["", ""]), ALL).await.unwrap();
        assert!(text.contains("probably scanned images"), "{text}");
        let mixed = read_bytes(&sample::pages(&["Cover", ""]), ALL)
            .await
            .unwrap();
        assert!(
            mixed.contains("--- page 2 ---\n[No text on this page."),
            "{mixed}"
        );
    }

    #[tokio::test]
    async fn broken_files_give_clear_errors() {
        let whole = sample::pages(&["Alpha", "Beta"]);
        // All page objects survive, but the revision index and trailer are gone.
        let xref = whole.windows(6).position(|w| w == b"\nxref\n").unwrap();
        for bytes in [
            &whole[..=xref],
            &whole[..whole.len() / 2],
            &whole[..20],
            b"%PDF-1.7\n".as_slice(),
        ] {
            let error = read_bytes(bytes, ALL).await.unwrap_err();
            assert!(matches!(error, PdfError::Damaged(_)), "{error:?}");
        }
        let error = read_bytes(&sample::encrypted(), ALL).await.unwrap_err();
        assert!(matches!(error, PdfError::Encrypted), "{error:?}");
    }

    #[tokio::test]
    async fn an_oversized_file_is_refused_before_it_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("huge.pdf");
        std::fs::File::create(&path)
            .unwrap()
            .set_len(MAX_FILE_BYTES + 1)
            .unwrap();
        let error = read(&path, ALL).await.unwrap_err();
        assert!(matches!(error, PdfError::TooLarge { .. }), "{error:?}");
    }

    #[tokio::test]
    async fn one_bad_page_does_not_hide_the_others() {
        let text = read_bytes(&sample::with_a_page_without_size(), ALL)
            .await
            .unwrap();
        assert!(
            text.contains("--- page 1 ---\n[Part of this page"),
            "{text}"
        );
        assert!(text.contains("--- page 2 ---\nStill here"), "{text}");
    }

    #[tokio::test]
    async fn the_header_decides_and_not_only_the_name() {
        let dir = tempfile::tempdir().unwrap();
        let check = async |name: &str, bytes: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            is_pdf(&path).await.unwrap()
        };
        assert!(check("report", b"%PDF-1.4").await);
        assert!(check("report.PDF", b"junk\n%PDF-1.4").await);
        assert!(!check("notes.md", b"a PDF starts with %PDF-1.4").await);
        assert!(!check("fake.pdf", b"plain text").await);
    }

    #[test]
    fn tidy_keeps_paragraphs_and_drops_control_characters() {
        assert_eq!(tidy("\n\n\na  \nb\n\n\n\nc\u{1b}[31m\n"), "a\nb\n\nc[31m");
    }
}
