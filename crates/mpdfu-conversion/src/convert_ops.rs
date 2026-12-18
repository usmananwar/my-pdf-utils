use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use image::ImageEncoder as _;
use lopdf::dictionary;
use mpdfu_engine::{Document, PdfEngine, RenderOptions};
use mpdfu_runtime::{CommandOutcome, MpdfuError, OperationContext, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::convert::{ConvertFormat, ConvertTask};
use crate::image2pdf::{ConversionObserver, NoopConversionObserver};
use crate::ziputil::ZipWriter;

/// Structured outcome for a conversion run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConvertOutcome {
    /// Source PDF path.
    pub input: String,
    /// Primary output path.
    pub output: String,
    /// Target format name.
    pub format: String,
    /// Number of pages converted.
    pub pages: u32,
    /// Whether OCR was applied.
    pub ocr_used: bool,
    /// Non-fatal warnings.
    pub warnings: Vec<String>,
}
impl ConvertOutcome {
    /// Convert to JSON for the CLI envelope.
    #[must_use]
    pub fn to_value(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or_else(|_| json!({}))
    }
}

/// Supplies OCR for scanned/image-only inputs during conversion.
pub trait ConvertOcrAssistant {
    /// Return a searchable PDF (text layer added) for `pdf_bytes`.
    ///
    /// # Errors
    /// A typed error when the local helper is missing, fails or is cancelled.
    fn add_searchable_layer(
        &self,
        pdf_bytes: &[u8],
        languages: &str,
        helper: Option<&Path>,
        tessdata: Option<&Path>,
        dpi: u32,
        deterministic: bool,
    ) -> Result<Vec<u8>>;

    /// Variant that reports progress and observes cancellation during OCR.
    ///
    /// # Errors
    /// Propagates the plain method's errors by default.
    #[allow(
        clippy::too_many_arguments,
        reason = "one_explicit_argv_shape_for_the_local_ocr_helper"
    )]
    fn add_searchable_layer_with_progress(
        &self,
        pdf_bytes: &[u8],
        languages: &str,
        helper: Option<&Path>,
        tessdata: Option<&Path>,
        dpi: u32,
        deterministic: bool,
        observer: &mut dyn ConversionObserver,
    ) -> Result<Vec<u8>> {
        let _ = observer;
        self.add_searchable_layer(pdf_bytes, languages, helper, tessdata, dpi, deterministic)
    }
}
/// OCR assistant that reports OCR is unavailable.
pub struct NoopConvertOcr;
impl ConvertOcrAssistant for NoopConvertOcr {
    fn add_searchable_layer(
        &self,
        _pdf_bytes: &[u8],
        _languages: &str,
        _helper: Option<&Path>,
        _tessdata: Option<&Path>,
        _dpi: u32,
        _deterministic: bool,
    ) -> Result<Vec<u8>> {
        Err(MpdfuError::unsupported(
            "OCR was required for this scanned/image-only input, but no local OCR assistant was configured. Configure a local OCR helper and tessdata, then pass --ocr/--ocr-helper/--ocr-tessdata (see 'mpdfu ocr --help').",
        ))
    }
}

/// Execute a conversion task and write outputs atomically.
///
/// # Errors
/// Typed errors for unreadable input, invalid ranges, unavailable OCR,
/// helper failure, cancellation and output collisions.
#[allow(
    clippy::too_many_lines,
    reason = "the export match and OCR routing are one pipeline"
)]
pub fn execute_convert(
    task: &ConvertTask,
    context: &OperationContext,
    ocr: Option<&dyn ConvertOcrAssistant>,
) -> Result<CommandOutcome> {
    let mut observer = NoopConversionObserver;
    execute_convert_with_observer(task, context, ocr, &mut observer)
}

