//! A Body keeps its text even when the same source has no proven structure.
use super::*;
use crate::application::v13::source_text::MAX_SOURCE_TEXT_BYTES;
use unica_bindings::projection::ModuleProjectionError;
use unica_bootstrap::DEFAULT_RESPONSE_BUDGET;
use unica_bsl::text::{line_end, safe_line_start};

impl LogicalViewReadAuthority<'_> {
    pub(super) fn body_syntax_observation(
        &self,
        module: &QualifiedAddress,
        text: ModuleText,
        full: Option<ModuleText>,
    ) -> Result<ModuleTextObservation, ViewError> {
        self.read_checkpoint()?;
        let mut diagnostics = Vec::new();
        let mut limits = Vec::new();
        match full.as_ref().unwrap_or(&text) {
            ModuleText::Text { text: source, .. } => {
                let analysis = unica_bsl::text::analyze_module(source).map_err(|error| {
                    ViewError::detailed(RefusalDetail::SourceUnreadable, error)
                })?;
                let total = analysis.diagnostics.len();
                // Localize the first defect and name the full count. Parser
                // messages name token kinds, never echo an unbounded token.
                if let Some(first) = analysis.diagnostics.first() {
                    let mut diagnostic = serde_json::to_value(first).map_err(|error| {
                        ViewError::detailed(RefusalDetail::SourceUnreadable, error.to_string())
                    })?;
                    diagnostic["severity"] = json!("error");
                    diagnostic["at"] = json!(format!("{module}.Body"));
                    diagnostic["totalSyntaxErrors"] = json!(total);
                    diagnostic["shown"] = json!(1);
                    diagnostics.push(diagnostic);
                }
            }
            ModuleText::TooLarge { bytes, .. } => limits.push(format!(
                "syntax of the complete BSL module was not checked: {bytes} bytes exceeds the bounded syntax input; the selected text remains readable"
            )),
        }
        self.read_checkpoint()?;
        Ok(ModuleTextObservation {
            text,
            diagnostics,
            limits,
        })
    }

    pub(super) fn module_projection_failure(
        &self,
        module: &QualifiedAddress,
        source: Option<&str>,
        error: ModuleProjectionError,
    ) -> ViewError {
        if let Err(error) = self.read_checkpoint() {
            return error;
        }
        let ModuleProjectionError::Syntax { first, total } = error else {
            return ViewError::new(RefusalCode::ProviderUnavailable, error.to_string());
        };
        let mut message = format!(
            "BSL structure is unavailable: {} at line {}, column {}",
            first.message, first.start_line, first.start_column
        );
        if total > 1 {
            message.push_str(&format!("; {total} syntax errors in all"));
        }
        let mut error = ViewError::detailed(RefusalDetail::SourceUnreadable, message);
        let mut at = format!("{module}.Body");
        if let Some(source) = source.filter(|source| source.len() > DEFAULT_RESPONSE_BUDGET) {
            // A diagnostic at EOF after a final newline points past the last
            // readable Body line. Keep the continuation on a physical line.
            let after_last_line = first.start_byte == source.len() && source.ends_with('\n');
            let offset = first.start_byte - usize::from(after_last_line);
            if line_end(source, offset) - safe_line_start(source, offset) >= MAX_SOURCE_TEXT_BYTES {
                return error;
            }
            let line = first.start_line - usize::from(after_last_line);
            at.push_str(&format!("#L{line}"));
        }
        error.set_next(json!({
            "tool": "unica.view",
            "args": {"at": at},
            "reason": "Read the source at the syntax error before restoring a confirmed working state"
        }));
        error
    }
}
