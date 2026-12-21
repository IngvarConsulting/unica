//! Between statements the upstream parser treats both extension blocks as
//! opaque. A replaced If header can therefore leave a shared EndIf unmatched.
use super::{byte_range, ExtensionAnnotationKind, ParsedModule, SyntaxNode};
use bsl_syntax::SyntaxKind::{self, PRE_DELETE, PRE_END_DELETE, PRE_END_INSERT, PRE_INSERT};
use std::ops::Range;

fn blank(bytes: &mut [u8], range: Range<usize>) {
    for byte in &mut bytes[range] {
        if !matches!(*byte, b'\r' | b'\n') {
            *byte = b' ';
        }
    }
}

fn standalone(text: &str, token: &Range<usize>) -> bool {
    let before = text[..token.start].rsplit('\n').next().unwrap_or_default();
    let after = text[token.end..]
        .split('\n')
        .next()
        .unwrap_or_default()
        .trim_start();
    before.trim().is_empty() && (after.is_empty() || after.starts_with("//"))
}

pub(super) fn recover(text: &str, root: &SyntaxNode) -> Option<bsl_syntax::Parse<SyntaxNode>> {
    let mut markers = root
        .descendants_with_tokens()
        .filter_map(|el| {
            let t = el.into_token()?;
            matches!(
                t.kind(),
                PRE_DELETE | PRE_INSERT | PRE_END_DELETE | PRE_END_INSERT
            )
            .then(|| (t.kind(), byte_range(t.text_range())))
        })
        .peekable();
    markers.peek()?;
    let methods = ParsedModule::method_facts(text, root);
    let mut original = text.as_bytes().to_vec();
    let mut edited = original.clone();
    let mut changed = false;
    for method in &methods {
        let mut annotations = method.annotations.iter().filter_map(|a| a.extension_kind);
        if annotations.next() != Some(ExtensionAnnotationKind::ChangeAndValidate)
            || annotations.next().is_some()
        {
            continue;
        }
        let start = method.direct_declaration_end?;
        let end = method.direct_closing_start?;
        let mut open: Option<(SyntaxKind, usize)> = None;
        while let Some((kind, token)) = markers.next_if(|(_, r)| r.start < end) {
            if token.start < start {
                continue;
            }
            if !standalone(text, &token) {
                return None;
            }
            // A byte of padding per byte of source keeps every surviving
            // token at its original offset, including after non-ASCII lines.
            blank(&mut original, token.clone());
            blank(&mut edited, token.clone());
            match (open.take(), kind) {
                (None, PRE_INSERT | PRE_DELETE) => open = Some((kind, token.end)),
                (Some((PRE_INSERT, from)), PRE_END_INSERT) => {
                    blank(&mut original, from..token.start)
                }
                (Some((PRE_DELETE, from)), PRE_END_DELETE) => blank(&mut edited, from..token.start),
                _ => return None,
            }
            changed = true;
        }
        if open.is_some() {
            return None;
        }
    }
    if !changed {
        return None;
    }
    // Only use the projections when both preserve every declaration,
    // annotation and closing keyword. Shared errors have the same byte range.
    let check = |bytes: &[u8]| {
        let source = std::str::from_utf8(bytes).ok()?;
        let parsed = bsl_parser::parse(source);
        (ParsedModule::method_facts(source, &parsed.syntax_node()) == methods).then_some(parsed)
    };
    let mut errors = check(&original)?.errors().to_vec();
    let effective = check(&edited)?;
    if errors.is_empty() {
        return Some(effective);
    }
    errors.extend_from_slice(effective.errors());
    errors.sort_by(|a, b| {
        (a.range().start(), a.range().end(), a.message()).cmp(&(
            b.range().start(),
            b.range().end(),
            b.message(),
        ))
    });
    errors.dedup();
    Some(bsl_syntax::Parse::from_parts(
        effective.green().clone(),
        errors,
        effective.heap_bytes(),
    ))
}
