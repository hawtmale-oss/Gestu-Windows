//! Pure-Rust Microsoft Office and Adobe document tools (`doc_inspect`, `doc_create_xlsx`,
//! `doc_create_docx`, `doc_pdf`), confined to the active workspace / shared folders via
//! [`ScopedHostFileResolver`] and protected by [`ActionConfirmationGate`] on all writes.

use std::fs;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use gestu_llm::documents::{
    DocxSectionSpec, DocxSpec, PdfCreateSpec, XlsxSheetSpec, create_docx_bytes, create_pdf_bytes,
    create_xlsx_bytes, extract_document_from_bytes, fill_docx_template_bytes, fill_pdf_form_bytes,
    inspect_pdf_forms_bytes, merge_pdfs_bytes,
};
use gestu_llm::stream::ToolSchema;
use serde_json::{Value, json};

use crate::gates::DestructiveActionType;
use crate::registry::{Tool, ToolContext, ToolEffect};
use crate::scoped_fs::{FsResolverSlot, confirm_fs_write};

const MAX_DOC_READ_BYTES: u64 = 32 * 1024 * 1024;

fn parse_sections(args: &Value) -> Result<Vec<DocxSectionSpec>, String> {
    match args.get("sections") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("Invalid 'sections' array: {e}")),
    }
}

fn ensure_parent_and_write(path: &std::path::Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed to create parent folder: {e}"))?;
    }
    fs::write(path, bytes).map_err(|e| format!("Failed to write {}: {e}", path.display()))
}

// --- 1. doc_inspect ---

#[derive(Default)]
pub struct DocInspectTool {
    pub(crate) slot: FsResolverSlot,
}

