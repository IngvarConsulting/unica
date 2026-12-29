use crate::model::{DiagnosticItem, DiagnosticResult, DiagnosticResultState, DiagnosticSeverity};

/// Verdict for a BSL check before its findings are paginated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BslCheckVerdict {
    Incomplete,
    Passed,
    Failed,
}

pub fn has_complete_check_evidence(result: &DiagnosticResult) -> bool {
    result.ok
        && result.state == DiagnosticResultState::Completed
        && result.complete
        && result.truncated == Some(false)
        && result.items_total == Some(result.items.len())
        && result.items_returned == Some(result.items.len())
}

pub fn bsl_check_verdict(
    result: &DiagnosticResult,
    structure: &[DiagnosticItem],
) -> BslCheckVerdict {
    if !has_complete_check_evidence(result) {
        return BslCheckVerdict::Incomplete;
    }
    if result.items.iter().chain(structure).any(|item| {
        matches!(
            item,
            DiagnosticItem::Diagnostic {
                severity: DiagnosticSeverity::Error,
                ..
            } | DiagnosticItem::ResourceFailure { .. }
        )
    }) {
        BslCheckVerdict::Failed
    } else {
        BslCheckVerdict::Passed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DiagnosticAction, DiagnosticFocus, DiagnosticSelection};
    use unica_address::source_target::TargetKind;
    use unica_source_contract::location::SourceLocation;

    fn completed(items: Vec<DiagnosticItem>) -> DiagnosticResult {
        DiagnosticResult {
            ok: true,
            state: DiagnosticResultState::Completed,
            action: DiagnosticAction::Analyze,
            selection: DiagnosticSelection {
                source_set: "main".into(),
                metadata_path: None,
                target_kind: Some(TargetKind::Module),
                providers: vec!["bsl-language-server"],
                filter: None,
                limit: None,
            },
            complete: true,
            providers: Vec::new(),
            items_total: Some(items.len()),
            items_returned: Some(items.len()),
            truncated: Some(false),
            items,
        }
    }

    fn finding(severity: DiagnosticSeverity) -> DiagnosticItem {
        DiagnosticItem::Diagnostic {
            provider: "bsl-language-server",
            location: SourceLocation::Addressed {
                source_set: "main".into(),
                metadata_path: None,
                target_kind: TargetKind::Module,
            },
            location_reason: None,
            focus: DiagnosticFocus::Target,
            code: "test".into(),
            severity,
            message: "finding".into(),
            tags: Vec::new(),
        }
    }

    #[test]
    fn structural_error_fails_a_check_with_only_analyzer_warnings() {
        let result = completed(vec![finding(DiagnosticSeverity::Warning)]);
        assert_eq!(bsl_check_verdict(&result, &[]), BslCheckVerdict::Passed);
        assert_eq!(
            bsl_check_verdict(&result, &[finding(DiagnosticSeverity::Error)]),
            BslCheckVerdict::Failed,
        );
    }

    /// rule: INV.WIRE.CHECK-DIAGNOSTIC-PAGES
    #[test]
    fn partial_or_truncated_analysis_cannot_establish_a_failed_verdict() {
        let mut result = completed(vec![finding(DiagnosticSeverity::Error)]);
        result.state = DiagnosticResultState::Partial;
        assert_eq!(bsl_check_verdict(&result, &[]), BslCheckVerdict::Incomplete);
        result.state = DiagnosticResultState::Completed;
        result.truncated = Some(true);
        assert_eq!(bsl_check_verdict(&result, &[]), BslCheckVerdict::Incomplete);
    }
}