/// Execute a conversion with a progress/cancellation observer for the OCR step.
///
/// # Errors
/// Typed errors for unreadable input, invalid ranges, unavailable OCR,
/// helper failure, cancellation and output collisions.
#[allow(
    clippy::too_many_lines,
    reason = "the export match and OCR routing are one pipeline"
)]
pub fn execute_convert_with_observer(
    task: &ConvertTask,
    context: &OperationContext,
    ocr: Option<&dyn ConvertOcrAssistant>,
    observer: &mut dyn ConversionObserver,
) -> Result<CommandOutcome> {
    task.options.validate()?;
    observer.progress(0, 1, "Starting conversion");
    if observer.is_cancelled() {
        return Err(MpdfuError::cancelled("convert"));
    }
    if !task.input.is_file() {
        return Err(MpdfuError::input_unavailable(
            &task.input,
            "the input file does not exist or is not a regular file",
        ));
    }
    // Check an explicit output against the input *before* the writability
    // check: otherwise an existing input file looks like an output collision
    // and the documented exit-2 usage guard is masked by exit 6.
    if let Some(explicit) = &task.output {
        context.ensure_output_not_input(&task.input, explicit)?;
    }
    let output = plan_output(task, context)?;
    context.ensure_output_not_input(&task.input, &output)?;
    if context.dry_run {
        let outcome = ConvertOutcome {
            input: task.input.display().to_string(),
            output: output.display().to_string(),
            format: task.options.format.as_str().to_owned(),
            pages: 0,
            ocr_used: false,
            warnings: vec!["dry run: no file was written".to_owned()],
        };
        return Ok(CommandOutcome::new("planned convert output (dry run)")
            .inputs(vec![task.input.clone()])
            .outputs(vec![output])
            .data(outcome.to_value()));
    }
    let engine = PdfEngine::new();
    let doc = engine.open(&task.input, context.password_text().as_deref())?;
    let page_count = doc.page_count();
    let selected = task.options.pages.resolve(page_count)?;
    let mut warnings = Vec::new();
    let mut ocr_used = false;
    let needs_text = task.options.format.is_text_target();
    let working_doc = if needs_text {
        let mut missing_text = false;
        for &p in &selected {
            let lines = doc.page_text_lines(p)?;
            if !lines.iter().any(|l| !l.text.trim().is_empty()) {
                missing_text = true;
                break;
            }
        }
        if missing_text {
            if let Some(assistant) = ocr.filter(|_| task.options.ocr) {
                let bytes =
                    fs::read(&task.input).map_err(|e| MpdfuError::input_io(&task.input, &e))?;
                let ocr_bytes = assistant.add_searchable_layer_with_progress(
                    &bytes,
                    &task.options.ocr_lang,
                    task.options.ocr_helper.as_deref(),
                    task.options.ocr_tessdata.as_deref(),
                    task.options.ocr_dpi,
                    context.deterministic,
                    observer,
                )?;
                if observer.is_cancelled() {
                    return Err(MpdfuError::cancelled("convert OCR"));
                }
                ocr_used = true;
                Document::open_from_bytes(&ocr_bytes, context.password_text().as_deref())?
            } else if task.options.ocr {
                return Err(MpdfuError::usage(
                    "OCR was requested but no local OCR assistant is available for convert; provide --ocr-helper and --ocr-tessdata (or configure MPDFU_TESSERACT/TESSDATA_PREFIX)",
                ));
            } else {
                warnings.push("Some selected pages contain no extractable text. Use --ocr for scanned/image-only PDFs.".to_owned());
                doc
            }
        } else {
            doc
        }
    } else {
        doc
    };

    let outputs = match task.options.format {
        ConvertFormat::Txt => {
            let b = export_txt(&working_doc, &selected)?;
            context.write_output(&output, &b)?;
            vec![output.clone()]
        }
        ConvertFormat::Html => {
            let b = export_html(&working_doc, &selected, task.options.dpi, &mut warnings)?;
            context.write_output(&output, &b)?;
            vec![output.clone()]
        }
        ConvertFormat::Rtf => {
            let b = export_rtf(&working_doc, &selected)?;
            context.write_output(&output, &b)?;
            vec![output.clone()]
        }
        ConvertFormat::Docx => {
            let b = export_docx(&working_doc, &selected, &mut warnings)?;
            context.write_output(&output, &b)?;
            vec![output.clone()]
        }
        ConvertFormat::Xlsx => {
            let b = export_xlsx(&working_doc, &selected, &mut warnings)?;
            context.write_output(&output, &b)?;
            vec![output.clone()]
        }
        ConvertFormat::Pptx => {
            let b = export_pptx(&working_doc, &selected, &mut warnings)?;
            context.write_output(&output, &b)?;
            vec![output.clone()]
        }
        ConvertFormat::Png | ConvertFormat::Jpeg | ConvertFormat::Tiff => {
            export_images(&working_doc, &selected, &task.options, &output, context)?
        }
        ConvertFormat::Pdfa => {
            let b = export_pdfa(
                &working_doc,
                &selected,
                &task.options,
                context,
                &mut warnings,
            )?;
            context.write_output(&output, &b)?;
            vec![output.clone()]
        }
    };
    if observer.is_cancelled() {
        return Err(MpdfuError::cancelled("convert"));
    }
    observer.progress(1, 1, "Conversion complete");
    let outcome = ConvertOutcome {
        input: task.input.display().to_string(),
        output: output.display().to_string(),
        format: task.options.format.as_str().to_owned(),
        pages: u32::try_from(selected.len()).unwrap_or(u32::MAX),
        ocr_used,
        warnings: warnings.clone(),
    };
    let mut command = CommandOutcome::new(format!(
        "converted {} page(s) to {}",
        selected.len(),
        task.options.format.as_str()
    ))
    .inputs(vec![task.input.clone()])
    .outputs(outputs)
    .data(outcome.to_value());
    for w in warnings {
        command = command.warning(w);
    }
    Ok(command)
}

/// Plan the primary output path for a conversion task.
///
/// # Errors
/// A typed error when the chosen output collides with an existing file and
/// overwriting was not allowed.
pub fn plan_output(task: &ConvertTask, context: &OperationContext) -> Result<PathBuf> {
    if let Some(out) = &task.output {
        return context.ensure_output_writable(out);
    }
    let stem = task.input.file_stem().map_or_else(
        || "document".to_owned(),
        |s| s.to_string_lossy().into_owned(),
    );
    let dir = context.out_dir.as_deref().or_else(|| task.input.parent());
    let ext = task.options.format.extension();
    let name = format!("{stem}-{}.{}", task.options.format.as_str(), ext);
    let path = match dir {
        Some(d) => d.join(name),
        None => PathBuf::from(name),
    };
    context.ensure_output_writable(&path)
}