impl Tool for DocInspectTool {
    fn id(&self) -> &'static str {
        "doc_inspect"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Inspect and extract text, tables, sheets, slides, PDF AcroForm fields, PSD layers, or Adobe XMP metadata from Office (.docx, .xlsx, .xls, .pptx, .rtf, .odt, .ods, .eml, .msg) and Adobe (.pdf, .ai, .psd, .idml, .indd, .eps, .svg) files.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path inside workspace or shared folders" },
                    "sheet": { "type": "string", "description": "Optional Excel/ODS sheet name filter" },
                    "max_chars": { "type": "integer", "description": "Optional output character cap (default 24000)" }
                },
                "required": ["path"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let resolver = self.slot.resolver(ctx);
            let resolved = match resolver.resolve(args.get("path").and_then(|v| v.as_str()), false)
            {
                Ok(r) => r,
                Err(e) => return json!({ "success": false, "error": e.to_string() }),
            };
            if !resolved.path.is_file() {
                return json!({ "success": false, "error": format!("{} is not a file.", resolved.path.display()) });
            }
            let Ok(meta) = fs::metadata(&resolved.path) else {
                return json!({ "success": false, "error": "Failed to stat file." });
            };
            if meta.len() > MAX_DOC_READ_BYTES {
                return json!({ "success": false, "error": format!("File exceeds 32 MB inspection cap ({} bytes).", meta.len()) });
            }
            let Ok(bytes) = fs::read(&resolved.path) else {
                return json!({ "success": false, "error": "Failed to read file bytes." });
            };
            let sheet = args.get("sheet").and_then(|v| v.as_str());
            let max_chars = args
                .get("max_chars")
                .and_then(|v| v.as_u64())
                .unwrap_or(24_000)
                .clamp(500, 120_000) as usize;
            let file_name = resolved.path.file_name().and_then(|s| s.to_str());
            match extract_document_from_bytes(&bytes, file_name, "", sheet) {
                Ok(doc) => {
                    let count = doc.text.chars().count();
                    let text = if count > max_chars {
                        let prefix: String = doc.text.chars().take(max_chars).collect();
                        format!("{prefix}\n…[truncated after {max_chars} of {count} chars]")
                    } else {
                        doc.text
                    };
                    json!({
                        "success": true,
                        "path": resolved.path.display().to_string(),
                        "format": doc.format_label,
                        "size_bytes": bytes.len(),
                        "metadata": doc.metadata,
                        "text": text,
                    })
                }
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

// --- 2. doc_create_xlsx ---

#[derive(Default)]
pub struct DocCreateXlsxTool {
    pub(crate) slot: FsResolverSlot,
}

impl Tool for DocCreateXlsxTool {
    fn id(&self) -> &'static str {
        "doc_create_xlsx"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Create a multi-sheet Microsoft Excel (.xlsx) workbook with headers, typed rows, Excel formulas (strings starting with '='), and auto-fit columns.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Output .xlsx path inside workspace/shared folder" },
                    "sheets": {
                        "type": "array",
                        "description": "Worksheets to create",
                        "items": {
                            "type": "object",
                            "properties": {
                                "name": { "type": "string" },
                                "headers": { "type": "array", "items": { "type": "string" } },
                                "rows": { "type": "array", "items": { "type": "array" } }
                            },
                            "required": ["name"]
                        }
                    }
                },
                "required": ["path", "sheets"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let resolver = self.slot.resolver(ctx);
            let resolved = match resolver.resolve(args.get("path").and_then(|v| v.as_str()), true) {
                Ok(r) => r,
                Err(e) => return json!({ "success": false, "error": e.to_string() }),
            };
            let sheets: Vec<XlsxSheetSpec> = match args.get("sheets") {
                Some(v) => match serde_json::from_value(v.clone()) {
                    Ok(s) => s,
                    Err(e) => {
                        return json!({ "success": false, "error": format!("Invalid sheets spec: {e}") });
                    }
                },
                None => return json!({ "success": false, "error": "sheets is required" }),
            };
            let target_str = resolved.path.display().to_string();
            if !confirm_fs_write(
                ctx.gates.as_ref().map(|g| g.action.as_ref()),
                "Create Excel workbook (.xlsx)",
                &target_str,
                vec![("Sheets".into(), sheets.len().to_string())],
                DestructiveActionType::HostFileWrite,
            )
            .await
            {
                return json!({ "success": false, "error": "User declined doc_create_xlsx." });
            }
            match create_xlsx_bytes(&sheets) {
                Ok(bytes) => match ensure_parent_and_write(&resolved.path, &bytes) {
                    Ok(()) => json!({
                        "success": true,
                        "path": target_str,
                        "sheets": sheets.len(),
                        "bytes": bytes.len(),
                    }),
                    Err(e) => json!({ "success": false, "error": e }),
                },
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

// --- 3. doc_create_docx ---

#[derive(Default)]
pub struct DocCreateDocxTool {
    pub(crate) slot: FsResolverSlot,
}

impl Tool for DocCreateDocxTool {
    fn id(&self) -> &'static str {
        "doc_create_docx"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Create a formatted Microsoft Word (.docx) document from title/sections/tables, OR fill {{placeholder}} keys inside an existing company .docx template_path while preserving styles and branding.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Output .docx path" },
                    "template_path": { "type": "string", "description": "Optional existing .docx template path to fill" },
                    "replacements": { "type": "object", "description": "Key-value map of {{key}} placeholders to replace when template_path is set" },
                    "title": { "type": "string" },
                    "subtitle": { "type": "string" },
                    "sections": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "heading": { "type": "string" },
                                "paragraphs": { "type": "array", "items": { "type": "string" } },
                                "bullets": { "type": "array", "items": { "type": "string" } },
                                "table": { "type": "array", "items": { "type": "array", "items": { "type": "string" } } }
                            }
                        }
                    }
                },
                "required": ["path"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let resolver = self.slot.resolver(ctx);
            let resolved = match resolver.resolve(args.get("path").and_then(|v| v.as_str()), true) {
                Ok(r) => r,
                Err(e) => return json!({ "success": false, "error": e.to_string() }),
            };
            let target_str = resolved.path.display().to_string();

            if let Some(tpl_arg) = args
                .get("template_path")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let tpl_resolved = match resolver.resolve(Some(tpl_arg), false) {
                    Ok(r) => r,
                    Err(e) => return json!({ "success": false, "error": e.to_string() }),
                };
                let Ok(tpl_bytes) = fs::read(&tpl_resolved.path) else {
                    return json!({ "success": false, "error": format!("Failed to read template {}", tpl_resolved.path.display()) });
                };
                let replacements: Vec<(String, String)> = args
                    .get("replacements")
                    .and_then(|v| v.as_object())
                    .map(|obj| {
                        obj.iter()
                            .map(|(k, v)| {
                                let s = v
                                    .as_str()
                                    .map(str::to_string)
                                    .unwrap_or_else(|| v.to_string());
                                (k.clone(), s)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if !confirm_fs_write(
                    ctx.gates.as_ref().map(|g| g.action.as_ref()),
                    "Fill Word template (.docx)",
                    &target_str,
                    vec![
                        ("Template".into(), tpl_resolved.path.display().to_string()),
                        ("Fields".into(), replacements.len().to_string()),
                    ],
                    DestructiveActionType::HostFileWrite,
                )
                .await
                {
                    return json!({ "success": false, "error": "User declined doc_create_docx." });
                }
                return match fill_docx_template_bytes(&tpl_bytes, &replacements) {
                    Ok((bytes, replaced)) => match ensure_parent_and_write(&resolved.path, &bytes) {
                        Ok(()) => json!({
                            "success": true,
                            "path": target_str,
                            "mode": "template_fill",
                            "replacements_applied": replaced,
                            "bytes": bytes.len(),
                        }),
                        Err(e) => json!({ "success": false, "error": e }),
                    },
                    Err(e) => json!({ "success": false, "error": e }),
                };
            }

            let sections = match parse_sections(&args) {
                Ok(s) => s,
                Err(e) => return json!({ "success": false, "error": e }),
            };
            let spec = DocxSpec {
                title: args.get("title").and_then(|v| v.as_str()).map(str::to_string),
                subtitle: args
                    .get("subtitle")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                sections,
            };
            if !confirm_fs_write(
                ctx.gates.as_ref().map(|g| g.action.as_ref()),
                "Create Word document (.docx)",
                &target_str,
                vec![("Sections".into(), spec.sections.len().to_string())],
                DestructiveActionType::HostFileWrite,
            )
            .await
            {
                return json!({ "success": false, "error": "User declined doc_create_docx." });
            }
            match create_docx_bytes(&spec) {
                Ok(bytes) => match ensure_parent_and_write(&resolved.path, &bytes) {
                    Ok(()) => json!({
                        "success": true,
                        "path": target_str,
                        "mode": "create",
                        "bytes": bytes.len(),
                    }),
                    Err(e) => json!({ "success": false, "error": e }),
                },
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

// --- 4. doc_pdf ---

#[derive(Default)]
pub struct DocPdfTool {
    pub(crate) slot: FsResolverSlot,
}

impl Tool for DocPdfTool {
    fn id(&self) -> &'static str {
        "doc_pdf"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Adobe PDF operations: 'create' a multi-page PDF from title/sections/tables, 'inspect_forms' to list AcroForm fields, 'fill_form' to populate PDF form fields, or 'merge' multiple PDFs into one.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["create", "inspect_forms", "fill_form", "merge"] },
                    "path": { "type": "string", "description": "Output PDF path (or input PDF path for inspect_forms)" },
                    "source_path": { "type": "string", "description": "Source fillable PDF path for fill_form" },
                    "fields": { "type": "object", "description": "Key-value map of AcroForm field names -> values for fill_form" },
                    "inputs": { "type": "array", "items": { "type": "string" }, "description": "Ordered input PDF paths for merge" },
                    "title": { "type": "string" },
                    "sections": { "type": "array", "description": "Document sections for create" }
                },
                "required": ["action", "path"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let action = args
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let resolver = self.slot.resolver(ctx);

            match action.as_str() {
                "inspect_forms" => {
                    let resolved =
                        match resolver.resolve(args.get("path").and_then(|v| v.as_str()), false) {
                            Ok(r) => r,
                            Err(e) => return json!({ "success": false, "error": e.to_string() }),
                        };
                    let Ok(bytes) = fs::read(&resolved.path) else {
                        return json!({ "success": false, "error": "Failed to read PDF." });
                    };
                    match inspect_pdf_forms_bytes(&bytes) {
                        Ok(fields) => json!({
                            "success": true,
                            "path": resolved.path.display().to_string(),
                            "field_count": fields.len(),
                            "fields": fields,
                        }),
                        Err(e) => json!({ "success": false, "error": e }),
                    }
                }
                "create" => {
                    let resolved =
                        match resolver.resolve(args.get("path").and_then(|v| v.as_str()), true) {
                            Ok(r) => r,
                            Err(e) => return json!({ "success": false, "error": e.to_string() }),
                        };
                    let sections = match parse_sections(&args) {
                        Ok(s) => s,
                        Err(e) => return json!({ "success": false, "error": e }),
                    };
                    let spec = PdfCreateSpec {
                        title: args.get("title").and_then(|v| v.as_str()).map(str::to_string),
                        sections,
                    };
                    let target_str = resolved.path.display().to_string();
                    if !confirm_fs_write(
                        ctx.gates.as_ref().map(|g| g.action.as_ref()),
                        "Create PDF document (.pdf)",
                        &target_str,
                        vec![("Sections".into(), spec.sections.len().to_string())],
                        DestructiveActionType::HostFileWrite,
                    )
                    .await
                    {
                        return json!({ "success": false, "error": "User declined doc_pdf create." });
                    }
                    match create_pdf_bytes(&spec) {
                        Ok(bytes) => match ensure_parent_and_write(&resolved.path, &bytes) {
                            Ok(()) => json!({
                                "success": true,
                                "action": "create",
                                "path": target_str,
                                "bytes": bytes.len(),
                            }),
                            Err(e) => json!({ "success": false, "error": e }),
                        },
                        Err(e) => json!({ "success": false, "error": e }),
                    }
                }
                "fill_form" => {
                    let out_resolved =
                        match resolver.resolve(args.get("path").and_then(|v| v.as_str()), true) {
                            Ok(r) => r,
                            Err(e) => return json!({ "success": false, "error": e.to_string() }),
                        };
                    let src_arg = args
                        .get("source_path")
                        .and_then(|v| v.as_str())
                        .or_else(|| args.get("path").and_then(|v| v.as_str()));
                    let src_resolved = match resolver.resolve(src_arg, false) {
                        Ok(r) => r,
                        Err(e) => return json!({ "success": false, "error": e.to_string() }),
                    };
                    let Ok(src_bytes) = fs::read(&src_resolved.path) else {
                        return json!({ "success": false, "error": "Failed to read source PDF." });
                    };
                    let pairs: Vec<(String, String)> = args
                        .get("fields")
                        .and_then(|v| v.as_object())
                        .map(|obj| {
                            obj.iter()
                                .map(|(k, v)| {
                                    let s = v
                                        .as_str()
                                        .map(str::to_string)
                                        .unwrap_or_else(|| v.to_string());
                                    (k.clone(), s)
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let target_str = out_resolved.path.display().to_string();
                    if !confirm_fs_write(
                        ctx.gates.as_ref().map(|g| g.action.as_ref()),
                        "Fill PDF AcroForm (.pdf)",
                        &target_str,
                        vec![("Fields".into(), pairs.len().to_string())],
                        DestructiveActionType::HostFileWrite,
                    )
                    .await
                    {
                        return json!({ "success": false, "error": "User declined doc_pdf fill_form." });
                    }
                    match fill_pdf_form_bytes(&src_bytes, &pairs) {
                        Ok((bytes, filled)) => match ensure_parent_and_write(&out_resolved.path, &bytes)
                        {
                            Ok(()) => json!({
                                "success": true,
                                "action": "fill_form",
                                "path": target_str,
                                "fields_filled": filled,
                                "bytes": bytes.len(),
                            }),
                            Err(e) => json!({ "success": false, "error": e }),
                        },
                        Err(e) => json!({ "success": false, "error": e }),
                    }
                }
                "merge" => {
                    let out_resolved =
                        match resolver.resolve(args.get("path").and_then(|v| v.as_str()), true) {
                            Ok(r) => r,
                            Err(e) => return json!({ "success": false, "error": e.to_string() }),
                        };
                    let Some(input_list) = args.get("inputs").and_then(|v| v.as_array()) else {
                        return json!({ "success": false, "error": "inputs array is required for merge." });
                    };
                    let mut raw_docs: Vec<Vec<u8>> = Vec::with_capacity(input_list.len());
                    for item in input_list {
                        let Some(p) = item.as_str() else { continue };
                        let r = match resolver.resolve(Some(p), false) {
                            Ok(r) => r,
                            Err(e) => return json!({ "success": false, "error": e.to_string() }),
                        };
                        match fs::read(&r.path) {
                            Ok(b) => raw_docs.push(b),
                            Err(e) => {
                                return json!({ "success": false, "error": format!("Failed to read {}: {e}", r.path.display()) });
                            }
                        }
                    }
                    let target_str = out_resolved.path.display().to_string();
                    if !confirm_fs_write(
                        ctx.gates.as_ref().map(|g| g.action.as_ref()),
                        "Merge PDF documents",
                        &target_str,
                        vec![("Inputs".into(), raw_docs.len().to_string())],
                        DestructiveActionType::HostFileWrite,
                    )
                    .await
                    {
                        return json!({ "success": false, "error": "User declined doc_pdf merge." });
                    }
                    let slices: Vec<&[u8]> = raw_docs.iter().map(Vec::as_slice).collect();
                    match merge_pdfs_bytes(&slices) {
                        Ok((bytes, pages)) => match ensure_parent_and_write(&out_resolved.path, &bytes)
                        {
                            Ok(()) => json!({
                                "success": true,
                                "action": "merge",
                                "path": target_str,
                                "merged_files": raw_docs.len(),
                                "total_pages": pages,
                                "bytes": bytes.len(),
                            }),
                            Err(e) => json!({ "success": false, "error": e }),
                        },
                        Err(e) => json!({ "success": false, "error": e }),
                    }
                }
                _ => json!({ "success": false, "error": format!("Unknown doc_pdf action '{action}'. Expected create, inspect_forms, fill_form, or merge.") }),
            }
        })
    }
}

pub fn document_tools() -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(DocInspectTool::default()),
        Arc::new(DocCreateXlsxTool::default()),
        Arc::new(DocCreateDocxTool::default()),
        Arc::new(DocPdfTool::default()),
    ]
}

pub(crate) fn reroot_document_tool(id: &str, slot: &FsResolverSlot) -> Option<Arc<dyn Tool>> {
    match id {
        "doc_inspect" => Some(Arc::new(DocInspectTool { slot: slot.clone() })),
        "doc_create_xlsx" => Some(Arc::new(DocCreateXlsxTool { slot: slot.clone() })),
        "doc_create_docx" => Some(Arc::new(DocCreateDocxTool { slot: slot.clone() })),
        "doc_pdf" => Some(Arc::new(DocPdfTool { slot: slot.clone() })),
        _ => None,
    }
}
