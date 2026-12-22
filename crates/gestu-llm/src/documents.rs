//! Pure-Rust Microsoft Office and Adobe document extraction, inspection, and generation.
//!
//! Zero external binaries or Office/Adobe licenses required — shared across chat attachments
//! (`messages.rs`), local model fallbacks (`local_llama.rs`), workspace `fs_read`, and dedicated
//! agent document tools (`gestu-tools/src/documents.rs`).

use std::collections::BTreeMap;
use std::io::{Cursor, Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use calamine::{Data, Reader as CalamineReader, open_workbook_auto_from_rs};
use image::{ImageBuffer, Rgba, codecs::jpeg::JpegEncoder};
use lopdf::{
    Document as LopdfDocument, Object as PdfObject, ObjectId as PdfObjectId, StringFormat,
};
use quick_xml::Reader as XmlReader;
use quick_xml::events::Event as XmlEvent;
use rust_xlsxwriter::{Format as XlsxFormat, Formula as XlsxFormula, Workbook as XlsxWorkbook};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

/// Hard character cap on extracted document text so massive workbooks/PDFs never blow context.
pub const MAX_EXTRACTED_DOC_CHARS: usize = 300_000;
const MAX_SHEET_ROWS: usize = 2_000;
const MAX_SHEET_COLS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocumentFormat {
    // Microsoft Office & OpenDocument
    Docx,
    Xlsx,
    Xlsm,
    Xlsb,
    Xls,
    Ods,
    Pptx,
    Odt,
    Odp,
    Rtf,
    Eml,
    Msg,
    // Adobe & Design
    Pdf,
    Ai,
    Psd,
    Idml,
    Indd,
    Eps,
    Svg,
}

impl DocumentFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::Docx => "Word (.docx)",
            Self::Xlsx => "Excel (.xlsx)",
            Self::Xlsm => "Excel Macro Workbook (.xlsm)",
            Self::Xlsb => "Excel Binary Workbook (.xlsb)",
            Self::Xls => "Excel Legacy (.xls)",
            Self::Ods => "OpenDocument Spreadsheet (.ods)",
            Self::Pptx => "PowerPoint (.pptx)",
            Self::Odt => "OpenDocument Text (.odt)",
            Self::Odp => "OpenDocument Presentation (.odp)",
            Self::Rtf => "Rich Text (.rtf)",
            Self::Eml => "Email Message (.eml)",
            Self::Msg => "Outlook Message (.msg)",
            Self::Pdf => "Adobe PDF (.pdf)",
            Self::Ai => "Adobe Illustrator (.ai)",
            Self::Psd => "Adobe Photoshop (.psd)",
            Self::Idml => "Adobe InDesign Markup (.idml)",
            Self::Indd => "Adobe InDesign (.indd)",
            Self::Eps => "Adobe Encapsulated PostScript (.eps)",
            Self::Svg => "Scalable Vector Graphics (.svg)",
        }
    }

    pub fn is_pdf_native(self) -> bool {
        matches!(self, Self::Pdf)
    }
}

/// Canonical MIME type for Microsoft Office, OpenDocument, and Adobe file extensions.
pub fn mime_type_for_extension(ext: &str) -> Option<&'static str> {
    match ext
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase()
        .as_str()
    {
        "pdf" => Some("application/pdf"),
        "docx" => Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
        "xlsx" => Some("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
        "xlsm" => Some("application/vnd.ms-excel.sheet.macroEnabled.12"),
        "xlsb" => Some("application/vnd.ms-excel.sheet.binary.macroEnabled.12"),
        "xls" => Some("application/vnd.ms-excel"),
        "ods" => Some("application/vnd.oasis.opendocument.spreadsheet"),
        "pptx" => Some("application/vnd.openxmlformats-officedocument.presentationml.presentation"),
        "odt" => Some("application/vnd.oasis.opendocument.text"),
        "odp" => Some("application/vnd.oasis.opendocument.presentation"),
        "rtf" => Some("application/rtf"),
        "eml" => Some("message/rfc822"),
        "msg" => Some("application/vnd.ms-outlook"),
        "ai" => Some("application/illustrator"),
        "psd" => Some("image/vnd.adobe.photoshop"),
        "idml" => Some("application/vnd.adobe.indesign-idml-package"),
        "indd" => Some("application/x-indesign"),
        "eps" => Some("application/postscript"),
        "svg" => Some("image/svg+xml"),
        _ => None,
    }
}

/// Detects a supported Microsoft Office or Adobe document format from filename extension or MIME.
pub fn detect_format(file_name: Option<&str>, mime_type: &str) -> Option<DocumentFormat> {
    if let Some(ext) = file_name
        .and_then(|n| Path::new(n).extension())
        .and_then(|e| e.to_str())
    {
        let fmt = match ext.to_ascii_lowercase().as_str() {
            "docx" => Some(DocumentFormat::Docx),
            "xlsx" => Some(DocumentFormat::Xlsx),
            "xlsm" => Some(DocumentFormat::Xlsm),
            "xlsb" => Some(DocumentFormat::Xlsb),
            "xls" => Some(DocumentFormat::Xls),
            "ods" => Some(DocumentFormat::Ods),
            "pptx" => Some(DocumentFormat::Pptx),
            "odt" => Some(DocumentFormat::Odt),
            "odp" => Some(DocumentFormat::Odp),
            "rtf" => Some(DocumentFormat::Rtf),
            "eml" => Some(DocumentFormat::Eml),
            "msg" => Some(DocumentFormat::Msg),
            "pdf" => Some(DocumentFormat::Pdf),
            "ai" => Some(DocumentFormat::Ai),
            "psd" => Some(DocumentFormat::Psd),
            "idml" => Some(DocumentFormat::Idml),
            "indd" => Some(DocumentFormat::Indd),
            "eps" => Some(DocumentFormat::Eps),
            "svg" => Some(DocumentFormat::Svg),
            _ => None,
        };
        if fmt.is_some() {
            return fmt;
        }
    }

    match mime_type.trim().to_ascii_lowercase().as_str() {
        "application/pdf" => Some(DocumentFormat::Pdf),
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => {
            Some(DocumentFormat::Docx)
        }
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => {
            Some(DocumentFormat::Xlsx)
        }
        "application/vnd.ms-excel.sheet.macroenabled.12" => Some(DocumentFormat::Xlsm),
        "application/vnd.ms-excel.sheet.binary.macroenabled.12" => Some(DocumentFormat::Xlsb),
        "application/vnd.ms-excel" => Some(DocumentFormat::Xls),
        "application/vnd.oasis.opendocument.spreadsheet" => Some(DocumentFormat::Ods),
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => {
            Some(DocumentFormat::Pptx)
        }
        "application/vnd.oasis.opendocument.text" => Some(DocumentFormat::Odt),
        "application/vnd.oasis.opendocument.presentation" => Some(DocumentFormat::Odp),
        "application/rtf" | "text/rtf" => Some(DocumentFormat::Rtf),
        "message/rfc822" => Some(DocumentFormat::Eml),
        "application/vnd.ms-outlook" => Some(DocumentFormat::Msg),
        "application/illustrator" => Some(DocumentFormat::Ai),
        "image/vnd.adobe.photoshop" | "application/x-photoshop" | "application/photoshop" => {
            Some(DocumentFormat::Psd)
        }
        "application/vnd.adobe.indesign-idml-package" => Some(DocumentFormat::Idml),
        "application/x-indesign" => Some(DocumentFormat::Indd),
        "application/postscript" | "image/x-eps" => Some(DocumentFormat::Eps),
        "image/svg+xml" => Some(DocumentFormat::Svg),
        _ => None,
    }
}

pub fn is_supported_document(file_name: Option<&str>, mime_type: &str) -> bool {
    detect_format(file_name, mime_type).is_some()
}

/// Result of extracting text, structure, and optional visual preview from an Office/Adobe file.
#[derive(Debug, Clone)]
pub struct ExtractedDocument {
    pub format: DocumentFormat,
    pub format_label: String,
    pub text: String,
    pub metadata: Value,
    /// Optional flattened JPEG preview (e.g. rendered from Adobe `.psd` for vision models).
    pub preview_jpeg: Option<Vec<u8>>,
}

/// Extracts text and structured metadata from any supported Microsoft Office or Adobe document.
pub fn extract_document_from_bytes(
    bytes: &[u8],
    file_name: Option<&str>,
    mime_type: &str,
    sheet_filter: Option<&str>,
) -> Result<ExtractedDocument, String> {
    let format = detect_format(file_name, mime_type)
        .ok_or_else(|| format!("Unsupported document format ({mime_type})"))?;

    let mut doc = match format {
        DocumentFormat::Docx => extract_docx(bytes)?,
        DocumentFormat::Xlsx
        | DocumentFormat::Xlsm
        | DocumentFormat::Xlsb
        | DocumentFormat::Xls
        | DocumentFormat::Ods => extract_spreadsheet(bytes, format, sheet_filter)?,
        DocumentFormat::Pptx => extract_pptx(bytes)?,
        DocumentFormat::Odt | DocumentFormat::Odp => extract_odf_xml(bytes, format)?,
        DocumentFormat::Rtf => extract_rtf(bytes)?,
        DocumentFormat::Eml => extract_eml(bytes)?,
        DocumentFormat::Msg => extract_msg(bytes)?,
        DocumentFormat::Pdf => extract_pdf(bytes)?,
        DocumentFormat::Ai => extract_ai(bytes)?,
        DocumentFormat::Psd => extract_psd(bytes)?,
        DocumentFormat::Idml => extract_idml(bytes)?,
        DocumentFormat::Indd | DocumentFormat::Eps => extract_xmp_binary(bytes, format)?,
        DocumentFormat::Svg => extract_svg(bytes)?,
    };

    doc.text = cap_text(&doc.text, MAX_EXTRACTED_DOC_CHARS);
    Ok(doc)
}

