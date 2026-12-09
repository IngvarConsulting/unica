use std::ops::Range;

use unica_bsl::outline::{editor_symbols, EditorSymbol, EditorSymbolKind};
use unica_lsp_contract::host::LspCallContext;
use unica_lsp_contract::protocol::{V5DocumentSymbol, V5LspOutcome, V5LspPosition, V5LspRange};

use crate::position::LineIndex;

pub(crate) fn answer(text: &str, context: &LspCallContext) -> V5LspOutcome {
    let lines = LineIndex::new(text);
    let mut symbols = Vec::new();
    for symbol in editor_symbols(text) {
        if context.is_cancelled() {
            return V5LspOutcome::Cancelled {};
        }
        if symbol.kind == EditorSymbolKind::Region || !symbol.name.is_empty() {
            symbols.push(document_symbol(text, &lines, symbol));
        }
    }
    V5LspOutcome::DocumentSymbols { symbols }
}

fn document_symbol(text: &str, lines: &LineIndex, symbol: EditorSymbol) -> V5DocumentSymbol {
    let position = |offset| {
        let pos = lines.position(text, offset);
        V5LspPosition {
            line: pos.line,
            character: pos.character,
        }
    };
    let range = |span: Range<usize>| V5LspRange {
        start: position(span.start),
        end: position(span.end),
    };
    let mut children: Vec<_> = symbol
        .parameters
        .into_iter()
        .map(|parameter| {
            let selection_range = range(parameter.range);
            V5DocumentSymbol {
                name: parameter.name,
                kind: 13, // Variable
                detail: None,
                range: range(parameter.declaration_range),
                selection_range,
                children: Vec::new(),
            }
        })
        .collect();
    children.extend(
        symbol
            .children
            .into_iter()
            .filter(|child| child.kind == EditorSymbolKind::Region || !child.name.is_empty())
            .map(|child| document_symbol(text, lines, child)),
    );
    V5DocumentSymbol {
        name: if symbol.name.is_empty() {
            text[symbol.selection_range.clone()].trim().to_owned()
        } else {
            symbol.name
        },
        kind: match symbol.kind {
            EditorSymbolKind::Region => 3,    // Namespace
            EditorSymbolKind::Procedure => 6, // Method
            EditorSymbolKind::Function => 12, // Function
        },
        detail: symbol.is_export.then(|| "Экспорт".to_owned()),
        range: range(symbol.declaration_range),
        selection_range: range(symbol.selection_range),
        children,
    }
}
