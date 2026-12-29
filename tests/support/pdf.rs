//! Small PDF files, written by hand so tests need no binary fixtures.

/// One page per text. An empty text gives a page without any.
pub(crate) fn pages(texts: &[&str]) -> Vec<u8> {
    let contents: Vec<Vec<u8>> = texts.iter().map(|text| show(text)).collect();
    document(&contents, "", "/MediaBox [0 0 612 792]")
}

fn show(text: &str) -> Vec<u8> {
    if text.is_empty() {
        return Vec::new();
    }
    format!("BT /F1 12 Tf 72 720 Td ({text}) Tj ET").into_bytes()
}

/// A text object starts in a compressed stream and ends in a plain stream.
/// The /Contents order deliberately differs from the object numbers.
#[allow(dead_code)]
pub(crate) fn split_contents() -> Vec<u8> {
    use flate2::{Compression, write::ZlibEncoder};
    use std::io::Write;

    let mut objects = objects(
        &[b"72 0 Td (South) Tj ET".to_vec()],
        "/MediaBox [0 0 612 792]",
    );
    objects[2] = String::from_utf8_lossy(&objects[2])
        .replace("/Contents 4 0 R", "/Contents [6 0 R 4 0 R]")
        .into_bytes();

    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(b"BT /F1 12 Tf 72 720 Td (North) Tj ")
        .unwrap();
    let start = encoder.finish().unwrap();
    let mut stream = format!(
        "<< /Length {} /Filter /FlateDecode >>\nstream\n",
        start.len()
    )
    .into_bytes();
    stream.extend_from_slice(&start);
    stream.extend_from_slice(b"\nendstream");
    objects.push(stream);
    assemble(&objects, "")
}

/// A valid page tree whose first page object is missing.
#[allow(dead_code)]
pub(crate) fn missing_first_page() -> Vec<u8> {
    let mut objects = objects(&[show("Lost"), show("Beta")], "/MediaBox [0 0 612 792]");
    objects[2] = b"null".to_vec();
    assemble(&objects, "")
}

/// The first page has no size, which the parser does not expect.
#[allow(dead_code)]
pub(crate) fn with_a_page_without_size() -> Vec<u8> {
    let mut objects = objects(
        &[show("Lost"), show("Still here")],
        "/MediaBox [0 0 612 792]",
    );
    objects[2] = String::from_utf8_lossy(&objects[2])
        .replace("/MediaBox [0 0 612 792]", "")
        .into_bytes();
    assemble(&objects, "")
}

/// Encrypted with a password that nobody has.
#[allow(dead_code)]
pub(crate) fn encrypted() -> Vec<u8> {
    let secret = "00".repeat(32);
    document(
        &[show("Secret")],
        &format!(
            "/Encrypt << /Filter /Standard /V 1 /R 2 /P -4 /O <{secret}> /U <{secret}> >> \
             /ID [<00112233445566778899aabbccddeeff> <00112233445566778899aabbccddeeff>]"
        ),
        "/MediaBox [0 0 612 792]",
    )
}

pub(crate) fn document(contents: &[Vec<u8>], trailer: &str, page: &str) -> Vec<u8> {
    assemble(&objects(contents, page), trailer)
}

/// Catalog, page tree, then a page and its content for each entry, then a font.
fn objects(contents: &[Vec<u8>], page: &str) -> Vec<Vec<u8>> {
    let font = 3 + contents.len() * 2;
    let kids: Vec<String> = (0..contents.len())
        .map(|index| format!("{} 0 R", 3 + index * 2))
        .collect();
    let mut objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            contents.len()
        )
        .into_bytes(),
    ];
    for (index, content) in contents.iter().enumerate() {
        objects.push(
            format!(
                "<< /Type /Page /Parent 2 0 R {page} /Contents {} 0 R \
                 /Resources << /Font << /F1 {font} 0 R >> >> >>",
                4 + index * 2
            )
            .into_bytes(),
        );
        let mut stream = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
        stream.extend_from_slice(content);
        stream.extend_from_slice(b"\nendstream");
        objects.push(stream);
    }
    objects.push(
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_vec(),
    );
    objects
}

fn assemble(objects: &[Vec<u8>], trailer: &str) -> Vec<u8> {
    let mut file = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(file.len());
        file.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
        file.extend_from_slice(object);
        file.extend_from_slice(b"\nendobj\n");
    }
    let table = file.len();
    let count = objects.len() + 1;
    file.extend_from_slice(format!("xref\n0 {count}\n0000000000 65535 f \n").as_bytes());
    for offset in offsets {
        file.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    file.extend_from_slice(
        format!("trailer\n<< /Size {count} /Root 1 0 R {trailer} >>\nstartxref\n{table}\n%%EOF\n")
            .as_bytes(),
    );
    file
}

/// A page whose text is drawn 10^10 times by forms that call each other.
#[allow(dead_code)]
pub(crate) fn form_bomb() -> Vec<u8> {
    const LEVELS: usize = 10;
    let mut objects = objects(&[b"/X0 Do".to_vec()], "/MediaBox [0 0 612 792]");
    let first = objects.len() + 1;
    let resources = |level: usize| {
        format!(
            "/Resources << /Font << /F1 5 0 R >> /XObject << /X{level} {} 0 R >> >>",
            first + level
        )
    };
    objects[2] = format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R {} >>",
        resources(0)
    )
    .into_bytes();
    for level in 0..LEVELS {
        let next = level + 1;
        let (body, resources) = if next < LEVELS {
            (format!("/X{next} Do ").repeat(10), resources(next))
        } else {
            let text = "BT /F1 12 Tf 72 720 Td (boom) Tj ET ".repeat(10);
            (text, "/Resources << /Font << /F1 5 0 R >> >>".to_owned())
        };
        objects.push(
            format!(
                "<< /Type /XObject /Subtype /Form /BBox [0 0 612 792] {resources} /Length {} >>\nstream\n{body}\nendstream",
                body.len()
            )
            .into_bytes(),
        );
    }
    assemble(&objects, "")
}