fn export_txt(doc: &Document, pages: &[u32]) -> Result<Vec<u8>> {
    let mut out = String::new();
    for (idx, &p) in pages.iter().enumerate() {
        if idx > 0 {
            out.push_str("\n\x0C\n");
        }
        for line in doc.page_text_lines(p)? {
            out.push_str(&line.text);
            out.push('\n');
        }
    }
    Ok(out.into_bytes())
}

fn escape_html(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            _ => o.push(ch),
        }
    }
    o
}

/// Preserved list kind for one extracted text line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ListKind {
    /// Bulleted list item.
    Bullet,
    /// Numbered list item.
    Numbered,
}

fn list_kind(text: &str) -> Option<ListKind> {
    let trimmed = text.trim();
    let first = trimmed.chars().next()?;
    if matches!(first, '-' | '*' | '\u{2022}' | '\u{2013}' | '\u{2014}')
        && trimmed.chars().nth(1).is_some_and(char::is_whitespace)
    {
        return Some(ListKind::Bullet);
    }
    let digits = trimmed.chars().take_while(char::is_ascii_digit).count();
    if digits > 0
        && trimmed[digits..].starts_with(['.', ')', ':'])
        && trimmed[digits + 1..]
            .chars()
            .next()
            .is_some_and(char::is_whitespace)
    {
        return Some(ListKind::Numbered);
    }
    None
}

fn export_html(
    doc: &Document,
    pages: &[u32],
    dpi: u32,
    warnings: &mut Vec<String>,
) -> Result<Vec<u8>> {
    let mut html = String::from(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>Converted document</title><style>body{font-family:sans-serif;margin:24px;line-height:1.4;color:#111;background:#fff}.page{margin:0 0 24px;padding:16px;border:1px solid #ddd;page-break-after:always}.page h2{margin:0 0 12px;font-size:14px;color:#444}.line{margin:0 0 6px;white-space:pre-wrap}.page-image{max-width:100%;height:auto;display:block;margin:8px 0}ul,ol{margin:6px 0 12px 24px}li{margin:0 0 4px}</style></head><body><main>",
    );
    for &p in pages {
        let _ = write!(
            html,
            "<section class=\"page\" data-page=\"{p}\"><h2>Page {p}</h2>"
        );
        let lines = doc.page_text_lines(p)?;
        if lines.is_empty() {
            let rendered = doc.render_page(p, &RenderOptions::new(f64::from(dpi)))?;
            let mut png = Vec::new();
            image::codecs::png::PngEncoder::new(&mut png)
                .write_image(
                    &rendered.rgba8,
                    rendered.width_px,
                    rendered.height_px,
                    image::ExtendedColorType::Rgba8,
                )
                .map_err(|e| MpdfuError::internal(format!("PNG encode failed: {e}")))?;
            let b64 = base64_encode(&png);
            let _ = write!(
                html,
                "<img class=\"page-image\" alt=\"Page {p} rendered image\" src=\"data:image/png;base64,{b64}\">"
            );
            warnings.push(format!(
                "page {p}: no extractable text; embedded rendered page image in HTML"
            ));
        } else {
            let mut index = 0_usize;
            while index < lines.len() {
                let Some(kind) = list_kind(&lines[index].text) else {
                    let _ = write!(
                        html,
                        "<p class=\"line\">{}</p>",
                        escape_html(&lines[index].text)
                    );
                    index += 1;
                    continue;
                };
                let (tag, class) = match kind {
                    ListKind::Bullet => ("ul", "bullet"),
                    ListKind::Numbered => ("ol", "numbered"),
                };
                let _ = write!(html, "<{tag} class=\"{class}\">");
                while index < lines.len() && list_kind(&lines[index].text) == Some(kind) {
                    let _ = write!(html, "<li>{}</li>", escape_html(&lines[index].text));
                    index += 1;
                }
                let _ = write!(html, "</{tag}>");
            }
        }
        html.push_str("</section>");
    }
    html.push_str("</main></body></html>");
    Ok(html.into_bytes())
}

fn export_rtf(doc: &Document, pages: &[u32]) -> Result<Vec<u8>> {
    let mut out = String::from("{\\rtf1\\ansi\\deff0{\\fonttbl{\\f0 Arial;}}\\fs22 ");
    for (idx, &p) in pages.iter().enumerate() {
        if idx > 0 {
            out.push_str("\\page ");
        }
        for line in doc.page_text_lines(p)? {
            for ch in line.text.chars() {
                match ch {
                    '\\' => out.push_str("\\\\"),
                    '{' => out.push_str("\\{"),
                    '}' => out.push_str("\\}"),
                    '\n' => out.push_str("\\line "),
                    c if c.is_ascii() => out.push(c),
                    c => {
                        let _ = write!(out, "\\u{}?", c as i32);
                    }
                }
            }
            out.push_str("\\line ");
        }
    }
    out.push('}');
    Ok(out.into_bytes())
}

fn xml_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            c if c.is_control() && c != '\n' && c != '\r' && c != '\t' => {}
            c => o.push(c),
        }
    }
    o
}