fn cap_text(input: &str, max_chars: usize) -> String {
    let cleaned = normalize_blank_lines(input);
    let count = cleaned.chars().count();
    if count > max_chars {
        let prefix: String = cleaned.chars().take(max_chars).collect();
        format!("{prefix}\n…[truncated after {max_chars} of {count} extracted chars]")
    } else {
        cleaned
    }
}

fn normalize_blank_lines(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_EXTRACTED_DOC_CHARS + 512));
    let mut consecutive_blanks = 0usize;
    for line in raw.replace("\r\n", "\n").replace('\r', "\n").lines() {
        let trimmed = line.trim_end();
        if trimmed.trim().is_empty() {
            consecutive_blanks += 1;
            if consecutive_blanks <= 1 && !out.is_empty() {
                out.push('\n');
            }
        } else {
            consecutive_blanks = 0;
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(trimmed);
        }
    }
    out.trim().to_string()
}

fn unescape_xml(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';')
            && semi <= 12
        {
            let entity = &after[..semi];
            let replaced = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some(' '),
                e if e.starts_with("#x") || e.starts_with("#X") => u32::from_str_radix(&e[2..], 16)
                    .ok()
                    .and_then(char::from_u32),
                e if e.starts_with('#') => e[1..].parse::<u32>().ok().and_then(char::from_u32),
                _ => None,
            };
            if let Some(ch) = replaced {
                out.push(ch);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

fn escape_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') => {}
            c => out.push(c),
        }
    }
    out
}

fn read_zip_string(archive: &mut ZipArchive<Cursor<&[u8]>>, name: &str) -> Option<String> {
    let mut file = archive.by_name(name).ok()?;
    let mut s = String::new();
    file.read_to_string(&mut s).ok()?;
    Some(s)
}

fn parse_ooxml_core_props(xml: &str) -> Value {
    let mut reader = XmlReader::from_str(xml);
    let mut current: Option<String> = None;
    let mut title = String::new();
    let mut creator = String::new();
    let mut subject = String::new();
    let mut modified = String::new();
    loop {
        match reader.read_event() {
            Ok(XmlEvent::Start(e)) => {
                current = Some(String::from_utf8_lossy(e.local_name().as_ref()).into_owned());
            }
            Ok(XmlEvent::Text(t)) => {
                if let Some(tag) = current.as_deref() {
                    let v = unescape_xml(&String::from_utf8_lossy(t.as_ref()));
                    match tag {
                        "title" => title.push_str(&v),
                        "creator" => creator.push_str(&v),
                        "subject" => subject.push_str(&v),
                        "modified" => modified.push_str(&v),
                        _ => {}
                    }
                }
            }
            Ok(XmlEvent::End(_)) => current = None,
            Ok(XmlEvent::Eof) | Err(_) => break,
            _ => {}
        }
    }
    json!({
        "title": title.trim(),
        "creator": creator.trim(),
        "subject": subject.trim(),
        "modified": modified.trim(),
    })
}

// ============================================================================
// Microsoft Word (.docx)
// ============================================================================

