//! LSP diagnostics (`textDocument/publishDiagnostics` & `textDocument/diagnostic`).

use crate::document::DocumentStore;
use crate::features::span_to_location;
use crate::position::{PositionEncoding, text_range_to_lsp};
use lsp_types::{
    Diagnostic, DiagnosticRelatedInformation, DiagnosticSeverity, DiagnosticTag, NumberOrString,
};
use ristretto_compiler::{Analysis, Diagnostic as CompilerDiagnostic, FileId, Severity};

/// Convert all compiler diagnostics for `file` into LSP [`Diagnostic`] objects.
#[must_use]
pub fn file_diagnostics(
    analysis: &Analysis,
    docs: &DocumentStore,
    file: FileId,
    encoding: PositionEncoding,
) -> Vec<Diagnostic> {
    let Some(sf) = analysis.file(file) else {
        return Vec::new();
    };
    analysis
        .diagnostics(file)
        .into_iter()
        .map(|diag| convert_diagnostic(analysis, docs, sf, diag, encoding))
        .collect()
}

pub(crate) fn convert_diagnostic(
    analysis: &Analysis,
    docs: &DocumentStore,
    sf: &ristretto_compiler::SourceFile,
    diag: &CompilerDiagnostic,
    encoding: PositionEncoding,
) -> Diagnostic {
    let range = text_range_to_lsp(sf, diag.span.range, encoding);
    let severity = match diag.severity {
        Severity::Error => DiagnosticSeverity::ERROR,
        Severity::Warning => DiagnosticSeverity::WARNING,
        Severity::Note => DiagnosticSeverity::INFORMATION,
    };

    let mut message = diag.annotated_message().into_owned();
    for detail in &diag.details {
        if !detail.is_empty() {
            message.push('\n');
            message.push_str(detail);
        }
    }
    for note in &diag.notes {
        message.push_str("\nnote: ");
        message.push_str(note);
    }
    if let Some(help) = &diag.help {
        message.push_str("\nhelp: ");
        message.push_str(help);
    }

    let related: Vec<DiagnosticRelatedInformation> = diag
        .labels
        .iter()
        .filter(|l| !l.primary && !l.span.file.is_synthetic())
        .filter_map(|l| {
            let location = span_to_location(analysis, docs, l.span, encoding)?;
            Some(DiagnosticRelatedInformation {
                location,
                message: l.message.clone(),
            })
        })
        .collect();

    let mut tags = Vec::new();
    if diag.lint == Some("deprecation") || diag.lint == Some("removal") {
        tags.push(DiagnosticTag::DEPRECATED);
    }
    if diag.lint == Some("unused") {
        tags.push(DiagnosticTag::UNNECESSARY);
    }

    Diagnostic {
        range,
        severity: Some(severity),
        code: Some(NumberOrString::String(diag.code.0.to_string())),
        code_description: None,
        source: Some("ristretto".to_string()),
        message,
        related_information: (!related.is_empty()).then_some(related),
        tags: (!tags.is_empty()).then_some(tags),
        data: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_compiler::diagnostic::{DiagnosticCode, Severity};
    use ristretto_compiler::{ClassPathIndex, CompilerOptions, Span, TextRange, Workspace};
    use std::sync::Arc;

    #[test]
    fn convert_diagnostic_handles_note_details_notes_and_help() {
        let mut ws = Workspace::with_classpath(
            CompilerOptions::default(),
            Arc::new(ClassPathIndex::empty()),
        );
        ws.set_file("/D.java", "class D {}\n");
        let analysis = ws.analysis();
        let fid = analysis
            .file_id(std::path::Path::new("/D.java"))
            .expect("fid");
        let sf = analysis.file(fid).expect("sf");
        let docs = DocumentStore::new();
        let mut diag = CompilerDiagnostic::error(
            DiagnosticCode("NOTE01"),
            Span::new(fid, TextRange::new(0, 5)),
            "informational message",
        );
        diag.severity = Severity::Note;
        diag.details.push("extra detail".to_string());
        diag.notes.push("a note".to_string());
        diag.help = Some("try this".to_string());

        let converted = convert_diagnostic(&analysis, &docs, sf, &diag, PositionEncoding::Utf16);
        assert_eq!(converted.severity, Some(DiagnosticSeverity::INFORMATION));
        assert!(converted.message.contains("extra detail"));
        assert!(converted.message.contains("note: a note"));
        assert!(converted.message.contains("help: try this"));
    }
}
