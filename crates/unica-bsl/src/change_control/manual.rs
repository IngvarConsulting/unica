//! Relate a difference in the controlled projection to the author's source.
use super::*;

/// A broken source remains editable. Report physical source positions
/// before asking the structural reader for method names.
pub fn problems(text: &str) -> Vec<Value> {
    let point = |at: usize| {
        let prefix = &text[..at];
        json!({"line":prefix.matches('\n').count(),"character":prefix.rsplit('\n').next().unwrap_or_default().encode_utf16().count()})
    };
    let mut result = Vec::new();
    let mut open = None;
    for (line, raw) in text.lines().enumerate() {
        let Some((role, start)) = marker(raw) else {
            continue;
        };
        let range = || json!({"start":{"line":line,"character":raw[..raw.len()-raw.trim_start().len()].encode_utf16().count()},"end":{"line":line,"character":raw.encode_utf16().count()}});
        match (&open,start) {
            (None,true)=>open=Some((role,range())),
            (Some((prior,_)),false) if *prior==role=>open=None,
            _=>result.push(json!({"kind":"problem","sourceAt":null,"range":range(),"code":"markup","message":"Нарушен порядок директив вставки или удаления"})),
        }
    }
    if let Some((_, range)) = open {
        result.push(json!({"kind":"problem","sourceAt":null,"range":range,"code":"markup","message":"Не закрыта директива вставки или удаления"}));
    }
    let parsed = unica_bsl_parser::parse_controlled(text);
    for method in parsed.methods() {
        let mut hooks = method
            .annotations
            .iter()
            .filter(|a| a.extension_kind.is_some());
        if let Some(control) = hooks
            .clone()
            .find(|a| a.extension_kind == Some(ExtensionAnnotationKind::ChangeAndValidate))
        {
            if hooks.nth(1).is_some() {
                result.push(json!({"kind":"problem","sourceAt":null,"range":{"start":point(control.range.start),"end":point(control.range.end)},"code":"binding","message":"У метода указано несколько аннотаций расширения"}));
            }
        }
    }
    for err in parsed.errors() {
        result.push(json!({"kind":"problem","sourceAt":null,"range":{"start":point(err.range.start),"end":point(err.range.end)},"code":"syntax","message":err.message}));
    }
    result
}

pub(super) struct ControlledRegion {
    pub original: Range<usize>,
    pub raw: usize,
    pub edited: Option<usize>,
}

impl ControlledRegion {
    fn part(&self, change: &Range<usize>) -> Option<Value> {
        let from = change.start.max(self.original.start);
        let to = change.end.min(self.original.end);
        if from > to || (from == to && !change.is_empty()) {
            return None;
        }
        let project = |start: usize| {
            let a = start + (from - self.original.start);
            span(a..a + (to - from))
        };
        Some(json!({
            "role": if self.edited.is_some() {"shared"} else {"delete"},
            "range":project(self.raw),
            "editedRange":self.edited.map(project)
        }))
    }
}

// A change can slide over identical neighbours. The visible
// diff still has a position, but using it could select the wrong raw block.
fn ambiguous(lines: &[&str], r: &Range<usize>) -> bool {
    let changed = &lines[r.clone()];
    (r.start > 0 && changed.contains(&lines[r.start - 1]))
        || (r.end < lines.len() && changed.contains(&lines[r.end]))
}

impl Comparison {
    pub fn differences(&self, source_at: &str) -> Vec<Value> {
        let base = self.props["current"].as_str().expect("base body");
        let raw = lines(base);
        let old: Vec<_> = self.source.old.lines().collect();
        let new: Vec<_> = base.lines().collect();
        edits(&self.source.old, base)
            .into_iter()
            .map(|h| {
                let parts: Vec<_> = self
                    .source
                    .controlled
                    .iter()
                    .filter_map(|p| p.part(&h.old))
                    .collect();
                let fixable =
                    parts.len() == 1 && !ambiguous(&old, &h.old) && !ambiguous(&new, &h.new);
                json!({"kind":"difference","sourceAt":source_at,"parts":parts,
                "targetRange":span(self.target_line+h.new.start..self.target_line+h.new.end),
                "text":raw[h.new].concat(),"fixable":fixable})
            })
            .collect()
    }

    /// Rendering a draft must never merge changes from the current base.
    pub fn edit(self, module: &str, input: &str) -> Result<Value> {
        let prepared = self
            .render_body(module, input, None)
            .map_err(|_| "Невозможно однозначно перенести правку в исходный текст")?;
        let p = &self.props;
        Ok(
            json!({"sourceAt":p["sourceAt"],"targetAt":p["targetAt"],"sourceRev":p["sourceRev"],
            "targetRev":p["targetRev"],"bodyRange":p["bodyRange"],"body":prepared.body,"edited":prepared.text}),
        )
    }
}

pub fn validate_module(
    text: &str,
) -> std::result::Result<(), unica_source_contract::proposal::ApplyPlanError> {
    crate::text::validate_control_text(
        text,
        0,
        text,
        if text.contains("\r\n") { "\r\n" } else { "\n" },
    )
}