fn extract_docx_xml_body(xml: &str) -> String {
    let mut reader = XmlReader::from_str(xml);
    let mut out = String::new();
    let mut in_table = false;
    let mut table_rows: Vec<Vec<String>> = Vec::new();
    let mut current_row: Vec<String> = Vec::new();
    let mut current_cell = String::new();
    let mut current_para = String::new();
    let mut heading_level: usize = 0;
    let mut in_text = false;

    loop {
        match reader.read_event() {
            Ok(XmlEvent::Start(e)) => {
                let local = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                match local.as_str() {
                    "tbl" => {
                        in_table = true;
                        table_rows.clear();
                    }
                    "tr" if in_table => current_row.clear(),
                    "tc" if in_table => current_cell.clear(),
                    "p" => {
                        current_para.clear();
                        heading_level = 0;
                    }
                    "t" | "instrText" => in_text = true,
                    "tab" => {
                        if in_table {
                            current_cell.push('\t');
                        } else {
                            current_para.push('\t');
                        }
                    }
                    "br" | "cr" => {
                        if in_table {
                            current_cell.push(' ');
                        } else {
                            current_para.push('\n');
                        }
                    }
                    "pStyle" => {
                        for attr in e.attributes().flatten() {
                            if attr.key.local_name().as_ref() == b"val" {
                                let val = String::from_utf8_lossy(&attr.value);
                                if let Some(rest) = val.strip_prefix("Heading") {
                                    heading_level = rest.parse::<usize>().unwrap_or(0).clamp(0, 6);
                                } else if val.eq_ignore_ascii_case("Title") {
                                    heading_level = 1;
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(XmlEvent::Empty(e)) => {
                let local = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                match local.as_str() {
                    "tab" => {
                        if in_table {
                            current_cell.push(' ');
                        } else {
                            current_para.push('\t');
                        }
                    }
                    "br" | "cr" => {
                        if in_table {
                            current_cell.push(' ');
                        } else {
                            current_para.push('\n');
                        }
                    }
                    "pStyle" => {
                        for attr in e.attributes().flatten() {
                            if attr.key.local_name().as_ref() == b"val" {
                                let val = String::from_utf8_lossy(&attr.value);
                                if let Some(rest) = val.strip_prefix("Heading") {
                                    heading_level = rest.parse::<usize>().unwrap_or(0).clamp(0, 6);
                                } else if val.eq_ignore_ascii_case("Title") {
                                    heading_level = 1;
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(XmlEvent::Text(t)) if in_text => {
                let text = unescape_xml(&String::from_utf8_lossy(t.as_ref()));
                if in_table {
                    current_cell.push_str(&text);
                } else {
                    current_para.push_str(&text);
                }
            }
            Ok(XmlEvent::End(e)) => {
                let local = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                match local.as_str() {
                    "t" | "instrText" => in_text = false,
                    "p" => {
                        if in_table {
                            if !current_cell.ends_with(' ') && !current_cell.is_empty() {
                                current_cell.push(' ');
                            }
                        } else {
                            let trimmed = current_para.trim();
                            if !trimmed.is_empty() {
                                if heading_level > 0 {
                                    out.push_str(&"#".repeat(heading_level));
                                    out.push(' ');
                                }
                                out.push_str(trimmed);
                                out.push_str("\n\n");
                            }
                            current_para.clear();
                            heading_level = 0;
                        }
                    }
                    "tc" if in_table => {
                        current_row.push(current_cell.trim().replace('|', "\\|"));
                        current_cell.clear();
                    }
                    "tr" if in_table => {
                        if !current_row.is_empty() {
                            table_rows.push(std::mem::take(&mut current_row));
                        }
                    }
                    "tbl" if in_table => {
                        in_table = false;
                        out.push_str(&format_markdown_table(&table_rows));
                        out.push('\n');
                        table_rows.clear();
                    }
                    _ => {}
                }
            }
            Ok(XmlEvent::Eof) | Err(_) => break,
            _ => {}
        }
    }
    out
}

fn format_markdown_table(rows: &[Vec<String>]) -> String {
    if rows.is_empty() {
        return String::new();
    }
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    if cols == 0 {
        return String::new();
    }
    let mut out = String::new();
    for (idx, row) in rows.iter().enumerate() {
        out.push('|');
        for c in 0..cols {
            let val = row.get(c).map(String::as_str).unwrap_or("");
            out.push(' ');
            out.push_str(&val.replace('\n', " "));
            out.push_str(" |");
        }
        out.push('\n');
        if idx == 0 {
            out.push('|');
            for _ in 0..cols {
                out.push_str(" --- |");
            }
            out.push('\n');
        }
    }
    out
}

fn extract_docx(bytes: &[u8]) -> Result<ExtractedDocument, String> {
    let mut archive =
        ZipArchive::new(Cursor::new(bytes)).map_err(|e| format!("Invalid .docx archive: {e}"))?;

    let props = read_zip_string(&mut archive, "docProps/core.xml")
        .map(|x| parse_ooxml_core_props(&x))
        .unwrap_or_else(|| json!({}));

    let mut sections = Vec::new();
    let names: Vec<String> = (0..archive.len())
        .filter_map(|i| archive.by_index(i).ok().map(|f| f.name().to_string()))
        .collect();

    let mut headers: Vec<String> = names
        .iter()
        .filter(|n| n.starts_with("word/header") && n.ends_with(".xml"))
        .cloned()
        .collect();
    headers.sort();
    for h in headers {
        if let Some(xml) = read_zip_string(&mut archive, &h) {
            let text = extract_docx_xml_body(&xml);
            if !text.trim().is_empty() {
                sections.push(format!("[Header]\n{}", text.trim()));
            }
        }
    }

    let body_xml = read_zip_string(&mut archive, "word/document.xml")
        .ok_or_else(|| "Missing word/document.xml inside .docx".to_string())?;
    let body_text = extract_docx_xml_body(&body_xml);
    if !body_text.trim().is_empty() {
        sections.push(body_text.trim().to_string());
    }

    let mut footers: Vec<String> = names
        .iter()
        .filter(|n| n.starts_with("word/footer") && n.ends_with(".xml"))
        .cloned()
        .collect();
    footers.sort();
    for f in footers {
        if let Some(xml) = read_zip_string(&mut archive, &f) {
            let text = extract_docx_xml_body(&xml);
            if !text.trim().is_empty() {
                sections.push(format!("[Footer]\n{}", text.trim()));
            }
        }
    }

    if let Some(comments_xml) = read_zip_string(&mut archive, "word/comments.xml") {
        let comments_text = extract_docx_xml_body(&comments_xml);
        if !comments_text.trim().is_empty() {
            sections.push(format!("[Comments]\n{}", comments_text.trim()));
        }
    }

    let text = sections.join("\n\n");
    Ok(ExtractedDocument {
        format: DocumentFormat::Docx,
        format_label: DocumentFormat::Docx.label().to_string(),
        text: if text.trim().is_empty() {
            "(empty Word document)".to_string()
        } else {
            text
        },
        metadata: props,
        preview_jpeg: None,
    })
}

// ============================================================================
// Microsoft Excel & OpenDocument Spreadsheets (.xlsx / .xlsm / .xlsb / .xls / .ods)
// ============================================================================

fn format_cell(cell: &Data) -> String {
    match cell {
        Data::Empty => String::new(),
        Data::String(s) => s.trim().replace('|', "\\|").replace('\n', " "),
        Data::Int(i) => i.to_string(),
        Data::Float(f) => {
            if f.fract().abs() < 1e-9 && f.abs() < 1e15 {
                format!("{:.0}", f)
            } else {
                format!("{f}")
            }
        }
        Data::Bool(b) => b.to_string(),
        Data::DateTime(dt) => dt.to_string(),
        Data::DateTimeIso(s) | Data::DurationIso(s) => s.clone(),
        Data::Error(e) => format!("#{e:?}"),
    }
}

fn extract_spreadsheet(
    bytes: &[u8],
    format: DocumentFormat,
    sheet_filter: Option<&str>,
) -> Result<ExtractedDocument, String> {
    let mut workbook = open_workbook_auto_from_rs(Cursor::new(bytes))
        .map_err(|e| format!("Failed to open {}: {e}", format.label()))?;
    let all_sheets = workbook.sheet_names().to_vec();
    let mut sheet_summaries = Vec::new();
    let mut out = String::new();

    for name in &all_sheets {
        if let Some(filter) = sheet_filter
            && !filter.trim().is_empty()
            && !name.eq_ignore_ascii_case(filter.trim())
        {
            continue;
        }
        let Ok(range) = workbook.worksheet_range(name) else {
            continue;
        };
        let (total_rows, total_cols) = range.get_size();
        sheet_summaries.push(json!({
            "name": name,
            "rows": total_rows,
            "cols": total_cols,
        }));

        out.push_str(&format!(
            "## Sheet: {name} ({total_rows} rows × {total_cols} cols)\n"
        ));
        if total_rows == 0 || total_cols == 0 {
            out.push_str("(empty sheet)\n\n");
            continue;
        }

        let capped_cols = total_cols.min(MAX_SHEET_COLS);
        let mut md_rows: Vec<Vec<String>> = Vec::new();
        for (r_idx, row) in range.rows().enumerate() {
            if r_idx >= MAX_SHEET_ROWS {
                break;
            }
            let cells: Vec<String> = row.iter().take(capped_cols).map(format_cell).collect();
            if cells.iter().any(|c| !c.is_empty()) {
                md_rows.push(cells);
            }
        }
        out.push_str(&format_markdown_table(&md_rows));
        if total_rows > MAX_SHEET_ROWS || total_cols > MAX_SHEET_COLS {
            out.push_str(&format!(
                "…[sheet truncated to {MAX_SHEET_ROWS} rows × {MAX_SHEET_COLS} cols of {total_rows} × {total_cols}]\n"
            ));
        }
        out.push('\n');
    }

    Ok(ExtractedDocument {
        format,
        format_label: format.label().to_string(),
        text: if out.trim().is_empty() {
            "(empty workbook)".to_string()
        } else {
            out
        },
        metadata: json!({
            "sheet_names": all_sheets,
            "sheets": sheet_summaries,
        }),
        preview_jpeg: None,
    })
}

// ============================================================================
// Microsoft PowerPoint (.pptx)
// ============================================================================

fn extract_drawingml_text(xml: &str) -> String {
    let mut reader = XmlReader::from_str(xml);
    let mut out = String::new();
    let mut para = String::new();
    let mut in_text = false;
    loop {
        match reader.read_event() {
            Ok(XmlEvent::Start(e)) => {
                let local = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                if local == "t" {
                    in_text = true;
                } else if local == "p" {
                    para.clear();
                }
            }
            Ok(XmlEvent::Empty(e)) => {
                let local = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                if local == "br" {
                    para.push('\n');
                }
            }
            Ok(XmlEvent::Text(t)) if in_text => {
                para.push_str(&unescape_xml(&String::from_utf8_lossy(t.as_ref())));
            }
            Ok(XmlEvent::End(e)) => {
                let local = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                if local == "t" {
                    in_text = false;
                } else if local == "p" {
                    let trimmed = para.trim();
                    if !trimmed.is_empty() {
                        out.push_str(trimmed);
                        out.push('\n');
                    }
                    para.clear();
                }
            }
            Ok(XmlEvent::Eof) | Err(_) => break,
            _ => {}
        }
    }
    out
}

fn slide_number_from_path(name: &str, prefix: &str) -> Option<u32> {
    name.strip_prefix(prefix)?
        .strip_suffix(".xml")?
        .parse::<u32>()
        .ok()
}

fn extract_pptx(bytes: &[u8]) -> Result<ExtractedDocument, String> {
    let mut archive =
        ZipArchive::new(Cursor::new(bytes)).map_err(|e| format!("Invalid .pptx archive: {e}"))?;
    let props = read_zip_string(&mut archive, "docProps/core.xml")
        .map(|x| parse_ooxml_core_props(&x))
        .unwrap_or_else(|| json!({}));

    let mut slides: Vec<(u32, String)> = Vec::new();
    for i in 0..archive.len() {
        if let Ok(f) = archive.by_index(i) {
            let name = f.name().to_string();
            if let Some(num) = slide_number_from_path(&name, "ppt/slides/slide") {
                slides.push((num, name));
            }
        }
    }
    slides.sort_by_key(|(n, _)| *n);

    let mut out = String::new();
    for (num, path) in &slides {
        out.push_str(&format!("## Slide {num}\n"));
        if let Some(xml) = read_zip_string(&mut archive, path) {
            let slide_txt = extract_drawingml_text(&xml);
            if !slide_txt.trim().is_empty() {
                out.push_str(slide_txt.trim());
                out.push('\n');
            }
        }
        let notes_path = format!("ppt/notesSlides/notesSlide{num}.xml");
        if let Some(notes_xml) = read_zip_string(&mut archive, &notes_path) {
            let notes_txt = extract_drawingml_text(&notes_xml);
            if !notes_txt.trim().is_empty() {
                out.push_str("[Speaker Notes]\n");
                out.push_str(notes_txt.trim());
                out.push('\n');
            }
        }
        out.push('\n');
    }

    Ok(ExtractedDocument {
        format: DocumentFormat::Pptx,
        format_label: DocumentFormat::Pptx.label().to_string(),
        text: if out.trim().is_empty() {
            "(empty PowerPoint presentation)".to_string()
        } else {
            out
        },
        metadata: json!({
            "slide_count": slides.len(),
            "core_properties": props,
        }),
        preview_jpeg: None,
    })
}

// ============================================================================
// OpenDocument Text & Presentation (.odt / .odp)
// ============================================================================

fn extract_odf_xml(bytes: &[u8], format: DocumentFormat) -> Result<ExtractedDocument, String> {
    let mut archive = ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| format!("Invalid {} archive: {e}", format.label()))?;
    let content = read_zip_string(&mut archive, "content.xml")
        .ok_or_else(|| "Missing content.xml in OpenDocument archive".to_string())?;

    let mut reader = XmlReader::from_str(&content);
    let mut out = String::new();
    let mut para = String::new();
    let mut capture = false;
    loop {
        match reader.read_event() {
            Ok(XmlEvent::Start(e)) => {
                let local = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                if matches!(local.as_str(), "p" | "h") {
                    para.clear();
                    capture = true;
                }
            }
            Ok(XmlEvent::Empty(e)) => {
                let local = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                if capture && matches!(local.as_str(), "s" | "tab") {
                    para.push(' ');
                } else if capture && local == "line-break" {
                    para.push('\n');
                }
            }
            Ok(XmlEvent::Text(t)) if capture => {
                para.push_str(&unescape_xml(&String::from_utf8_lossy(t.as_ref())));
            }
            Ok(XmlEvent::End(e)) => {
                let local = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                if matches!(local.as_str(), "p" | "h") {
                    let trimmed = para.trim();
                    if !trimmed.is_empty() {
                        out.push_str(trimmed);
                        out.push('\n');
                    }
                    para.clear();
                    capture = false;
                }
            }
            Ok(XmlEvent::Eof) | Err(_) => break,
            _ => {}
        }
    }

    Ok(ExtractedDocument {
        format,
        format_label: format.label().to_string(),
        text: out,
        metadata: json!({}),
        preview_jpeg: None,
    })
}

// ============================================================================
// Rich Text Format (.rtf)
// ============================================================================

fn extract_rtf(bytes: &[u8]) -> Result<ExtractedDocument, String> {
    let s = String::from_utf8_lossy(bytes);
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0usize;
    let mut skip_depths: Vec<bool> = vec![false];
    let mut uc_skip: usize = 1;

    while i < chars.len() {
        let skipping = *skip_depths.last().unwrap_or(&false);
        match chars[i] {
            '{' => {
                skip_depths.push(skipping);
                i += 1;
            }
            '}' => {
                if skip_depths.len() > 1 {
                    skip_depths.pop();
                }
                i += 1;
            }
            '\\' => {
                i += 1;
                if i >= chars.len() {
                    break;
                }
                match chars[i] {
                    '\\' | '{' | '}' => {
                        if !skipping {
                            out.push(chars[i]);
                        }
                        i += 1;
                    }
                    '*' => {
                        if let Some(last) = skip_depths.last_mut() {
                            *last = true;
                        }
                        i += 1;
                    }
                    '\'' => {
                        if i + 2 < chars.len() {
                            let hex: String = chars[i + 1..i + 3].iter().collect();
                            if let Ok(b) = u8::from_str_radix(&hex, 16)
                                && !skipping
                            {
                                out.push(b as char);
                            }
                            i += 3;
                        } else {
                            i += 1;
                        }
                    }
                    '~' => {
                        if !skipping {
                            out.push(' ');
                        }
                        i += 1;
                    }
                    '\n' | '\r' => {
                        if !skipping {
                            out.push('\n');
                        }
                        i += 1;
                    }
                    c if c.is_ascii_alphabetic() => {
                        let start = i;
                        while i < chars.len() && chars[i].is_ascii_alphabetic() {
                            i += 1;
                        }
                        let word: String = chars[start..i].iter().collect();
                        let mut neg = false;
                        if i < chars.len() && chars[i] == '-' {
                            neg = true;
                            i += 1;
                        }
                        let num_start = i;
                        while i < chars.len() && chars[i].is_ascii_digit() {
                            i += 1;
                        }
                        let num: Option<i64> = if i > num_start {
                            let n_str: String = chars[num_start..i].iter().collect();
                            n_str.parse::<i64>().ok().map(|v| if neg { -v } else { v })
                        } else {
                            None
                        };
                        if i < chars.len() && chars[i] == ' ' {
                            i += 1;
                        }
                        match word.as_str() {
                            "fonttbl" | "colortbl" | "stylesheet" | "info" | "pict" | "object"
                            | "header" | "footer" | "listtable" | "listoverridetable" => {
                                if let Some(last) = skip_depths.last_mut() {
                                    *last = true;
                                }
                            }
                            "uc" => {
                                if let Some(n) = num {
                                    uc_skip = n.clamp(0, 8) as usize;
                                }
                            }
                            "u" => {
                                if let Some(n) = num {
                                    let cp = if n < 0 { (n + 65536) as u32 } else { n as u32 };
                                    if !skipping && let Some(ch) = char::from_u32(cp) {
                                        out.push(ch);
                                    }
                                    // Skip replacement fallback chars after \uN.
                                    for _ in 0..uc_skip {
                                        if i < chars.len() && !matches!(chars[i], '{' | '}') {
                                            i += 1;
                                        }
                                    }
                                }
                            }
                            "par" | "line" => {
                                if !skipping {
                                    out.push('\n');
                                }
                            }
                            "tab" => {
                                if !skipping {
                                    out.push('\t');
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {
                        i += 1;
                    }
                }
            }
            '\r' | '\n' => {
                i += 1;
            }
            ch => {
                if !skipping {
                    out.push(ch);
                }
                i += 1;
            }
        }
    }

    Ok(ExtractedDocument {
        format: DocumentFormat::Rtf,
        format_label: DocumentFormat::Rtf.label().to_string(),
        text: out,
        metadata: json!({}),
        preview_jpeg: None,
    })
}

// ============================================================================
// Outlook & Email (.eml / .msg)
// ============================================================================

fn extract_eml(bytes: &[u8]) -> Result<ExtractedDocument, String> {
    let raw = String::from_utf8_lossy(bytes);
    let normalized = raw.replace("\r\n", "\n");
    let (head, body) = normalized.split_once("\n\n").unwrap_or((&normalized, ""));
    let mut headers: BTreeMap<String, String> = BTreeMap::new();
    let mut last_key: Option<String> = None;
    for line in head.lines() {
        if (line.starts_with(' ') || line.starts_with('\t'))
            && let Some(k) = &last_key
            && let Some(v) = headers.get_mut(k)
        {
            v.push(' ');
            v.push_str(line.trim());
        } else if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            headers.insert(key.clone(), v.trim().to_string());
            last_key = Some(key);
        }
    }

    let mut out = String::new();
    for key in ["from", "to", "cc", "date", "subject"] {
        if let Some(val) = headers.get(key) {
            let label = match key {
                "from" => "From",
                "to" => "To",
                "cc" => "Cc",
                "date" => "Date",
                _ => "Subject",
            };
            out.push_str(&format!("{label}: {val}\n"));
        }
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(body.trim());

    Ok(ExtractedDocument {
        format: DocumentFormat::Eml,
        format_label: DocumentFormat::Eml.label().to_string(),
        text: out,
        metadata: json!({
            "from": headers.get("from").cloned().unwrap_or_default(),
            "to": headers.get("to").cloned().unwrap_or_default(),
            "subject": headers.get("subject").cloned().unwrap_or_default(),
            "date": headers.get("date").cloned().unwrap_or_default(),
        }),
        preview_jpeg: None,
    })
}

fn extract_msg(bytes: &[u8]) -> Result<ExtractedDocument, String> {
    // Outlook .msg files are OLE2 CFB containers storing MAPI strings predominantly in UTF-16LE.
    let mut utf16_runs: Vec<String> = Vec::new();
    let mut current: Vec<u16> = Vec::new();
    for chunk in bytes.chunks_exact(2) {
        let code = u16::from_le_bytes([chunk[0], chunk[1]]);
        let printable = (0x20..=0x7E).contains(&code)
            || matches!(code, 0x09 | 0x0A | 0x0D)
            || (0xA0..=0x024F).contains(&code);
        if printable {
            current.push(code);
        } else {
            if current.len() >= 12 {
                let s = String::from_utf16_lossy(&current).trim().to_string();
                if !s.is_empty()
                    && !s.starts_with("__substg1.0_")
                    && !s.starts_with("__properties_version")
                    && !s.starts_with("__recip_version")
                    && !s.starts_with("__attach_version")
                    && !s.starts_with("Root Entry")
                {
                    utf16_runs.push(s);
                }
            }
            current.clear();
        }
    }
    if current.len() >= 12 {
        let s = String::from_utf16_lossy(&current).trim().to_string();
        if !s.is_empty() {
            utf16_runs.push(s);
        }
    }
    utf16_runs.dedup();
    let text = if utf16_runs.is_empty() {
        "[Outlook .msg binary — no readable text streams recovered]".to_string()
    } else {
        utf16_runs.join("\n\n")
    };
    Ok(ExtractedDocument {
        format: DocumentFormat::Msg,
        format_label: DocumentFormat::Msg.label().to_string(),
        text,
        metadata: json!({ "extracted_segments": utf16_runs.len() }),
        preview_jpeg: None,
    })
}

// ============================================================================
// Adobe PDF & Illustrator (.pdf / .ai)
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdfFormField {
    pub name: String,
    pub field_type: String,
    pub value: String,
}

fn pdf_obj_to_string(doc: &LopdfDocument, obj: &PdfObject) -> String {
    let resolved = match obj {
        PdfObject::Reference(id) => doc.get_object(*id).ok(),
        other => Some(other),
    };
    match resolved {
        Some(PdfObject::String(bytes, _)) => {
            if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
                let units: Vec<u16> = bytes[2..]
                    .chunks_exact(2)
                    .map(|c| u16::from_be_bytes([c[0], c[1]]))
                    .collect();
                String::from_utf16_lossy(&units)
            } else {
                String::from_utf8_lossy(bytes).into_owned()
            }
        }
        Some(PdfObject::Name(n)) => String::from_utf8_lossy(n).into_owned(),
        Some(PdfObject::Integer(i)) => i.to_string(),
        Some(PdfObject::Real(r)) => r.to_string(),
        Some(PdfObject::Boolean(b)) => b.to_string(),
        _ => String::new(),
    }
}

fn collect_pdf_fields(
    doc: &LopdfDocument,
    field_ids: &[PdfObject],
    prefix: &str,
    out: &mut Vec<PdfFormField>,
) {
    for item in field_ids {
        let dict = match item {
            PdfObject::Reference(id) => doc.get_dictionary(*id).ok(),
            PdfObject::Dictionary(d) => Some(d),
            _ => None,
        };
        let Some(dict) = dict else { continue };
        let part_name = dict
            .get(b"T")
            .ok()
            .map(|o| pdf_obj_to_string(doc, o))
            .unwrap_or_default();
        let full_name = if prefix.is_empty() {
            part_name
        } else if part_name.is_empty() {
            prefix.to_string()
        } else {
            format!("{prefix}.{part_name}")
        };
        if let Ok(PdfObject::Array(kids)) = dict.get(b"Kids") {
            collect_pdf_fields(doc, kids, &full_name, out);
        }
        if !full_name.is_empty() && (dict.has(b"FT") || dict.has(b"V") || !dict.has(b"Kids")) {
            let field_type = dict
                .get(b"FT")
                .ok()
                .map(|o| pdf_obj_to_string(doc, o))
                .unwrap_or_else(|| "Unknown".into());
            let value = dict
                .get(b"V")
                .ok()
                .map(|o| pdf_obj_to_string(doc, o))
                .unwrap_or_default();
            out.push(PdfFormField {
                name: full_name,
                field_type,
                value,
            });
        }
    }
}

/// Inspects AcroForm fields in a PDF using `lopdf`.
pub fn inspect_pdf_forms_bytes(bytes: &[u8]) -> Result<Vec<PdfFormField>, String> {
    let doc = LopdfDocument::load_mem(bytes).map_err(|e| format!("Invalid PDF: {e}"))?;
    let mut fields = Vec::new();
    let root_id = doc
        .trailer
        .get(b"Root")
        .ok()
        .and_then(|o| o.as_reference().ok());
    if let Some(root_id) = root_id
        && let Ok(catalog) = doc.get_dictionary(root_id)
        && let Ok(acro_obj) = catalog.get(b"AcroForm")
    {
        let acro_dict = match acro_obj {
            PdfObject::Reference(id) => doc.get_dictionary(*id).ok(),
            PdfObject::Dictionary(d) => Some(d),
            _ => None,
        };
        if let Some(acro) = acro_dict
            && let Ok(PdfObject::Array(arr)) = acro.get(b"Fields")
        {
            collect_pdf_fields(&doc, arr, "", &mut fields);
        }
    }
    Ok(fields)
}

fn inspect_pdf_metadata(bytes: &[u8]) -> Value {
    let Ok(doc) = LopdfDocument::load_mem(bytes) else {
        return json!({});
    };
    let page_count = doc.get_pages().len();
    let mut title = String::new();
    let mut author = String::new();
    let mut creator = String::new();
    if let Ok(info_ref) = doc.trailer.get(b"Info").and_then(PdfObject::as_reference)
        && let Ok(info) = doc.get_dictionary(info_ref)
    {
        if let Ok(o) = info.get(b"Title") {
            title = pdf_obj_to_string(&doc, o);
        }
        if let Ok(o) = info.get(b"Author") {
            author = pdf_obj_to_string(&doc, o);
        }
        if let Ok(o) = info.get(b"Creator") {
            creator = pdf_obj_to_string(&doc, o);
        }
    }
    let forms = inspect_pdf_forms_bytes(bytes).unwrap_or_default();
    json!({
        "page_count": page_count,
        "title": title,
        "author": author,
        "creator": creator,
        "form_fields": forms,
    })
}

fn extract_pdf_text_guarded(bytes: &[u8]) -> Result<String, String> {
    catch_unwind(AssertUnwindSafe(|| {
        pdf_extract::extract_text_from_mem(bytes)
    }))
    .map_err(|_| "PDF parser panicked on malformed structure".to_string())?
    .map_err(|e| format!("PDF text extraction failed: {e}"))
}

fn extract_pdf(bytes: &[u8]) -> Result<ExtractedDocument, String> {
    let metadata = inspect_pdf_metadata(bytes);
    let raw_text = extract_pdf_text_guarded(bytes);
    let mut text = match raw_text {
        Ok(t) if !t.trim().is_empty() => t,
        Ok(_) => String::new(),
        Err(e) => {
            // If form fields exist even when text extraction failed, still return them cleanly.
            if metadata
                .get("form_fields")
                .and_then(|v| v.as_array())
                .is_some_and(|a| !a.is_empty())
            {
                String::new()
            } else {
                return Err(e);
            }
        }
    };
    if let Some(fields) = metadata.get("form_fields").and_then(|v| v.as_array())
        && !fields.is_empty()
    {
        text.push_str("\n\n[PDF Form Fields]\n");
        for f in fields {
            let name = f.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let ft = f.get("field_type").and_then(|v| v.as_str()).unwrap_or("");
            let val = f.get("value").and_then(|v| v.as_str()).unwrap_or("");
            text.push_str(&format!("- {name} ({ft}): {val}\n"));
        }
    }
    if text.trim().is_empty() {
        return Err("no selectable text found (possibly a scanned image-only PDF)".into());
    }
    Ok(ExtractedDocument {
        format: DocumentFormat::Pdf,
        format_label: DocumentFormat::Pdf.label().to_string(),
        text,
        metadata,
        preview_jpeg: None,
    })
}

fn extract_ai(bytes: &[u8]) -> Result<ExtractedDocument, String> {
    let mut parts = Vec::new();
    let pdf_meta = inspect_pdf_metadata(bytes);
    if let Ok(t) = extract_pdf_text_guarded(bytes)
        && !t.trim().is_empty()
    {
        parts.push(t.trim().to_string());
    }
    let xmp = extract_xmp_packet(bytes);
    if let Some(xmp_summary) = &xmp {
        parts.push(format!("[Adobe XMP Metadata]\n{xmp_summary}"));
    }
    if parts.is_empty() {
        parts.push(
            "[Adobe Illustrator .ai file saved without PDF compatibility stream or XMP metadata]"
                .to_string(),
        );
    }
    Ok(ExtractedDocument {
        format: DocumentFormat::Ai,
        format_label: DocumentFormat::Ai.label().to_string(),
        text: parts.join("\n\n"),
        metadata: json!({
            "pdf_stream": pdf_meta,
            "has_xmp": xmp.is_some(),
        }),
        preview_jpeg: None,
    })
}

// ============================================================================
// Adobe Photoshop (.psd)
// ============================================================================

fn extract_psd(bytes: &[u8]) -> Result<ExtractedDocument, String> {
    let psd = catch_unwind(AssertUnwindSafe(|| psd::Psd::from_bytes(bytes)))
        .map_err(|_| "PSD parser panicked on malformed Photoshop file".to_string())?
        .map_err(|e| format!("Failed to parse Photoshop .psd: {e}"))?;

    let width = psd.width();
    let height = psd.height();
    let color_mode = format!("{:?}", psd.color_mode());
    let depth = format!("{:?}", psd.depth());

    let mut out = format!(
        "Adobe Photoshop Document ({width}×{height} px, {color_mode}, {depth})\n\nLayers ({}):\n",
        psd.layers().len()
    );
    let mut layers_meta = Vec::new();
    for (idx, layer) in psd.layers().iter().enumerate() {
        let name = layer.name();
        let visible = layer.visible();
        let opacity_pct = ((layer.opacity() as f32 / 255.0) * 100.0).round() as u32;
        let vis = if visible { "visible" } else { "hidden" };
        out.push_str(&format!(
            "{}. {} ({vis}, {opacity_pct}% opacity, {}×{} at {},{})\n",
            idx + 1,
            name,
            layer.width(),
            layer.height(),
            layer.layer_left(),
            layer.layer_top()
        ));
        layers_meta.push(json!({
            "name": name,
            "visible": visible,
            "opacity_pct": opacity_pct,
            "left": layer.layer_left(),
            "top": layer.layer_top(),
            "width": layer.width(),
            "height": layer.height(),
        }));
    }

    if let Some(xmp) = extract_xmp_packet(bytes) {
        out.push_str(&format!("\n[Adobe XMP Metadata]\n{xmp}\n"));
    }

    // Render flattened composite to a ≤1920px JPEG preview for vision-capable models.
    let preview_jpeg = if width > 0 && height > 0 && (width as u64) * (height as u64) <= 64_000_000
    {
        let rgba = psd.rgba();
        ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(width, height, rgba).and_then(|buf| {
            let dyn_img = image::DynamicImage::ImageRgba8(buf);
            let scaled = if width > 1920 || height > 1920 {
                dyn_img.resize(1920, 1920, image::imageops::FilterType::CatmullRom)
            } else {
                dyn_img
            };
            let rgb = scaled.to_rgb8();
            let mut jpeg = Cursor::new(Vec::new());
            JpegEncoder::new_with_quality(&mut jpeg, 86)
                .encode_image(&rgb)
                .ok()?;
            Some(jpeg.into_inner())
        })
    } else {
        None
    };

    Ok(ExtractedDocument {
        format: DocumentFormat::Psd,
        format_label: DocumentFormat::Psd.label().to_string(),
        text: out,
        metadata: json!({
            "width": width,
            "height": height,
            "color_mode": color_mode,
            "depth": depth,
            "layer_count": layers_meta.len(),
            "layers": layers_meta,
            "has_preview_jpeg": preview_jpeg.is_some(),
        }),
        preview_jpeg,
    })
}

// ============================================================================
// Adobe InDesign (.idml / .indd), PostScript (.eps), and Vector (.svg)
// ============================================================================

fn extract_idml(bytes: &[u8]) -> Result<ExtractedDocument, String> {
    let mut archive = ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| format!("Invalid Adobe .idml archive: {e}"))?;
    let mut story_files: Vec<String> = (0..archive.len())
        .filter_map(|i| archive.by_index(i).ok().map(|f| f.name().to_string()))
        .filter(|n| n.starts_with("Stories/") && n.ends_with(".xml"))
        .collect();
    story_files.sort();

    let mut out = String::new();
    for story in &story_files {
        if let Some(xml) = read_zip_string(&mut archive, story) {
            let mut reader = XmlReader::from_str(&xml);
            let mut in_content = false;
            let mut story_text = String::new();
            loop {
                match reader.read_event() {
                    Ok(XmlEvent::Start(e)) => {
                        if e.local_name().as_ref() == b"Content" {
                            in_content = true;
                        }
                    }
                    Ok(XmlEvent::Empty(e)) => {
                        if e.local_name().as_ref() == b"Br" {
                            story_text.push('\n');
                        }
                    }
                    Ok(XmlEvent::Text(t)) if in_content => {
                        story_text.push_str(&unescape_xml(&String::from_utf8_lossy(t.as_ref())));
                    }
                    Ok(XmlEvent::End(e)) => {
                        if e.local_name().as_ref() == b"Content" {
                            in_content = false;
                            story_text.push('\n');
                        }
                    }
                    Ok(XmlEvent::Eof) | Err(_) => break,
                    _ => {}
                }
            }
            if !story_text.trim().is_empty() {
                out.push_str(&format!("## {story}\n{}\n\n", story_text.trim()));
            }
        }
    }

    Ok(ExtractedDocument {
        format: DocumentFormat::Idml,
        format_label: DocumentFormat::Idml.label().to_string(),
        text: if out.trim().is_empty() {
            "(empty InDesign .idml package)".to_string()
        } else {
            out
        },
        metadata: json!({ "story_count": story_files.len() }),
        preview_jpeg: None,
    })
}

fn extract_xmp_packet(bytes: &[u8]) -> Option<String> {
    let start_pat = b"<x:xmpmeta";
    let end_pat = b"</x:xmpmeta>";
    let start = bytes
        .windows(start_pat.len())
        .position(|w| w == start_pat)?;
    let end_rel = bytes[start..]
        .windows(end_pat.len())
        .position(|w| w == end_pat)?;
    let packet = String::from_utf8_lossy(&bytes[start..start + end_rel + end_pat.len()]);

    let mut reader = XmlReader::from_str(&packet);
    let mut cur_tag = String::new();
    let mut lines: Vec<String> = Vec::new();
    loop {
        match reader.read_event() {
            Ok(XmlEvent::Start(e)) => {
                cur_tag = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                for attr in e.attributes().flatten() {
                    let k = String::from_utf8_lossy(attr.key.as_ref());
                    if matches!(
                        k.as_ref(),
                        "xmp:CreatorTool"
                            | "xmp:CreateDate"
                            | "xmp:ModifyDate"
                            | "pdf:Producer"
                            | "stFnt:fontName"
                            | "dc:format"
                    ) {
                        let v = String::from_utf8_lossy(&attr.value);
                        if !v.trim().is_empty() {
                            lines.push(format!("{k}: {}", v.trim()));
                        }
                    }
                }
            }
            Ok(XmlEvent::Text(t)) => {
                let v = unescape_xml(&String::from_utf8_lossy(t.as_ref()));
                let trimmed = v.trim();
                if !trimmed.is_empty() && !cur_tag.is_empty() && lines.len() < 80 {
                    lines.push(format!("{cur_tag}: {trimmed}"));
                }
            }
            Ok(XmlEvent::Eof) | Err(_) => break,
            _ => {}
        }
    }
    lines.dedup();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

fn extract_xmp_binary(bytes: &[u8], format: DocumentFormat) -> Result<ExtractedDocument, String> {
    let mut sections = Vec::new();
    if format == DocumentFormat::Eps {
        let head = String::from_utf8_lossy(&bytes[..bytes.len().min(32_768)]);
        let mut dsc = Vec::new();
        for line in head.lines() {
            if line.starts_with("%%Title:")
                || line.starts_with("%%Creator:")
                || line.starts_with("%%CreationDate:")
                || line.starts_with("%%BoundingBox:")
                || line.starts_with("%%Pages:")
                || line.starts_with("%%DocumentFonts:")
            {
                dsc.push(line.trim().to_string());
            }
        }
        if !dsc.is_empty() {
            sections.push(format!("[PostScript Header]\n{}", dsc.join("\n")));
        }
    }
    if let Some(xmp) = extract_xmp_packet(bytes) {
        sections.push(format!("[Adobe XMP Metadata]\n{xmp}"));
    }
    if sections.is_empty() {
        sections.push(format!(
            "[{} binary ({} bytes) — no embedded XMP metadata packet found]",
            format.label(),
            bytes.len()
        ));
    }
    Ok(ExtractedDocument {
        format,
        format_label: format.label().to_string(),
        text: sections.join("\n\n"),
        metadata: json!({ "bytes": bytes.len() }),
        preview_jpeg: None,
    })
}

fn extract_svg(bytes: &[u8]) -> Result<ExtractedDocument, String> {
    let xml = String::from_utf8_lossy(bytes);
    let mut reader = XmlReader::from_str(&xml);
    let mut width = String::new();
    let mut height = String::new();
    let mut view_box = String::new();
    let mut texts: Vec<String> = Vec::new();
    let mut in_text_tag = false;

    loop {
        match reader.read_event() {
            Ok(XmlEvent::Start(e)) => {
                let local = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                if local == "svg" {
                    for attr in e.attributes().flatten() {
                        let local_key = attr.key.local_name();
                        let k = String::from_utf8_lossy(local_key.as_ref());
                        let v = String::from_utf8_lossy(&attr.value);
                        match k.as_ref() {
                            "width" => width = v.into_owned(),
                            "height" => height = v.into_owned(),
                            "viewBox" => view_box = v.into_owned(),
                            _ => {}
                        }
                    }
                } else if matches!(local.as_str(), "title" | "desc" | "text" | "tspan") {
                    in_text_tag = true;
                }
            }
            Ok(XmlEvent::Text(t)) if in_text_tag => {
                let v = unescape_xml(&String::from_utf8_lossy(t.as_ref()));
                if !v.trim().is_empty() {
                    texts.push(v.trim().to_string());
                }
            }
            Ok(XmlEvent::End(e)) => {
                let local = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                if matches!(local.as_str(), "title" | "desc" | "text" | "tspan") {
                    in_text_tag = false;
                }
            }
            Ok(XmlEvent::Eof) | Err(_) => break,
            _ => {}
        }
    }

    let mut out = format!("SVG Vector (width={width}, height={height}, viewBox={view_box})\n");
    if !texts.is_empty() {
        out.push_str(&format!("Text labels: {}\n\n", texts.join(" | ")));
    }
    out.push_str(xml.trim());
    Ok(ExtractedDocument {
        format: DocumentFormat::Svg,
        format_label: DocumentFormat::Svg.label().to_string(),
        text: out,
        metadata: json!({
            "width": width,
            "height": height,
            "viewBox": view_box,
            "text_labels": texts,
        }),
        preview_jpeg: None,
    })
}

// ============================================================================
// Pure-Rust Document Generators & Form Fillers (.xlsx / .docx / .pdf)
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XlsxSheetSpec {
    pub name: String,
    #[serde(default)]
    pub headers: Vec<String>,
    #[serde(default)]
    pub rows: Vec<Vec<Value>>,
}

/// Generates a multi-sheet Excel `.xlsx` workbook with bold headers, typed cells, formulas, and auto-fit columns.
pub fn create_xlsx_bytes(sheets: &[XlsxSheetSpec]) -> Result<Vec<u8>, String> {
    if sheets.is_empty() {
        return Err("At least one worksheet is required.".into());
    }
    let mut workbook = XlsxWorkbook::new();
    let header_fmt = XlsxFormat::new().set_bold();

    for (idx, spec) in sheets.iter().enumerate() {
        let ws = workbook.add_worksheet();
        let clean_name: String = spec
            .name
            .chars()
            .filter(|c| !matches!(c, '\\' | '/' | '?' | '*' | '[' | ']' | ':'))
            .take(31)
            .collect();
        let sheet_name = if clean_name.trim().is_empty() {
            format!("Sheet{}", idx + 1)
        } else {
            clean_name
        };
        ws.set_name(&sheet_name)
            .map_err(|e| format!("Invalid sheet name '{sheet_name}': {e}"))?;

        let mut row_cursor: u32 = 0;
        if !spec.headers.is_empty() {
            for (c, h) in spec.headers.iter().enumerate() {
                ws.write_string_with_format(row_cursor, c as u16, h, &header_fmt)
                    .map_err(|e| format!("XLSX header write failed: {e}"))?;
            }
            row_cursor += 1;
        }

        for row in &spec.rows {
            for (c, cell) in row.iter().enumerate() {
                let col = c as u16;
                match cell {
                    Value::Null => {}
                    Value::Bool(b) => {
                        ws.write_boolean(row_cursor, col, *b)
                            .map_err(|e| format!("XLSX bool write failed: {e}"))?;
                    }
                    Value::Number(n) => {
                        if let Some(f) = n.as_f64() {
                            ws.write_number(row_cursor, col, f)
                                .map_err(|e| format!("XLSX number write failed: {e}"))?;
                        }
                    }
                    Value::String(s) => {
                        if s.starts_with('=') && s.len() > 1 {
                            ws.write_formula(row_cursor, col, XlsxFormula::new(s))
                                .map_err(|e| format!("XLSX formula write failed: {e}"))?;
                        } else {
                            ws.write_string(row_cursor, col, s)
                                .map_err(|e| format!("XLSX string write failed: {e}"))?;
                        }
                    }
                    other => {
                        ws.write_string(row_cursor, col, other.to_string())
                            .map_err(|e| format!("XLSX write failed: {e}"))?;
                    }
                }
            }
            row_cursor += 1;
        }
        ws.autofit();
    }

    workbook
        .save_to_buffer()
        .map_err(|e| format!("Failed to encode .xlsx workbook: {e}"))
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DocxSectionSpec {
    #[serde(default)]
    pub heading: Option<String>,
    #[serde(default)]
    pub paragraphs: Vec<String>,
    #[serde(default)]
    pub bullets: Vec<String>,
    #[serde(default)]
    pub table: Option<Vec<Vec<String>>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DocxSpec {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub sections: Vec<DocxSectionSpec>,
}

/// Generates a clean, standards-compliant Word `.docx` document in pure Rust.
pub fn create_docx_bytes(spec: &DocxSpec) -> Result<Vec<u8>, String> {
    let mut body = String::new();
    if let Some(title) = spec.title.as_deref().filter(|s| !s.trim().is_empty()) {
        body.push_str(&format!(
            "<w:p><w:pPr><w:pStyle w:val=\"Title\"/></w:pPr><w:r><w:rPr><w:b/><w:sz w:val=\"40\"/></w:rPr><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
            escape_xml(title)
        ));
    }
    if let Some(sub) = spec.subtitle.as_deref().filter(|s| !s.trim().is_empty()) {
        body.push_str(&format!(
            "<w:p><w:r><w:rPr><w:i/><w:color w:val=\"555555\"/></w:rPr><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
            escape_xml(sub)
        ));
    }
    for sec in &spec.sections {
        if let Some(h) = sec.heading.as_deref().filter(|s| !s.trim().is_empty()) {
            body.push_str(&format!(
                "<w:p><w:pPr><w:pStyle w:val=\"Heading1\"/></w:pPr><w:r><w:rPr><w:b/><w:sz w:val=\"28\"/></w:rPr><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
                escape_xml(h)
            ));
        }
        for p in &sec.paragraphs {
            body.push_str(&format!(
                "<w:p><w:r><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
                escape_xml(p)
            ));
        }
        for b in &sec.bullets {
            body.push_str(&format!(
                "<w:p><w:pPr><w:ind w:left=\"360\"/></w:pPr><w:r><w:t xml:space=\"preserve\">• {}</w:t></w:r></w:p>",
                escape_xml(b)
            ));
        }
        if let Some(table) = &sec.table
            && !table.is_empty()
        {
            body.push_str("<w:tbl><w:tblPr><w:tblBorders><w:top w:val=\"single\" w:sz=\"4\" w:color=\"CCCCCC\"/><w:bottom w:val=\"single\" w:sz=\"4\" w:color=\"CCCCCC\"/><w:left w:val=\"single\" w:sz=\"4\" w:color=\"CCCCCC\"/><w:right w:val=\"single\" w:sz=\"4\" w:color=\"CCCCCC\"/><w:insideH w:val=\"single\" w:sz=\"4\" w:color=\"DDDDDD\"/><w:insideV w:val=\"single\" w:sz=\"4\" w:color=\"DDDDDD\"/></w:tblBorders></w:tblPr>");
            for (r_idx, row) in table.iter().enumerate() {
                body.push_str("<w:tr>");
                for cell in row {
                    let bold = if r_idx == 0 {
                        "<w:rPr><w:b/></w:rPr>"
                    } else {
                        ""
                    };
                    body.push_str(&format!(
                        "<w:tc><w:p><w:r>{bold}<w:t xml:space=\"preserve\">{}</w:t></w:r></w:p></w:tc>",
                        escape_xml(cell)
                    ));
                }
                body.push_str("</w:tr>");
            }
            body.push_str("</w:tbl>");
        }
    }

    let document_xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
         <w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">\
         <w:body>{body}<w:sectPr><w:pgSz w:w=\"12240\" w:h=\"15840\"/><w:pgMar w:top=\"1440\" w:right=\"1440\" w:bottom=\"1440\" w:left=\"1440\"/></w:sectPr></w:body></w:document>"
    );
    let content_types = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
        <Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
        <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
        <Default Extension=\"xml\" ContentType=\"application/xml\"/>\
        <Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/>\
        <Override PartName=\"/word/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml\"/>\
        </Types>";
    let rels = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
        <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
        <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"word/document.xml\"/>\
        </Relationships>";
    let doc_rels = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
        <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
        <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" Target=\"styles.xml\"/>\
        </Relationships>";
    let styles = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
        <w:styles xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">\
        <w:style w:type=\"paragraph\" w:styleId=\"Title\"><w:name w:val=\"Title\"/></w:style>\
        <w:style w:type=\"paragraph\" w:styleId=\"Heading1\"><w:name w:val=\"heading 1\"/></w:style>\
        </w:styles>";

    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    for (name, data) in [
        ("[Content_Types].xml", content_types.as_bytes()),
        ("_rels/.rels", rels.as_bytes()),
        ("word/_rels/document.xml.rels", doc_rels.as_bytes()),
        ("word/styles.xml", styles.as_bytes()),
        ("word/document.xml", document_xml.as_bytes()),
    ] {
        writer
            .start_file(name, opts)
            .map_err(|e| format!("ZIP write start error: {e}"))?;
        writer
            .write_all(data)
            .map_err(|e| format!("ZIP write error: {e}"))?;
    }
    let cursor = writer
        .finish()
        .map_err(|e| format!("ZIP finish error: {e}"))?;
    Ok(cursor.into_inner())
}

/// Fills `{{key}}` placeholders inside an existing Word `.docx` template while preserving all
/// company styles, logos, headers, footers, and tables.
pub fn fill_docx_template_bytes(
    template_bytes: &[u8],
    replacements: &[(String, String)],
) -> Result<(Vec<u8>, usize), String> {
    let mut archive = ZipArchive::new(Cursor::new(template_bytes))
        .map_err(|e| format!("Invalid template .docx: {e}"))?;
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    let mut count = 0usize;

    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("ZIP entry error: {e}"))?;
        let name = entry.name().to_string();
        let mut buf = Vec::new();
        entry
            .read_to_end(&mut buf)
            .map_err(|e| format!("ZIP read error: {e}"))?;

        let is_word_xml = name == "word/document.xml"
            || (name.starts_with("word/header") && name.ends_with(".xml"))
            || (name.starts_with("word/footer") && name.ends_with(".xml"));
        if is_word_xml && let Ok(mut xml) = String::from_utf8(buf.clone()) {
            for (k, v) in replacements {
                let needle = if k.starts_with("{{") && k.ends_with("}}") {
                    k.clone()
                } else {
                    format!("{{{{{k}}}}}")
                };
                let hits = xml.matches(&needle).count();
                if hits > 0 {
                    count += hits;
                    xml = xml.replace(&needle, &escape_xml(v));
                }
            }
            buf = xml.into_bytes();
        }

        writer
            .start_file(&name, opts)
            .map_err(|e| format!("ZIP start_file error: {e}"))?;
        writer
            .write_all(&buf)
            .map_err(|e| format!("ZIP write_all error: {e}"))?;
    }
    let cursor = writer
        .finish()
        .map_err(|e| format!("ZIP finish error: {e}"))?;
    Ok((cursor.into_inner(), count))
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PdfCreateSpec {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub sections: Vec<DocxSectionSpec>,
}

fn pdf_escape_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            '•' => out.push_str("- "),
            '–' | '—' => out.push('-'),
            '’' | '‘' => out.push('\''),
            '“' | '”' => out.push('"'),
            c if (0x20..=0x7E).contains(&(c as u32)) => out.push(c),
            _ => out.push(' '),
        }
    }
    out
}

fn wrap_line(text: &str, max_chars: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for para in text.lines() {
        if para.trim().is_empty() {
            lines.push(String::new());
            continue;
        }
        let mut cur = String::new();
        for word in para.split_whitespace() {
            if !cur.is_empty() && cur.len() + 1 + word.len() > max_chars {
                lines.push(std::mem::take(&mut cur));
            }
            if !cur.is_empty() {
                cur.push(' ');
            }
            cur.push_str(word);
        }
        if !cur.is_empty() {
            lines.push(cur);
        }
    }
    lines
}

/// Generates a clean, multi-page PDF 1.4 document with automatic word wrapping and pagination.
pub fn create_pdf_bytes(spec: &PdfCreateSpec) -> Result<Vec<u8>, String> {
    // Line format: (is_bold, font_size, text)
    let mut lines: Vec<(bool, u32, String)> = Vec::new();
    if let Some(title) = spec.title.as_deref().filter(|s| !s.trim().is_empty()) {
        for l in wrap_line(title, 54) {
            lines.push((true, 18, l));
        }
        lines.push((false, 10, String::new()));
    }
    for sec in &spec.sections {
        if let Some(h) = sec.heading.as_deref().filter(|s| !s.trim().is_empty()) {
            for l in wrap_line(h, 66) {
                lines.push((true, 13, l));
            }
        }
        for p in &sec.paragraphs {
            for l in wrap_line(p, 84) {
                lines.push((false, 11, l));
            }
            lines.push((false, 8, String::new()));
        }
        for b in &sec.bullets {
            for (idx, l) in wrap_line(b, 80).into_iter().enumerate() {
                let prefix = if idx == 0 { "  - " } else { "    " };
                lines.push((false, 11, format!("{prefix}{l}")));
            }
        }
        if let Some(table) = &sec.table {
            for (r_idx, row) in table.iter().enumerate() {
                let joined = row.join(" | ");
                for l in wrap_line(&joined, 84) {
                    lines.push((r_idx == 0, 10, l));
                }
            }
            lines.push((false, 8, String::new()));
        }
    }
    if lines.is_empty() {
        lines.push((false, 11, "(empty document)".into()));
    }

    // Paginate onto US Letter (612 × 792 pt, 54 pt margins).
    let mut pages_streams: Vec<String> = Vec::new();
    let mut cur_stream = String::new();
    let mut y: i32 = 738;
    for (bold, size, text) in lines {
        let step = (size as i32) + 5;
        if y - step < 54 {
            pages_streams.push(std::mem::take(&mut cur_stream));
            y = 738;
        }
        if !text.is_empty() {
            let font = if bold { "/F2" } else { "/F1" };
            cur_stream.push_str(&format!(
                "BT {font} {size} Tf 54 {y} Td ({}) Tj ET\n",
                pdf_escape_text(&text)
            ));
        }
        y -= step;
    }
    if !cur_stream.is_empty() || pages_streams.is_empty() {
        pages_streams.push(cur_stream);
    }

    // Object numbering:
    // 1: Catalog, 2: Pages, 3: F1 Helvetica, 4: F2 Helvetica-Bold,
    // For each page i: (5 + 2*i) = Page, (6 + 2*i) = Content stream
    let page_count = pages_streams.len();
    let mut objs: Vec<String> = Vec::with_capacity(4 + page_count * 2);
    objs.push("1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".into());
    let kids: Vec<String> = (0..page_count)
        .map(|i| format!("{} 0 R", 5 + 2 * i))
        .collect();
    objs.push(format!(
        "2 0 obj\n<< /Type /Pages /Kids [{}] /Count {} >>\nendobj\n",
        kids.join(" "),
        page_count
    ));
    objs.push("3 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n".into());
    objs.push(
        "4 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold >>\nendobj\n".into(),
    );
    for (i, stream) in pages_streams.into_iter().enumerate() {
        let page_id = 5 + 2 * i;
        let content_id = 6 + 2 * i;
        objs.push(format!(
            "{page_id} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {content_id} 0 R /Resources << /Font << /F1 3 0 R /F2 4 0 R >> >> >>\nendobj\n"
        ));
        objs.push(format!(
            "{content_id} 0 obj\n<< /Length {} >>\nstream\n{}endstream\nendobj\n",
            stream.len(),
            stream
        ));
    }

    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n");
    let mut offsets = vec![0usize];
    for obj in &objs {
        offsets.push(pdf.len());
        pdf.extend_from_slice(obj.as_bytes());
    }
    let xref_offset = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n", offsets.len()).as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for off in offsets.iter().skip(1) {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
            offsets.len()
        )
        .as_bytes(),
    );
    Ok(pdf)
}

/// Fills AcroForm fields in an existing PDF and sets `/NeedAppearances true` so viewers render values.
pub fn fill_pdf_form_bytes(
    bytes: &[u8],
    values: &[(String, String)],
) -> Result<(Vec<u8>, usize), String> {
    let mut doc = LopdfDocument::load_mem(bytes).map_err(|e| format!("Invalid PDF: {e}"))?;
    let lookup: BTreeMap<String, String> = values.iter().cloned().collect();
    let mut filled = 0usize;

    let obj_ids: Vec<PdfObjectId> = doc.objects.keys().copied().collect();
    for id in obj_ids {
        let maybe_name = doc
            .get_dictionary(id)
            .ok()
            .and_then(|d| d.get(b"T").ok())
            .map(|o| pdf_obj_to_string(&doc, o));
        if let Some(name) = maybe_name
            && let Some(new_val) = lookup.get(&name)
            && let Ok(dict) = doc.get_dictionary_mut(id)
        {
            let is_btn = dict
                .get(b"FT")
                .ok()
                .and_then(|o| o.as_name().ok())
                .is_some_and(|n| n == b"Btn");
            if is_btn {
                dict.set("V", PdfObject::Name(new_val.as_bytes().to_vec()));
                dict.set("AS", PdfObject::Name(new_val.as_bytes().to_vec()));
            } else {
                dict.set(
                    "V",
                    PdfObject::String(new_val.as_bytes().to_vec(), StringFormat::Literal),
                );
                dict.remove(b"AP");
            }
            filled += 1;
        }
    }

    // Ask PDF viewers to regenerate field appearances from `/V`.
    let acro_ref = doc
        .trailer
        .get(b"Root")
        .ok()
        .and_then(|o| o.as_reference().ok())
        .and_then(|rid| doc.get_dictionary(rid).ok())
        .and_then(|cat| cat.get(b"AcroForm").ok())
        .and_then(|o| o.as_reference().ok());
    if let Some(acro_id) = acro_ref
        && let Ok(acro) = doc.get_dictionary_mut(acro_id)
    {
        acro.set("NeedAppearances", PdfObject::Boolean(true));
    }

    let mut out = Vec::new();
    doc.save_to(&mut out)
        .map_err(|e| format!("Failed to save filled PDF: {e}"))?;
    Ok((out, filled))
}

/// Merges two or more PDFs into a single PDF document using `lopdf`.
pub fn merge_pdfs_bytes(inputs: &[&[u8]]) -> Result<(Vec<u8>, usize), String> {
    if inputs.len() < 2 {
        return Err("Provide at least 2 PDF files to merge.".into());
    }
    let mut merged = LopdfDocument::with_version("1.5");
    let pages_id = merged.new_object_id();
    let mut all_page_ids: Vec<PdfObject> = Vec::new();
    let mut max_id = pages_id.0;

    for (idx, raw) in inputs.iter().enumerate() {
        let mut doc = LopdfDocument::load_mem(raw)
            .map_err(|e| format!("Invalid PDF input #{}: {e}", idx + 1))?;
        doc.renumber_objects_with(max_id + 1);
        max_id = doc.max_id;
        let doc_pages: Vec<PdfObjectId> = doc.get_pages().into_values().collect();
        for (id, obj) in doc.objects {
            merged.objects.insert(id, obj);
        }
        for pid in doc_pages {
            if let Ok(pdict) = merged.get_dictionary_mut(pid) {
                pdict.set("Parent", pages_id);
            }
            all_page_ids.push(PdfObject::Reference(pid));
        }
    }

    let total_pages = all_page_ids.len();
    let mut pages_dict = lopdf::Dictionary::new();
    pages_dict.set("Type", PdfObject::Name(b"Pages".to_vec()));
    pages_dict.set("Kids", PdfObject::Array(all_page_ids));
    pages_dict.set("Count", PdfObject::Integer(total_pages as i64));
    merged
        .objects
        .insert(pages_id, PdfObject::Dictionary(pages_dict));
    let mut catalog_dict = lopdf::Dictionary::new();
    catalog_dict.set("Type", PdfObject::Name(b"Catalog".to_vec()));
    catalog_dict.set("Pages", PdfObject::Reference(pages_id));
    let catalog_id = merged.add_object(PdfObject::Dictionary(catalog_dict));
    merged.trailer.set("Root", catalog_id);
    merged.max_id = merged.objects.keys().map(|(id, _)| *id).max().unwrap_or(1);

    let mut out = Vec::new();
    merged
        .save_to(&mut out)
        .map_err(|e| format!("Failed to save merged PDF: {e}"))?;
    Ok((out, total_pages))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docx_create_extract_and_template_fill_round_trip() {
        let bytes = create_docx_bytes(&DocxSpec {
            title: Some("Q4 Operations Report".into()),
            subtitle: Some("Prepared for {{client_name}}".into()),
            sections: vec![DocxSectionSpec {
                heading: Some("Summary".into()),
                paragraphs: vec!["Total savings: {{savings}}".into()],
                bullets: vec!["Automated invoice triage".into()],
                table: Some(vec![
                    vec!["Department".into(), "Hours Saved".into()],
                    vec!["Finance".into(), "42".into()],
                ]),
            }],
        })
        .unwrap();

        let extracted = extract_document_from_bytes(&bytes, Some("report.docx"), "", None).unwrap();
        assert_eq!(extracted.format, DocumentFormat::Docx);
        assert!(
            extracted.text.contains("# Q4 Operations Report"),
            "{}",
            extracted.text
        );
        assert!(
            extracted.text.contains("| Department | Hours Saved |"),
            "{}",
            extracted.text
        );
        assert!(extracted.text.contains("{{client_name}}"));

        let (filled, hits) = fill_docx_template_bytes(
            &bytes,
            &[
                ("client_name".into(), "Acme Corp".into()),
                ("savings".into(), "$14,500/mo".into()),
            ],
        )
        .unwrap();
        assert_eq!(hits, 2);
        let after = extract_document_from_bytes(&filled, Some("out.docx"), "", None).unwrap();
        assert!(after.text.contains("Acme Corp"));
        assert!(after.text.contains("$14,500/mo"));
    }

    #[test]
    fn xlsx_create_and_extract_round_trip() {
        let bytes = create_xlsx_bytes(&[XlsxSheetSpec {
            name: "Invoices".into(),
            headers: vec!["Vendor".into(), "Amount".into(), "Approved".into()],
            rows: vec![
                vec![json!("Contoso"), json!(1250.5), json!(true)],
                vec![json!("Northwind"), json!(749.5), json!(false)],
            ],
        }])
        .unwrap();
        let extracted = extract_document_from_bytes(&bytes, Some("ledger.xlsx"), "", None).unwrap();
        assert_eq!(extracted.format, DocumentFormat::Xlsx);
        assert!(
            extracted.text.contains("## Sheet: Invoices"),
            "{}",
            extracted.text
        );
        assert!(extracted.text.contains("Contoso"));
        assert!(extracted.text.contains("1250.5"));
    }

    #[test]
    fn pptx_and_idml_and_rtf_and_eml_and_svg_extract_cleanly() {
        // Minimal PPTX with slide + speaker notes
        let mut ppt = ZipWriter::new(Cursor::new(Vec::new()));
        let opts = SimpleFileOptions::default();
        ppt.start_file("ppt/slides/slide1.xml", opts).unwrap();
        ppt.write_all(b"<p:sld xmlns:p=\"urn:p\" xmlns:a=\"urn:a\"><a:p><a:r><a:t>Executive Deck</a:t></a:r></a:p></p:sld>").unwrap();
        ppt.start_file("ppt/notesSlides/notesSlide1.xml", opts)
            .unwrap();
        ppt.write_all(b"<p:notes xmlns:p=\"urn:p\" xmlns:a=\"urn:a\"><a:p><a:r><a:t>Emphasize ROI</a:t></a:r></a:p></p:notes>").unwrap();
        let ppt_bytes = ppt.finish().unwrap().into_inner();
        let ppt_doc = extract_document_from_bytes(&ppt_bytes, Some("deck.pptx"), "", None).unwrap();
        assert!(ppt_doc.text.contains("Executive Deck"));
        assert!(ppt_doc.text.contains("Emphasize ROI"));

        // Minimal Adobe IDML
        let mut idml = ZipWriter::new(Cursor::new(Vec::new()));
        idml.start_file("Stories/Story_u1.xml", opts).unwrap();
        idml.write_all(b"<idPkg:Story><Story><ParagraphStyleRange><CharacterStyleRange><Content>Brand Brochure 2026</Content></CharacterStyleRange></ParagraphStyleRange></Story></idPkg:Story>").unwrap();
        let idml_bytes = idml.finish().unwrap().into_inner();
        let idml_doc =
            extract_document_from_bytes(&idml_bytes, Some("flyer.idml"), "", None).unwrap();
        assert!(idml_doc.text.contains("Brand Brochure 2026"));

        // RTF
        let rtf = br"{\rtf1\ansi{\fonttbl\f0 Arial;}Quarterly Memo\par Line two}";
        let rtf_doc = extract_document_from_bytes(rtf, Some("memo.rtf"), "", None).unwrap();
        assert!(rtf_doc.text.contains("Quarterly Memo"));
        assert!(rtf_doc.text.contains("Line two"));
        assert!(!rtf_doc.text.contains("Arial"));

        // EML
        let eml = b"From: ops@example.com\r\nSubject: Invoice #404\r\n\r\nPlease approve payment.";
        let eml_doc = extract_document_from_bytes(eml, Some("mail.eml"), "", None).unwrap();
        assert!(eml_doc.text.contains("Invoice #404"));
        assert!(eml_doc.text.contains("Please approve payment."));

        // SVG
        let svg = b"<svg width=\"200\" height=\"100\" viewBox=\"0 0 200 100\"><title>Logo</title><text>Gestu</text></svg>";
        let svg_doc = extract_document_from_bytes(svg, Some("logo.svg"), "", None).unwrap();
        assert!(svg_doc.text.contains("Logo"));
        assert!(svg_doc.text.contains("Gestu"));
    }

    #[test]
    fn pdf_create_and_merge_round_trip() {
        let p1 = create_pdf_bytes(&PdfCreateSpec {
            title: Some("Invoice Alpha".into()),
            sections: vec![DocxSectionSpec {
                heading: Some("Line Items".into()),
                paragraphs: vec!["Consulting retainer: $4,200".into()],
                ..Default::default()
            }],
        })
        .unwrap();
        let p2 = create_pdf_bytes(&PdfCreateSpec {
            title: Some("Appendix Beta".into()),
            sections: vec![DocxSectionSpec {
                paragraphs: vec!["Signed approval attached.".into()],
                ..Default::default()
            }],
        })
        .unwrap();

        let d1 = extract_document_from_bytes(&p1, Some("inv.pdf"), "", None).unwrap();
        assert!(d1.text.contains("Invoice Alpha"), "{}", d1.text);
        assert!(d1.text.contains("4,200"), "{}", d1.text);

        let (merged, count) = merge_pdfs_bytes(&[&p1, &p2]).unwrap();
        assert_eq!(count, 2);
        let dm = extract_document_from_bytes(&merged, Some("merged.pdf"), "", None).unwrap();
        assert!(dm.text.contains("Invoice Alpha"));
        assert!(dm.text.contains("Appendix Beta"));
    }
}