fn export_docx(doc: &Document, pages: &[u32], warnings: &mut Vec<String>) -> Result<Vec<u8>> {
    let mut body = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
    );
    let mut any = false;
    for (idx, &p) in pages.iter().enumerate() {
        if idx > 0 {
            body.push_str(r#"<w:p><w:r><w:br w:type="page"/></w:r></w:p>"#);
        }
        let lines = doc.page_text_lines(p)?;
        if lines.is_empty() {
            body.push_str(r"<w:p><w:r><w:t>[No extractable text on this page]</w:t></w:r></w:p>");
            warnings.push(format!("page {p}: no extractable text for DOCX; inserted placeholder (use --ocr for scanned PDFs)"));
        } else {
            any = true;
            for line in lines {
                if list_kind(&line.text).is_some() {
                    body.push_str("<w:p><w:pPr><w:pStyle w:val=\"ListParagraph\"/></w:pPr>");
                } else {
                    body.push_str("<w:p>");
                }
                let _ = write!(
                    body,
                    "<w:r><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
                    xml_escape(&line.text)
                );
            }
        }
    }
    if !any {
        warnings.push(
            "DOCX contains no extracted text; scanned/image-only input may need --ocr".to_owned(),
        );
    }
    body.push_str(r#"<w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr></w:body></w:document>"#);
    let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/></Types>"#;
    let rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#;
    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>"#;
    let styles = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri"/><w:sz w:val="22"/></w:rPr></w:rPrDefault><w:pPrDefault><w:pPr/></w:pPrDefault></w:docDefaults><w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/><w:qFormat/></w:style><w:style w:type="paragraph" w:styleId="ListParagraph"><w:name w:val="List Paragraph"/><w:basedOn w:val="Normal"/><w:pPr><w:ind w:left="720"/></w:pPr><w:qFormat/></w:style></w:styles>"#;
    let mut z = ZipWriter::new();
    z.add_file("[Content_Types].xml", content_types.as_bytes().to_vec())?;
    z.add_file("_rels/.rels", rels.as_bytes().to_vec())?;
    z.add_file("word/document.xml", body.into_bytes())?;
    z.add_file("word/_rels/document.xml.rels", doc_rels.as_bytes().to_vec())?;
    z.add_file("word/styles.xml", styles.as_bytes().to_vec())?;
    z.finish()
}

fn export_pptx(doc: &Document, pages: &[u32], warnings: &mut Vec<String>) -> Result<Vec<u8>> {
    let mut ct = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/ppt/presentation.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/>"#,
    );
    for i in 1..=pages.len() {
        let _ = write!(
            ct,
            "<Override PartName=\"/ppt/slides/slide{i}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.slide+xml\"/>"
        );
    }
    ct.push_str("</Types>");
    let rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="ppt/presentation.xml"/></Relationships>"#;
    let mut pres = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><p:presentation xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"><p:sldIdLst>"#,
    );
    for i in 1..=pages.len() {
        let _ = write!(pres, "<p:sldId id=\"{}\" r:id=\"rId{}\"/>", 255 + i, i);
    }
    pres.push_str(r#"</p:sldIdLst><p:sldSz cx="12192000" cy="6858000"/></p:presentation>"#);
    let mut pres_rels = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
    );
    for i in 1..=pages.len() {
        let _ = write!(
            pres_rels,
            "<Relationship Id=\"rId{i}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide\" Target=\"slides/slide{i}.xml\"/>"
        );
    }
    pres_rels.push_str("</Relationships>");
    let mut z = ZipWriter::new();
    z.add_file("[Content_Types].xml", ct.into_bytes())?;
    z.add_file("_rels/.rels", rels.as_bytes().to_vec())?;
    z.add_file("ppt/presentation.xml", pres.into_bytes())?;
    z.add_file("ppt/_rels/presentation.xml.rels", pres_rels.into_bytes())?;
    let srels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#;
    for (idx, &p) in pages.iter().enumerate() {
        let lines = doc.page_text_lines(p)?;
        let mut body = String::new();
        if lines.is_empty() {
            body.push_str("<a:p><a:r><a:t>[No extractable text]</a:t></a:r></a:p>");
            warnings.push(format!(
                "page {p}: no extractable text for PPTX; inserted placeholder"
            ));
        } else {
            for line in lines {
                let _ = write!(
                    body,
                    "<a:p><a:r><a:t>{}</a:t></a:r></a:p>",
                    xml_escape(&line.text)
                );
            }
        }
        let slide = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/><p:sp><p:nvSpPr><p:cNvPr id="2" name="TextBox"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="457200" y="457200"/><a:ext cx="11277600" cy="5943600"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr><p:txBody><a:bodyPr/><a:lstStyle/>{body}</p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#
        );
        let n = idx + 1;
        z.add_file(format!("ppt/slides/slide{n}.xml"), slide.into_bytes())?;
        z.add_file(
            format!("ppt/slides/_rels/slide{n}.xml.rels"),
            srels.as_bytes().to_vec(),
        )?;
    }
    z.finish()
}

