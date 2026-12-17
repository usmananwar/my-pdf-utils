//! Generated, copyright-free test fixtures.
//!
//! Only compiled for unit tests. Every fixture is assembled from raw PDF
//! syntax in memory; no document, font file, or image is read from disk and
//! no third-party asset is embedded.

/// Build a PDF with `pages` pages, each showing `text` as selectable text.
#[must_use]
pub fn text_pdf(pages: u32, text: &str) -> Vec<u8> {
    let mut objects: Vec<(u32, String)> = Vec::new();
    objects.push((1, "<< /Type /Catalog /Pages 2 0 R >>".to_owned()));
    let page_ids: Vec<u32> = (0..pages).map(|index| 3 + index * 3).collect();
    let kids: Vec<String> = page_ids.iter().map(|id| format!("{id} 0 R")).collect();
    objects.push((
        2,
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            pages.max(1)
        ),
    ));
    for page_id in &page_ids {
        let content_id = page_id + 1;
        let font_id = page_id + 2;
        let escaped = text
            .replace('\\', "\\\\")
            .replace('(', "\\(")
            .replace(')', "\\)");
        let content = format!("BT /F1 12 Tf 1 0 0 1 50 700 Tm ({escaped}) Tj ET\n");
        objects.push((
            *page_id,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Contents {content_id} 0 R /Resources << /Font << /F1 {font_id} 0 R >> >> >>"
            ),
        ));
        objects.push((
            content_id,
            format!(
                "<< /Length {} >>\nstream\n{content}endstream",
                content.len()
            ),
        ));
        objects.push((
            font_id,
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
                .to_owned(),
        ));
    }
    assemble(&objects)
}

fn assemble(objects: &[(u32, String)]) -> Vec<u8> {
    let mut out: Vec<u8> = b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let mut offsets: Vec<(u32, usize)> = Vec::new();
    for (number, body) in objects {
        offsets.push((*number, out.len()));
        out.extend_from_slice(format!("{number} 0 obj\n{body}\nendobj\n").as_bytes());
    }
    let xref_start = out.len();
    let size = objects.iter().map(|(number, _)| *number).max().unwrap_or(0) + 1;
    out.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
    for number in 1..size {
        let offset = offsets
            .iter()
            .find(|(candidate, _)| *candidate == number)
            .map_or(0, |(_, offset)| *offset);
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref_start}\n%%EOF\n")
            .as_bytes(),
    );
    out
}