fn base64_encode(data: &[u8]) -> String {
    const STD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);
        out.push(STD[(b0 >> 2) as usize] as char);
        out.push(STD[(((b0 & 0b0000_0011) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(STD[(((b1 & 0b0000_1111) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(STD[(b2 & 0b0011_1111) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn export_xlsx(doc: &Document, pages: &[u32], warnings: &mut Vec<String>) -> Result<Vec<u8>> {
    let mut sheet_rows: Vec<Vec<String>> = Vec::new();
    for &p in pages {
        let lines = doc.page_text_lines(p)?;
        if lines.is_empty() {
            warnings.push(format!("page {p}: no extractable text for XLSX row"));
            continue;
        }
        let mut rows: Vec<(f64, Vec<(f64, String)>)> = Vec::new();
        for line in lines {
            let y = (line.y * 2.0).round() / 2.0;
            if let Some(row) = rows.iter_mut().find(|(ry, _)| (*ry - y).abs() < 3.0) {
                row.1.push((line.x, line.text));
            } else {
                rows.push((y, vec![(line.x, line.text)]));
            }
        }
        rows.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        for (_, mut cols) in rows {
            cols.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
            let mut cells: Vec<String> = Vec::new();
            let mut cur = String::new();
            let mut last_x = None::<f64>;
            for (x, text) in cols {
                if let Some(lx) = last_x {
                    if (x - lx) > 40.0 && !cur.trim().is_empty() {
                        cells.push(cur.trim().to_owned());
                        cur = String::new();
                    } else if !cur.is_empty() {
                        cur.push(' ');
                    }
                }
                cur.push_str(text.trim());
                last_x = Some(x);
            }
            if !cur.trim().is_empty() {
                cells.push(cur.trim().to_owned());
            }
            if !cells.is_empty() {
                sheet_rows.push(cells);
            }
        }
    }
    if sheet_rows.is_empty() {
        sheet_rows.push(vec!["No extractable text".to_owned()]);
        warnings.push(
            "XLSX contains no extracted rows; scanned/image-only input may need --ocr".to_owned(),
        );
    }

    let mut sheet_xml = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>"#,
    );
    for (r_idx, row) in sheet_rows.iter().enumerate() {
        let r = r_idx + 1;
        let _ = write!(sheet_xml, "<row r=\"{r}\">");
        for (c_idx, cell) in row.iter().enumerate() {
            let col = col_name(c_idx);
            let _ = write!(
                sheet_xml,
                "<c r=\"{col}{r}\" t=\"inlineStr\"><is><t xml:space=\"preserve\">{}</t></is></c>",
                xml_escape(cell)
            );
        }
        sheet_xml.push_str("</row>");
    }
    sheet_xml.push_str("</sheetData></worksheet>");

    let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#;
    let rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;
    let wb = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>"#;
    let wb_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#;
    let mut z = ZipWriter::new();
    z.add_file("[Content_Types].xml", content_types.as_bytes().to_vec())?;
    z.add_file("_rels/.rels", rels.as_bytes().to_vec())?;
    z.add_file("xl/workbook.xml", wb.as_bytes().to_vec())?;
    z.add_file("xl/_rels/workbook.xml.rels", wb_rels.as_bytes().to_vec())?;
    z.add_file("xl/worksheets/sheet1.xml", sheet_xml.into_bytes())?;
    z.finish()
}

fn col_name(mut idx: usize) -> String {
    let mut s = String::new();
    idx += 1;
    while idx > 0 {
        let rem = u8::try_from((idx - 1) % 26).unwrap_or(u8::MAX);
        s.insert(0, char::from(b'A'.saturating_add(rem)));
        idx = (idx - 1) / 26;
    }
    s
}

fn export_images(
    doc: &Document,
    pages: &[u32],
    options: &crate::convert::ConvertOptions,
    base_output: &Path,
    context: &OperationContext,
) -> Result<Vec<PathBuf>> {
    let mut outputs = Vec::new();
    let multi = pages.len() > 1;
    let stem = base_output
        .file_stem()
        .map_or_else(|| "page".to_owned(), |s| s.to_string_lossy().into_owned());
    let ext = options.format.extension();
    let dir = base_output.parent();
    for (i, &p) in pages.iter().enumerate() {
        let out = if multi {
            let name = format!("{stem}-page-{:03}.{ext}", i + 1);
            match dir {
                Some(d) => d.join(name),
                None => PathBuf::from(name),
            }
        } else {
            base_output.to_path_buf()
        };
        let rendered = doc.render_page(p, &RenderOptions::new(f64::from(options.dpi)))?;
        let mut bytes: Vec<u8> = Vec::new();
        match options.format {
            ConvertFormat::Png => {
                image::codecs::png::PngEncoder::new(&mut bytes)
                    .write_image(
                        &rendered.rgba8,
                        rendered.width_px,
                        rendered.height_px,
                        image::ExtendedColorType::Rgba8,
                    )
                    .map_err(|e| MpdfuError::internal(format!("PNG encode failed: {e}")))?;
            }
            ConvertFormat::Jpeg => {
                let rgb = rgba_to_rgb(&rendered.rgba8);
                let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(
                    &mut bytes,
                    options.jpeg_quality,
                );
                enc.encode(
                    &rgb,
                    rendered.width_px,
                    rendered.height_px,
                    image::ExtendedColorType::Rgb8,
                )
                .map_err(|e| MpdfuError::internal(format!("JPEG encode failed: {e}")))?;
            }
            ConvertFormat::Tiff => {
                image::codecs::tiff::TiffEncoder::new(&mut std::io::Cursor::new(&mut bytes))
                    .write_image(
                        &rendered.rgba8,
                        rendered.width_px,
                        rendered.height_px,
                        image::ExtendedColorType::Rgba8,
                    )
                    .map_err(|e| MpdfuError::internal(format!("TIFF encode failed: {e}")))?;
            }
            _ => {
                return Err(MpdfuError::internal(
                    "non-image format passed to image exporter",
                ));
            }
        }
        context.write_output(&out, &bytes)?;
        outputs.push(out);
    }
    Ok(outputs)
}

fn rgba_to_rgb(rgba: &[u8]) -> Vec<u8> {
    let mut rgb = Vec::with_capacity((rgba.len() / 4) * 3);
    for px in rgba.chunks_exact(4) {
        rgb.push(px[0]);
        rgb.push(px[1]);
        rgb.push(px[2]);
    }
    rgb
}

/// One page prepared for PDF/A output, independent of object numbering.
struct PdfaPreparedPage {
    width_pt: f32,
    height_pt: f32,
    image: lopdf::Stream,
    content: Vec<u8>,
    id_seed: Vec<u8>,
}

/// Render and compress one PDF/A page. Independent of the output document so
/// pages can be prepared in parallel while object numbering stays sequential.
#[allow(
    clippy::cast_possible_truncation,
    reason = "PDF page-point coordinates are bounded by the render DPI and fit f32"
)]
fn prepare_pdfa_page(
    doc: &Document,
    page: u32,
    options: &crate::convert::ConvertOptions,
) -> Result<PdfaPreparedPage> {
    let rendered = doc.render_page(page, &RenderOptions::new(f64::from(options.dpi)))?;
    let width_pt = (f64::from(rendered.width_px) * 72.0 / f64::from(options.dpi)) as f32;
    let height_pt = (f64::from(rendered.height_px) * 72.0 / f64::from(options.dpi)) as f32;
    let rgb = rgba_to_rgb(&rendered.rgba8);
    let mut id_seed = Vec::with_capacity(140);
    id_seed.extend_from_slice(&rendered.width_px.to_le_bytes());
    id_seed.extend_from_slice(&rendered.height_px.to_le_bytes());
    id_seed.extend_from_slice(&rgb[..rgb.len().min(64)]);
    id_seed.extend_from_slice(&rgb[rgb.len().saturating_sub(64)..]);
    let mut image = lopdf::Stream::new(
        lopdf::dictionary! { "Type" => "XObject", "Subtype" => "Image", "Width" => i64::from(rendered.width_px), "Height" => i64::from(rendered.height_px), "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8i64, "Length" => len_i64(rgb.len()) },
        rgb,
    );
    let _ = image.compress();
    let lines = doc.page_text_lines(page).unwrap_or_default();
    let mut content = format!("q {width_pt} 0 0 {height_pt} 0 0 cm /Im0 Do Q\n");
    if !lines.is_empty() {
        content.push_str("BT /F1 1 Tf 3 Tr 0 0 0 rg\n");
        let page_h_pts = f64::from(rendered.height_px) * 72.0 / f64::from(options.dpi);
        for line in &lines {
            let x = line.x as f32;
            let y = (page_h_pts - line.y) as f32;
            let escaped = pdf_text_escape(&line.text);
            let _ = writeln!(content, "1 0 0 1 {x:.2} {y:.2} Tm ({escaped}) Tj");
        }
        content.push_str("ET\n");
    }
    Ok(PdfaPreparedPage {
        width_pt,
        height_pt,
        image,
        content: content.into_bytes(),
        id_seed,
    })
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "PDF page-point coordinates are bounded by the render DPI and fit f32"
)]
fn export_pdfa(
    doc: &Document,
    pages: &[u32],
    options: &crate::convert::ConvertOptions,
    _context: &OperationContext,
    warnings: &mut Vec<String>,
) -> Result<Vec<u8>> {
    warnings.push(format!("PDF/A output uses rasterized page rendering with embedded {} metadata, a deterministic trailer /ID and an sRGB output intent. It preserves visual appearance and page order but not original vector/tag structure; text is overlaid as invisible text where extractable.", options.pdfa_profile.as_str()));
    let version = match options.pdfa_profile {
        crate::convert::PdfaProfile::A1b => "1.4",
        crate::convert::PdfaProfile::A2b | crate::convert::PdfaProfile::A3b => "1.7",
    };
    let mut out = lopdf::Document::with_version(version);
    // PDF/A-1b forbids cross-reference streams (ISO 19005-1 cl. 6.1.4);
    // lopdf defaults to them, so A-1b needs a classic xref table and a PDF 1.4
    // header. A-2b/A-3b keep the compact xref stream allowed by those parts.
    if options.pdfa_profile == crate::convert::PdfaProfile::A1b {
        out.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
    }
    let pages_root_id = out.new_object_id();
    let mut kids: Vec<lopdf::Object> = Vec::new();
    let mut id_seed = options.pdfa_profile.as_str().as_bytes().to_vec();

    let icc = minimal_srgb_icc();
    let icc_id = out.add_object(lopdf::Stream::new(lopdf::dictionary! { "N" => 3i64, "Alternate" => "DeviceRGB", "Length" => len_i64(icc.len()) }, icc));
    let output_intent_id = out.add_object(lopdf::dictionary! {
        "Type" => "OutputIntent",
        "S" => "GTS_PDFA1",
        "OutputConditionIdentifier" => lopdf::Object::string_literal("sRGB IEC61966-2.1"),
        "RegistryName" => lopdf::Object::string_literal("http://www.color.org"),
        "Info" => lopdf::Object::string_literal("sRGB IEC61966-2.1"),
        "DestOutputProfile" => icc_id,
    });
    let font_id = out.add_object(
        lopdf::dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" },
    );

    // Rasterising and compressing pages dominates a large PDF/A conversion.
    // Prepare pages concurrently (bounded by the available cores), then add
    // their objects sequentially so numbering, page order and the /ID seed
    // stay byte-for-byte deterministic.
    let workers = std::thread::available_parallelism()
        .map_or(1, std::num::NonZero::get)
        .min(4);
    let chunk_size = pages.len().div_ceil(workers).max(1);
    let prepared = std::thread::scope(|scope| -> Result<Vec<PdfaPreparedPage>> {
        let mut handles = Vec::new();
        for chunk in pages.chunks(chunk_size) {
            handles.push(scope.spawn(move || {
                chunk
                    .iter()
                    .map(|&page| prepare_pdfa_page(doc, page, options))
                    .collect::<Result<Vec<_>>>()
            }));
        }
        let mut all = Vec::with_capacity(pages.len());
        for handle in handles {
            let part = handle
                .join()
                .map_err(|_| MpdfuError::internal("PDF/A page worker panicked"))??;
            all.extend(part);
        }
        Ok(all)
    })?;
    if prepared.len() != pages.len() {
        return Err(MpdfuError::internal("PDF/A page worker count mismatch"));
    }
    for page in prepared {
        // Mix a bounded sample of each rasterised page into the deterministic
        // file identifier so identical inputs always produce the same /ID.
        id_seed.extend_from_slice(&page.id_seed);
        let img_id = out.add_object(page.image);
        let content_id = out.add_object(lopdf::Stream::new(
            lopdf::dictionary! { "Length" => len_i64(page.content.len()) },
            page.content,
        ));
        let resources = lopdf::dictionary! { "XObject" => lopdf::dictionary! { "Im0" => img_id }, "Font" => lopdf::dictionary! { "F1" => font_id } };
        let page_id = out.add_object(lopdf::dictionary! {
            "Type" => "Page", "Parent" => pages_root_id,
            "MediaBox" => vec![0i64.into(), 0i64.into(), lopdf::Object::Real(page.width_pt), lopdf::Object::Real(page.height_pt)],
            "Resources" => resources, "Contents" => content_id,
        });
        kids.push(lopdf::Object::Reference(page_id));
    }
    out.objects.insert(pages_root_id, lopdf::Object::Dictionary(lopdf::dictionary! { "Type" => "Pages", "Kids" => kids.clone(), "Count" => len_i64(kids.len()) }));
    let catalog_id = out.add_object(lopdf::dictionary! { "Type" => "Catalog", "Pages" => pages_root_id, "OutputIntents" => vec![lopdf::Object::Reference(output_intent_id)] });
    out.trailer.set("Root", catalog_id);

    let (part, conformance) = match options.pdfa_profile {
        crate::convert::PdfaProfile::A1b => ("1", "B"),
        crate::convert::PdfaProfile::A2b => ("2", "B"),
        crate::convert::PdfaProfile::A3b => ("3", "B"),
    };
    let xmp = format!(
        r#"<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?>
<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:pdfaid="http://www.aiim.org/pdfa/ns/id/" xmlns:pdf="http://ns.adobe.com/pdf/1.3/"><dc:format>application/pdf</dc:format><dc:title><rdf:Alt><rdf:li xml:lang="x-default">Converted PDF/A</rdf:li></rdf:Alt></dc:title><xmp:CreatorTool>mpdfu convert</xmp:CreatorTool><pdf:Producer>mpdfu</pdf:Producer><pdfaid:part>{part}</pdfaid:part><pdfaid:conformance>{conformance}</pdfaid:conformance></rdf:Description></rdf:RDF></x:xmpmeta><?xpacket end="w"?>"#
    );
    let metadata_id = out.add_object(lopdf::Stream::new(lopdf::dictionary! { "Type" => "Metadata", "Subtype" => "XML", "Length" => len_i64(xmp.len()) }, xmp.into_bytes()));
    if let Ok(lopdf::Object::Dictionary(cat)) = out.get_object_mut(catalog_id) {
        cat.set("Metadata", metadata_id);
    }
    // Keep the Info dictionary minimal: PDF/A-1b cl. 6.7.3 requires each
    // present Info field to match its XMP counterpart, and the XMP above only
    // carries title, creator and producer.
    let info_id = out.add_object(lopdf::dictionary! {
        "Title" => lopdf::Object::string_literal("Converted PDF/A"),
        "Creator" => lopdf::Object::string_literal("mpdfu convert"),
        "Producer" => lopdf::Object::string_literal("mpdfu"),
    });
    out.trailer.set("Info", info_id);
    // ISO 19005-1/2/3 cl. 6.1.3 requires a trailer /ID. For xref streams the
    // trailer is the XRef stream dictionary, which lopdf derives from here.
    let file_id = deterministic_file_id(&id_seed);
    let id_object = lopdf::Object::String(file_id.to_vec(), lopdf::StringFormat::Hexadecimal);
    out.trailer.set("ID", vec![id_object.clone(), id_object]);
    let mut buf = Vec::new();
    out.save_to(&mut buf)
        .map_err(|e| MpdfuError::internal(format!("failed to write PDF/A: {e}")))?;
    Ok(buf)
}

fn pdf_text_escape(s: &str) -> String {
    let mut o = String::new();
    for ch in s.chars() {
        match ch {
            '\\' => o.push_str("\\\\"),
            '(' => o.push_str("\\("),
            ')' => o.push_str("\\)"),
            c if c.is_ascii() && !c.is_control() => o.push(c),
            '\n' | '\r' | '\t' => o.push(' '),
            _ => o.push('?'),
        }
    }
    o
}

/// Build a stable 16-byte file identifier from deterministic PDF content.
///
/// Two different FNV-1a offsets give the pair of identifiers the trailer
/// expects without adding a hashing dependency or using wall-clock time.
fn deterministic_file_id(seed: &[u8]) -> [u8; 16] {
    fn fnv1a(bytes: &[u8], offset: u64) -> u64 {
        let mut hash = offset;
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x100_0000_01B3);
        }
        hash
    }
    let mut id = [0_u8; 16];
    id[..8].copy_from_slice(&fnv1a(seed, 0xCBF2_9CE4_8422_2325).to_be_bytes());
    id[8..].copy_from_slice(&fnv1a(seed, 0x8422_2325_CBF2_9CE4).to_be_bytes());
    id
}

fn len_i64(value: usize) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn len_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

fn minimal_srgb_icc() -> Vec<u8> {
    let mut p = vec![0u8; 128];
    p[0..4].copy_from_slice(&0u32.to_be_bytes());
    p[4..8].copy_from_slice(b"mpfu");
    p[8..12].copy_from_slice(&[0x02, 0x10, 0x00, 0x00]);
    p[12..16].copy_from_slice(b"mntr");
    p[16..20].copy_from_slice(b"RGB ");
    p[20..24].copy_from_slice(b"XYZ ");
    p[24..26].copy_from_slice(&2024u16.to_be_bytes());
    p[26..28].copy_from_slice(&1u16.to_be_bytes());
    p[28..30].copy_from_slice(&1u16.to_be_bytes());
    p[36..40].copy_from_slice(b"acsp");
    p[48..52].copy_from_slice(b"msft");
    p[64..68].copy_from_slice(&0u32.to_be_bytes());
    p[68..72].copy_from_slice(&0x0000_F6D6_u32.to_be_bytes());
    p[72..76].copy_from_slice(&0x0001_0000_u32.to_be_bytes());
    p[76..80].copy_from_slice(&0x0000_D32D_u32.to_be_bytes());
    p[80..84].copy_from_slice(b"mpfu");
    let mut desc = Vec::new();
    desc.extend_from_slice(b"desc");
    desc.extend_from_slice(&[0u8; 4]);
    let text = b"sRGB IEC61966-2.1\0";
    desc.extend_from_slice(&len_u32(text.len()).to_be_bytes());
    desc.extend_from_slice(text);
    let mut wtpt = Vec::new();
    wtpt.extend_from_slice(b"XYZ ");
    wtpt.extend_from_slice(&[0u8; 4]);
    wtpt.extend_from_slice(&0x0000_F6D6_u32.to_be_bytes());
    wtpt.extend_from_slice(&0x0001_0000_u32.to_be_bytes());
    wtpt.extend_from_slice(&0x0000_D32D_u32.to_be_bytes());
    let mut cprt = Vec::new();
    cprt.extend_from_slice(b"text");
    cprt.extend_from_slice(&[0u8; 4]);
    cprt.extend_from_slice(b"Public Domain\0");
    let mut chad = Vec::new();
    chad.extend_from_slice(b"sf32");
    chad.extend_from_slice(&[0u8; 4]);
    for v in [
        0x0001_0000_u32,
        0u32,
        0u32,
        0u32,
        0x0001_0000_u32,
        0u32,
        0u32,
        0u32,
        0x0001_0000_u32,
    ] {
        chad.extend_from_slice(&v.to_be_bytes());
    }
    let tags: Vec<([u8; 4], Vec<u8>)> = vec![
        (*b"desc", desc),
        (*b"wtpt", wtpt),
        (*b"cprt", cprt),
        (*b"chad", chad),
    ];
    let mut out: Vec<u8> = Vec::new();
    out.extend_from_slice(&p);
    out.extend_from_slice(&len_u32(tags.len()).to_be_bytes());
    let table_start = out.len();
    out.extend_from_slice(&vec![0u8; 12 * tags.len()]);
    let mut data_area: Vec<u8> = Vec::new();
    for (i, (sig, data)) in tags.iter().enumerate() {
        while (128 + 4 + 12 * tags.len() + data_area.len()) % 4 != 0 {
            data_area.push(0);
        }
        let offset = len_u32(128 + 4 + 12 * tags.len() + data_area.len());
        let rec = table_start + i * 12;
        out[rec..rec + 4].copy_from_slice(sig);
        out[rec + 4..rec + 8].copy_from_slice(&offset.to_be_bytes());
        out[rec + 8..rec + 12].copy_from_slice(&len_u32(data.len()).to_be_bytes());
        data_area.extend_from_slice(data);
    }
    out.extend_from_slice(&data_area);
    while out.len() % 4 != 0 {
        out.push(0);
    }
    let size = len_u32(out.len());
    out[0..4].copy_from_slice(&size.to_be_bytes());
    out
}
