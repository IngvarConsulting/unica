//! One &ChangeAndValidate method. All public ranges are half-open UTF-16
//! coordinates; internal edits use whole lines including their terminator.
use crate::text::canonicalize_eol;
use serde_json::{json, Value};
use std::ops::Range;
use unica_bsl_parser::{parse, ExtensionAnnotationKind, MethodSyntax};

type Result<T> = std::result::Result<T, &'static str>;

fn span(lines: Range<usize>) -> Value {
    json!({"start":{"line":lines.start,"character":0},"end":{"line":lines.end,"character":0}})
}

fn method(text: &str, name: &str) -> Result<MethodSyntax> {
    let parsed = parse(text);
    let mut hits = parsed.methods().into_iter().filter(|m| {
        m.name
            .as_ref()
            .is_some_and(|n| n.to_lowercase() == name.to_lowercase())
    });
    let found = hits.next().ok_or("method not found")?;
    if hits.next().is_some() {
        return Err("ambiguous method");
    }
    Ok(found)
}

fn bounds(text: &str, m: &MethodSyntax) -> Result<Range<usize>> {
    let head = m.declaration_end.ok_or("missing declaration")?;
    let end = m
        .closing_keyword
        .as_ref()
        .ok_or("missing closing keyword")?
        .start;
    let middle = text.get(head..end).ok_or("invalid method bounds")?;
    let (tail, _) = middle.split_once('\n').ok_or("no separate body lines")?;
    if !tail.trim().is_empty() && !tail.trim_start().starts_with("//") {
        return Err("statement on declaration line");
    }
    let closing = middle.rsplit('\n').next().unwrap_or_default();
    if !closing.trim().is_empty() {
        return Err("statement on closing line");
    }
    Ok(head + tail.len() + 1..end - closing.len())
}

mod manual;
use manual::ControlledRegion;
pub use manual::{problems, validate_module};

#[derive(Default)]
struct Layers {
    old: String,
    edited: String,
    regions: Vec<Value>,
    controlled: Vec<ControlledRegion>,
    // Coordinates in old, edited and raw extension text are never inferred
    // from equal-looking lines in the two reconstructed documents.
    blocks: Vec<(Edit, Range<usize>)>,
}

#[derive(Clone, Copy, PartialEq)]
enum Role {
    Shared,
    Insert,
    Delete,
}

fn marker(line: &str) -> Option<(Role, bool)> {
    let value = line.split("//").next()?.trim().to_lowercase();
    Some(match value.as_str() {
        "#вставка" | "#insert" => (Role::Insert, true),
        "#удаление" | "#delete" => (Role::Delete, true),
        "#конецвставки" | "#endinsert" => (Role::Insert, false),
        "#конецудаления" | "#enddelete" => (Role::Delete, false),
        _ => return None,
    })
}

fn layers(body: &str, start: usize) -> Result<Layers> {
    let mut out = Layers::default();
    let mut role = Role::Shared;
    let mut original = 0;
    let mut edited = 0;
    let mut first = 0;
    for (line, entry) in body
        .split_inclusive('\n')
        .map(Some)
        .chain([None])
        .enumerate()
    {
        let change = entry.and_then(marker);
        if change.is_some() || entry.is_none() {
            let count = line - first;
            if role != Role::Insert {
                out.controlled.push(ControlledRegion {
                    original: original - count..original,
                    raw: start + first,
                    edited: (role == Role::Shared).then(|| edited - count),
                });
            }
            if count > 0 || role != Role::Shared {
                let a = (role != Role::Insert).then(|| span(original - count..original));
                let b = (role != Role::Delete).then(|| span(edited - count..edited));
                let label = match role {
                    Role::Shared => "shared",
                    Role::Insert => "insert",
                    Role::Delete => "delete",
                };
                if role != Role::Shared {
                    let h = Edit {
                        old: if role == Role::Insert {
                            original..original
                        } else {
                            original - count..original
                        },
                        new: if role == Role::Delete {
                            edited..edited
                        } else {
                            edited - count..edited
                        },
                    };
                    let raw = first - 1..line + 1;
                    if let Some((prev, region)) = out.blocks.last_mut().filter(|(prev, r)| {
                        // Pair a deletion with its replacement only. Adjacent
                        // insertions retain independent author wrappers.
                        r.end == raw.start
                            && role == Role::Insert
                            && prev.new.is_empty()
                            && !prev.old.is_empty()
                    }) {
                        prev.old.end = original;
                        prev.new.end = edited;
                        region.end = raw.end;
                    } else {
                        out.blocks.push((h, raw));
                    }
                }
                out.regions.push(json!({"role":label,"range":span(start+first..start+line),"originalRange":a,"editedRange":b}));
            }
            if let Some((kind, open)) = change {
                role = match (role, open) {
                    (Role::Shared, true) => kind,
                    (current, false) if current == kind => Role::Shared,
                    _ => return Err("unpaired or nested control directives"),
                };
                first = line + 1;
            }
        } else if let Some(s) = entry {
            if role != Role::Insert {
                out.old.push_str(s);
                original += 1;
            }
            if role != Role::Delete {
                out.edited.push_str(s);
                edited += 1;
            }
        }
    }
    if role != Role::Shared {
        return Err("unclosed control directive");
    }
    Ok(out)
}

#[derive(Debug, Clone)]
struct Edit {
    old: Range<usize>,
    new: Range<usize>,
}

fn edits(a: &str, b: &str) -> Vec<Edit> {
    fn range(h: diffy::HunkRange) -> Range<usize> {
        let start = if h.is_empty() {
            h.start()
        } else {
            h.start() - 1
        };
        start..start + h.len()
    }
    // Preserve equal boundary lines in their actual positions. On repeated
    // statements a minimal diff can otherwise turn a replacement of the
    // first statement into an insertion and deletion of the last one.
    // Diff logical lines only. Keep the original bytes for ranges and rendering.
    let left: Vec<_> = a.lines().collect();
    let right: Vec<_> = b.lines().collect();
    let prefix = left.iter().zip(&right).take_while(|(a, b)| a == b).count();
    let suffix = left[prefix..]
        .iter()
        .rev()
        .zip(right[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let middle = |side: &[&str]| {
        let mut text = String::new();
        for line in &side[prefix..side.len() - suffix] {
            text.push_str(line);
            text.push('\n');
        }
        text
    };
    let (a, b) = (middle(&left), middle(&right));
    let shift = |r: Range<usize>| r.start + prefix..r.end + prefix;
    let mut diff = diffy::DiffOptions::new();
    diff.set_context_len(0);
    diff.create_patch(&a, &b)
        .hunks()
        .iter()
        .map(|h| Edit {
            old: shift(range(h.old_range())),
            new: shift(range(h.new_range())),
        })
        .collect()
}

fn lines(s: &str) -> Vec<&str> {
    s.split_inclusive('\n').collect()
}

// Every slice here consists of whole, terminated body lines.
fn same_lines(a: &[&str], b: &[&str]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.lines().eq(y.lines()))
}

fn intersects(a: &Range<usize>, b: &Range<usize>) -> bool {
    a.start == b.start || (a.start < b.end && b.start < a.end)
}

// Include all transitive overlaps, project each cluster back into all three
// documents. An empty side still has a definite insertion point.
fn merge_edits(
    old: &str,
    current: &str,
    edited: &str,
    ours: Vec<Edit>,
) -> (Option<String>, Vec<Value>) {
    let mut changes = edits(old, current)
        .into_iter()
        .map(|e| (e, 0usize))
        .collect::<Vec<_>>();
    changes.extend(ours.into_iter().map(|e| (e, 1)));
    changes.sort_by_key(|(e, _)| e.old.start);
    let original = lines(old);
    let sides = [lines(current), lines(edited)];
    let mut conflicts = Vec::new();
    let mut merged = String::new();
    let mut cursors = [0usize; 2];
    let mut pos = 0;
    let mut rest = changes.as_slice();
    while let Some((edit, _)) = rest.first() {
        let mut group = edit.old.clone();
        let mut lengths = [0usize; 2];
        let mut removed = [0usize; 2];
        while let Some((next, side)) = rest.first() {
            if !intersects(&group, &next.old) {
                break;
            }
            group.end = group.end.max(next.old.end);
            lengths[*side] += next.new.len();
            removed[*side] += next.old.len();
            rest = &rest[1..];
        }
        merged.push_str(&original[pos..group.start].concat());
        let ranges = [0, 1].map(|i| {
            let at = cursors[i] + (group.start - pos);
            cursors[i] = at + group.len() + lengths[i] - removed[i];
            at..cursors[i]
        });
        let a = &sides[0][ranges[0].clone()];
        let b = &sides[1][ranges[1].clone()];
        let origin = &original[group.clone()];
        if same_lines(a, b) || same_lines(b, origin) {
            merged.push_str(&a.concat());
        } else if same_lines(a, origin) {
            merged.push_str(&b.concat());
        } else {
            conflicts.push(json!({"originalRange":span(group.clone()),"currentRange":span(ranges[0].clone()),"editedRange":span(ranges[1].clone())}));
        }
        pos = group.end;
    }
    merged.push_str(&original[pos..].concat());
    (conflicts.is_empty().then_some(merged), conflicts)
}

pub struct Comparison {
    pub props: Value,
    pub range: Range<usize>,
    name: String,
    eol: &'static str,
    current: String,
    target_line: usize,
    source: Layers,
}

pub fn compare(extension: &str, name: &str, base: &str, target: &str) -> Result<Comparison> {
    let a = method(extension, name)?;
    let b = method(base, target)?;
    let annotations = a
        .annotations
        .iter()
        .filter(|item| item.extension_kind.is_some())
        .collect::<Vec<_>>();
    if !matches!(annotations.as_slice(),[item] if item.extension_kind==Some(ExtensionAnnotationKind::ChangeAndValidate)
        && item.target_range.as_ref().and_then(|r|extension.get(r.clone())).is_some_and(|s|s.to_lowercase()==target.to_lowercase()))
    {
        return Err("expected one verified ChangeAndValidate annotation");
    }
    if a.kind != b.kind
        || a.async_start.is_some() != b.async_start.is_some()
        || a.parameters.is_err()
        || a.parameters != b.parameters
    {
        return Err("incompatible method signature");
    }
    let range = bounds(extension, &a)?;
    let line = extension[..range.start].matches('\n').count();
    let body = &extension[range.clone()];
    let eol = if extension[..range.start].ends_with("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let source = layers(body, line)?;
    let target = bounds(base, &b)?;
    let target_line = base[..target.start].matches('\n').count();
    let current = &base[target];
    if current.lines().any(|s| marker(s).is_some()) {
        return Err("nested control in base");
    }
    let normalized = canonicalize_eol(current).replace('\n', eol);
    let (mut merged, mut conflicts) = merge_edits(
        &source.old,
        &normalized,
        &source.edited,
        source.blocks.iter().map(|(e, _)| e.clone()).collect(),
    );
    // Non-overlapping lines can still form an invalid control-flow construct.
    let valid = |candidate: &str| {
        let mut module = extension.to_owned();
        module.replace_range(range.clone(), candidate);
        parse(&module).errors().is_empty()
            && method(&module, name)
                .and_then(|m| bounds(&module, &m))
                .is_ok_and(|r| r == (range.start..range.start + candidate.len()))
    };
    if !valid(&source.old) || !valid(&source.edited) || !parse(base).errors().is_empty() {
        return Err("invalid controlled BSL source");
    }
    if merged.as_deref().is_some_and(|s| !valid(s)) {
        merged = None;
        conflicts.push(json!({"originalRange":span(0..lines(&source.old).len()),"currentRange":span(0..lines(current).len()),"editedRange":span(0..lines(&source.edited).len())}));
    }
    let state = if merged.is_none() {
        "conflict"
    } else if normalized.lines().eq(source.old.lines()) {
        "matched"
    } else {
        "changed"
    };
    let props = json!({"bodyRange":span(line..line+body.matches('\n').count()),"regions":source.regions,
       "original":source.old,"current":current,"edited":source.edited,"merged":merged,"state":state,"conflicts":conflicts});
    Ok(Comparison {
        props,
        range,
        name: name.to_string(),
        eol,
        target_line,
        current: normalized,
        source,
    })
}

fn wrap(buf: &mut String, content: &[&str], tag: &str, end: &str, eol: &str) {
    if content.is_empty() {
        return;
    }
    buf.push_str(tag);
    buf.push_str(eol);
    for s in content {
        buf.push_str(s);
    }
    buf.push_str(end);
    buf.push_str(eol);
}

fn render(current: &str, desired: &str, eol: &str) -> String {
    let from = lines(current);
    let to = lines(desired);
    let mut result = String::new();
    let mut pos = 0;
    for h in edits(current, desired) {
        result.push_str(&from[pos..h.old.start].concat());
        wrap(
            &mut result,
            &from[h.old.clone()],
            "#Удаление",
            "#КонецУдаления",
            eol,
        );
        wrap(&mut result, &to[h.new], "#Вставка", "#КонецВставки", eol);
        pos = h.old.end;
    }
    result.push_str(&from[pos..].concat());
    result
}

// Project an untouched interval through a line edit. Edits touching the
// interior require regeneration. Keep entire original wrappers otherwise.
fn project(range: &Range<usize>, changes: &[Edit]) -> Option<Range<usize>> {
    let mut moved = range.clone();
    for h in changes {
        if h.old.start == range.start && h.old.is_empty() && range.is_empty() {
            return None;
        }
        if h.old.end <= range.start {
            let start = h.new.end + (range.start - h.old.end);
            moved = start..start + range.len();
        } else if h.old.start < range.end {
            return None;
        }
    }
    Some(moved)
}

fn render_preserving(
    source: &Layers,
    body: &str,
    rebase: Option<&str>,
    desired: &str,
    eol: &str,
) -> Result<String> {
    let current = rebase.unwrap_or(&source.old);
    let changes = edits(&source.old, current);
    let own = edits(&source.edited, desired);
    let raw = lines(body);
    // Retain the extension's exact terminators on unchanged shared lines,
    // including those shifted by a change to the base method.
    let previous = lines(&source.old);
    let mut old = lines(current);
    let (mut from, mut to) = (0, 0);
    for h in &changes {
        old[to..h.new.start].copy_from_slice(&previous[from..h.old.start]);
        (from, to) = (h.old.end, h.new.end);
    }
    old[to..].copy_from_slice(&previous[from..]);
    let mut new = lines(desired);
    let edited = lines(&source.edited);
    // A change inside an insertion can require rebuilding its wrapper.
    // Copy untouched statements from the editor's raw source, including EOL.
    let (mut from, mut to) = (0, 0);
    for h in &own {
        new[to..h.new.start].copy_from_slice(&edited[from..h.old.start]);
        (from, to) = (h.old.end, h.new.end);
    }
    new[to..].copy_from_slice(&edited[from..]);
    let mut out = String::new();
    let (mut i, mut j) = (0, 0);
    for (block, wrapper) in &source.blocks {
        if !block.new.is_empty() {
            let content = &edited[block.new.clone()];
            let count = |s: &[&str]| {
                s.windows(content.len())
                    .filter(|w| same_lines(w, content))
                    .count()
            };
            if count(&new) > 1 || (count(&edited) > 1 && count(&new) > 0) {
                return Err("ambiguous repeated insertion");
            }
        }
        let edited_range = project(&block.new, &own);
        // A hidden deletion has no width in the clean draft. An insertion
        // at that point could belong on either side of the author's block.
        if rebase.is_none() && block.new.is_empty() && edited_range.is_none() {
            return Err("ambiguous insertion at a hidden control block");
        }
        let (Some(a), Some(b)) = (project(&block.old, &changes), edited_range) else {
            continue;
        };
        if a.start < i || b.start < j || a.end > old.len() || b.end > new.len() {
            return Err("ambiguous change position");
        }
        out.push_str(&render(
            &old[i..a.start].concat(),
            &new[j..b.start].concat(),
            eol,
        ));
        out.push_str(&raw[wrapper.clone()].concat());
        i = a.end;
        j = b.end;
    }
    out.push_str(&render(&old[i..].concat(), &new[j..].concat(), eol));
    Ok(out)
}

pub struct Prepared {
    pub body: String,
    pub text: String,
    pub module: String,
}
impl Comparison {
    pub fn prepare(
        &self,
        module: &str,
        input: &str,
        resolve: bool,
    ) -> std::result::Result<Prepared, unica_source_contract::proposal::ApplyPlanError> {
        use unica_source_contract::proposal::{ApplyPlanError, ApplyPlanErrorKind};
        if self.props["state"] == "conflict" && !resolve {
            return Err(ApplyPlanError::new(
                ApplyPlanErrorKind::Conflict,
                "resolve all overlapping changes before planning",
            )
            .at_path("ops[0].args.control.resolve"));
        }
        self.render_body(module, input, Some(&self.current))
    }

    fn render_body(
        &self,
        module: &str,
        input: &str,
        rebase: Option<&str>,
    ) -> std::result::Result<Prepared, unica_source_contract::proposal::ApplyPlanError> {
        use unica_source_contract::proposal::{ApplyPlanError, ApplyPlanErrorKind};
        let bad = |message: &str| {
            ApplyPlanError::new(ApplyPlanErrorKind::BadValue, message.to_owned())
                .at_path("ops[0].args.text")
        };
        let mut text = canonicalize_eol(input).replace('\n', self.eol);
        if !text.is_empty() && !text.ends_with('\n') {
            text.push_str(self.eol);
        }
        if text.lines().any(|s| marker(s).is_some()) {
            return Err(bad(
                "send clean method statements without control directives",
            ));
        }
        let replace = |content: &str| {
            let mut result = module.to_string();
            result.replace_range(self.range.clone(), content);
            result
        };
        let clean = replace(&text);
        crate::text::validate_control_text(&clean, self.range.start, &text, self.eol)?;
        let intact = |s: &str, len: usize| {
            method(s, &self.name)
                .and_then(|m| bounds(s, &m))
                .is_ok_and(|r| r == (self.range.start..self.range.start + len))
        };
        if !intact(&clean, text.len()) {
            return Err(bad("replacement crosses the method boundary"));
        }
        let controlled = rebase.unwrap_or(&self.source.old);
        let body = if text.lines().eq(self.source.edited.lines())
            && controlled.lines().eq(self.source.old.lines())
        {
            text.clone_from(&self.source.edited);
            module[self.range.clone()].to_owned()
        } else {
            let result = render_preserving(
                &self.source,
                &module[self.range.clone()],
                rebase,
                &text,
                self.eol,
            )
            .map_err(bad)?;
            let check = layers(&result, 0).map_err(bad)?;
            if !check.old.lines().eq(controlled.lines()) || !check.edited.lines().eq(text.lines()) {
                return Err(bad("control blocks do not round trip"));
            }
            text = check.edited;
            result
        };
        let result = replace(&body);
        if !intact(&result, body.len()) {
            return Err(bad("generated directives cross a method boundary"));
        }
        Ok(Prepared {
            body,
            text,
            module: result,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const BODY:&str="  #Удаление\n  X = 1;\n  #КонецУдаления\n  #Вставка\n  X = 2;\n  #КонецВставки\n  Y = 3;\n";
    fn ext(body: &str) -> String {
        format!("&ИзменениеИКонтроль(\"Base\")\nПроцедура Mine()\n{body}КонецПроцедуры\n")
    }
    fn base(body: &str) -> String {
        format!("Процедура Base() Экспорт\n{body}КонецПроцедуры\n")
    }
    #[test]
    fn change_control_new_directives_start_in_column_one() {
        let kept = "  #Вставка // склад\n  X = 2;\n  #КонецВставки // склад\n";
        for eol in ["\n", "\r\n"] {
            let normalize = |s: &str| s.replace('\n', eol);
            let doc = normalize(&ext(&format!("{kept}    Y = 3;\n")));
            let target = normalize(&base("    Y = 3;\n"));
            let comparison = compare(&doc, "Mine", &target, "Base").unwrap();
            let plan = comparison
                .prepare(&doc, "  X = 2;\n\tY = 4;\n", false)
                .unwrap();
            let expected = format!(
                "{kept}#Удаление\n    Y = 3;\n#КонецУдаления\n#Вставка\n\tY = 4;\n#КонецВставки\n"
            );
            assert_eq!(plan.body, normalize(&expected));
            assert_eq!(plan.module, normalize(&ext(&expected)));
        }
    }

    #[test]
    fn change_control_mixed_endings_preserve_text_and_author_blocks() {
        for (header, inner) in [("\r\n", "\n"), ("\n", "\r\n")] {
            let wrapper = BODY[..BODY.find("  Y").unwrap()].replace('\n', inner);
            let body = format!("{wrapper}  Y = 3;{header}  Z = 5;{inner}");
            let doc = ext(&body).replace("Mine()\n", &format!("Mine(){header}"));
            let original = format!("  X = 1;{inner}  Y = 3;{header}  Z = 5;{inner}");
            let edited = original.replace("X = 1", "X = 2");
            let same = compare(&doc, "Mine", &base(&original), "Base").unwrap();
            assert_eq!(same.props["state"], "matched");
            assert_eq!(same.props["original"], original);
            assert_eq!(same.props["current"], original);
            assert_eq!(same.props["edited"], edited);
            assert_eq!(same.props["merged"], edited);
            assert_eq!(same.props["bodyRange"], span(2..10));
            let clean = canonicalize_eol(&edited);
            assert_eq!(same.prepare(&doc, &clean, false).unwrap().module, doc);

            let changed = base("  X = 1;\n  Y = 4;\n  Z = 5;\n");
            let c = compare(&doc, "Mine", &changed, "Base").unwrap();
            assert_eq!(c.props["state"], "changed");
            let merged = c.props["merged"].as_str().unwrap();
            assert_eq!(canonicalize_eol(merged), clean.replace("Y = 3", "Y = 4"));
            let plan = c.prepare(&doc, merged, false).unwrap();
            assert_eq!(
                plan.body,
                format!("{wrapper}  Y = 4;{header}  Z = 5;{inner}")
            );
            let after = compare(&plan.module, "Mine", &changed, "Base").unwrap();
            assert_eq!(after.props["state"], "matched");
            assert_eq!(
                after
                    .prepare(&plan.module, &plan.text, false)
                    .unwrap()
                    .module,
                plan.module
            );
        }
    }

    #[test]
    fn change_control_mixed_endings_keep_separate_conflicts() {
        let doc =
            ext(&format!("{BODY}{}", BODY.replace('X', "Z"))).replace("Mine()\n", "Mine()\r\n");
        let current = base("  X = 4;\r\n  Y = 3;\n  Z = 4;\n  Y = 3;\r\n");
        let c = compare(&doc, "Mine", &current, "Base").unwrap();
        assert_eq!(c.props["state"], "conflict");
        let conflicts = c.props["conflicts"].as_array().unwrap();
        assert_eq!(conflicts.len(), 2);
        for (item, line) in conflicts.iter().zip([0, 2]) {
            for side in ["originalRange", "currentRange", "editedRange"] {
                assert_eq!(item[side], span(line..line + 1));
            }
        }
        let choice = "  X = 2;\n  Y = 3;\n  Z = 4;\n  Y = 3;\n";
        assert!(c.prepare(&doc, choice, false).is_err());
        let plan = c.prepare(&doc, choice, true).unwrap();
        let after = compare(&plan.module, "Mine", &current, "Base").unwrap();
        assert_eq!(after.props["state"], "matched");
        assert_eq!(
            canonicalize_eol(after.props["edited"].as_str().unwrap()),
            choice
        );
    }

    #[test]
    fn change_control_merge_ranges() {
        let merge = |old: &str, current: &str, edited: &str| {
            merge_edits(old, current, edited, edits(old, edited))
        };
        assert_eq!(merge("a\nb\n", "c\nb\n", "a\nd\n").0.unwrap(), "c\nd\n");
        assert_eq!(merge("a\n", "x\na\n", "x\na\n").0.unwrap(), "x\na\n");
        assert_eq!(
            merge("a\n", "x\na\n", "y\na\n").1[0]["originalRange"],
            span(0..0)
        );
        assert_eq!(
            merge("a\nb\n", "b\n", "x\nb\n").1[0]["currentRange"],
            span(0..0)
        );
        let doc = ext(BODY);
        let c = compare(&doc, "Mine", &base("  X = 4;\n  Y = 3;\n"), "Base").unwrap();
        assert_eq!(c.props["state"], "conflict");
        assert!(c.prepare(&doc, "  X = 5;\n  Y = 3;\n", false).is_err());
        assert!(c.prepare(&doc, "  X = 5;\n  Y = 3;\n", true).is_ok());
        let c = compare(&doc, "Mine", &base("  X = 1;\n  Y = 4;\n"), "Base").unwrap();
        assert_eq!(c.props["merged"], "  X = 2;\n  Y = 4;\n");
    }
    #[test]
    fn change_control_preserves_placement_and_comments() {
        let del = "#Удаление\nX = 1;\n#КонецУдаления\n";
        let first = ext(&format!("{del}X = 1;\n"));
        let last = ext(&format!("X = 1;\n{del}"));
        let main = base("X = 2;\nX = 1;\n");
        assert_eq!(
            compare(&first, "Mine", &main, "Base").unwrap().props["state"],
            "conflict"
        );
        assert_eq!(
            compare(&last, "Mine", &main, "Base").unwrap().props["merged"],
            "X = 2;\n"
        );
        let wrapper = "#Вставка // склад\nX = 2;\n#КонецВставки // склад\n";
        let adjacent = ext(&format!(
            "{wrapper}#Вставка // офис\nY = 3;\n#КонецВставки // офис\n"
        ));
        let c = compare(&adjacent, "Mine", &base(""), "Base").unwrap();
        assert!(c
            .prepare(&adjacent, "X = 2;\nY = 4;\n", false)
            .unwrap()
            .body
            .starts_with(wrapper));
        let doc = ext(&format!("{wrapper}Y = 3;\n"));
        let c = compare(&doc, "Mine", &base("Y = 3;\n"), "Base").unwrap();
        assert!(c
            .prepare(&doc, "X = 2;\nY = 4;\n", false)
            .unwrap()
            .body
            .starts_with(wrapper));
        let doc = ext(BODY);
        let c = compare(&doc, "Mine", &base("  X = 2;\n  Y = 3;\n"), "Base").unwrap();
        assert!(c.prepare(&doc, "  X = 2;\n  Y = 4;\n", false).is_ok());
        let doc =
            ext("Если Истина Тогда\nА = 1;\n#Вставка\nИначе\n#КонецВставки\nБ = 2;\nКонецЕсли;\n");
        let c = compare(&doc, "Mine", &base("А = 1;\nБ = 2;\n"), "Base").unwrap();
        assert_eq!(c.props["state"], "conflict");
    }
    #[test]
    fn change_control_round_trip_and_boundaries() {
        let doc = ext(BODY).replace('\n', "\r\n");
        let main = base("  X = 1;\n  Y = 3;\n");
        let c = compare(&doc, "Mine", &main, "Base").unwrap();
        assert_eq!(c.props["bodyRange"], span(2..9));
        assert_eq!(c.props["regions"][1]["range"], span(6..7));
        for chosen in [
            "  X = 2;\n  Y = 30;",
            "  X = 2;\n  Y = 3;\n  Z = 4;\n",
            "  X = 2;\n",
            "",
            "  A = 4;\n  B = 1;\n",
        ] {
            let plan = c.prepare(&doc, chosen, false).unwrap();
            let read = compare(&plan.module, "Mine", &main, "Base").unwrap();
            assert_eq!(read.props["state"], "matched");
            assert_eq!(read.props["edited"], plan.text);
            assert!(!plan.body.replace("\r\n", "").contains('\n'));
            assert_eq!(
                read.prepare(&plan.module, &plan.text, false)
                    .unwrap()
                    .module,
                plan.module
            );
        }
        assert!(c
            .prepare(&doc, "КонецПроцедуры\nПроцедура Other()\n", false)
            .is_err());
        assert!(c.prepare(&doc, "X = ;\n", false).is_err());
        assert!(c.prepare(&doc, "  X = 2;\n  X = 2;\n", false).is_err());
        let empty = ext("");
        assert_eq!(
            compare(&empty, "Mine", &base(""), "Base")
                .unwrap()
                .prepare(&empty, "", false)
                .unwrap()
                .module,
            empty
        );
        for bad in [
            ext("#Вставка\n"),
            ext("").replace("Mine()\n", "Mine() X = 1;\n"),
            ext("").replace("КонецПроцедуры", "X = 2; КонецПроцедуры"),
            ext("").replace("ИзменениеИКонтроль", "Вместо"),
            ext("").replace("Mine()", "Mine(A)"),
        ] {
            assert!(compare(&bad, "Mine", &main, "Base").is_err());
        }
    }
}

#[cfg(test)]
mod manual_tests {
    use super::*;

    #[test]
    fn change_control_manual_ranges() {
        let ext = "&ИзменениеИКонтроль(\"А\")\nПроцедура Б()\n    А = 0;\n#Вставка\n// 😀\n#КонецВставки\n    Б = 2;\r\n#Удаление\n    В = 0;\n#КонецУдаления\nКонецПроцедуры\n";
        let base = "Процедура А()\r\n    А = 1;\r\n    Б = 2;\n    В = 1;\r\nКонецПроцедуры\n";
        let diff = compare(ext, "Б", base, "А").unwrap().differences("S");
        assert_eq!(diff.len(), 2);
        assert_eq!(diff[0]["parts"][0]["editedRange"], span(0..1));
        assert_eq!(diff[1]["parts"][0]["range"], span(8..9));
        assert_eq!(diff[1]["targetRange"], span(3..4));
        assert_eq!(diff[1]["text"], "    В = 1;\r\n");
        let repeated = ext.replace("    Б = 2;", "    А = 0;");
        let one = base
            .replace("    А = 1;\r\n    Б = 2;\n", "    А = 0;\n")
            .replace("В = 1", "В = 0");
        let diff = compare(&repeated, "Б", &one, "А").unwrap().differences("S");
        assert_eq!(diff[0]["fixable"], false);
    }
}

#[test]
fn change_control_manual_repeated_lines_with_different_roles() {
    let ext="&ИзменениеИКонтроль(\"А\")\nПроцедура Б()\n    А = 1;\n#Удаление\n    А = 1;\n#КонецУдаления\nКонецПроцедуры\n";
    let base = "Процедура А()\n    А = 1;\n    Б = 2;\nКонецПроцедуры\n";
    let diff = compare(ext, "Б", base, "А").unwrap().differences("S");
    assert_eq!(diff[0]["fixable"], false);
}

#[test]
fn change_control_manual_insert_before_author_block() {
    let block = "  #Вставка // автор\n    Б = 2;\r\n  #КонецВставки\n";
    let ext=format!("&ИзменениеИКонтроль(\"А\")\nПроцедура Б()\n    А = 1;\n{block}    В = 3;\nКонецПроцедуры\n");
    let base = "Процедура А()\n    А = 1;\n    В = 3;\nКонецПроцедуры\n";
    let result = compare(&ext, "Б", base, "А")
        .unwrap()
        .edit(&ext, "    А = 1;\n    Г = 4;\n    Б = 2;\n    В = 3;\n")
        .unwrap();
    assert!(result["body"].as_str().unwrap().contains(block), "{result}");
}

#[test]
fn change_control_manual_diagnostic_inside_each_layer() {
    for role in ["Вставка", "Удаление"] {
        let module=format!("&ИзменениеИКонтроль(\"А\")\nПроцедура Б()\n    А = 1;\n#{role}\n    А = ;\n#Конец{}\n    А = 2;\nКонецПроцедуры\n",if role=="Вставка"{"Вставки"}else{"Удаления"});
        let errors = problems(&module);
        assert!(
            errors
                .iter()
                .any(|e| e["code"] == "syntax" && e["range"]["start"]["line"] == 4),
            "{errors:?}"
        );
        assert!(validate_module(&module).is_err());
    }
}

#[test]
fn change_control_manual_mixed_endings_inside_changed_insert() {
    let raw="&ИзменениеИКонтроль(\"А\")\nПроцедура Б()\n#Вставка\nА = 1;\r\nБ = 2;\n#КонецВставки\nКонецПроцедуры\n";
    let base = "Процедура А()\nКонецПроцедуры\n";
    let result = compare(raw, "Б", base, "А")
        .unwrap()
        .edit(raw, "А = 1;\nБ = 3;\n")
        .unwrap();
    assert_eq!(
        result["body"],
        "#Вставка\nА = 1;\r\nБ = 3;\n#КонецВставки\n"
    );
    assert_eq!(result["edited"], "А = 1;\r\nБ = 3;\n");
}
#[test]
fn change_control_manual_repeated_inside_change_is_ambiguous() {
    let raw="&ИзменениеИКонтроль(\"А\")\nПроцедура Б()\nА = 1;\n#Удаление\nХ = 1;\nА = 1;\nУ = 1;\n#КонецУдаления\nКонецПроцедуры\n";
    let base = "Процедура А()\nА = 1;\nБ = 1;\nКонецПроцедуры\n";
    let diff = compare(raw, "Б", base, "А").unwrap().differences("S");
    assert_eq!(diff[0]["fixable"], false);
}

#[test]
fn change_control_manual_does_not_discard_hidden_deletion() {
    let raw = "&ИзменениеИКонтроль(\"А\")\nПроцедура Б()\nА = 1;\n#Удаление // автор\nБ = 2;\n#КонецУдаления\nВ = 3;\nКонецПроцедуры\n";
    let base = "Процедура А()\nА = 1;\nБ = 2;\nВ = 3;\nКонецПроцедуры\n";
    let edit = |text| compare(raw, "Б", base, "А").unwrap().edit(raw, text);
    assert!(edit("А = 1;\nГ = 4;\nВ = 3;\n").is_err());
    let moved = edit("Г = 4;\nА = 1;\nВ = 3;\n").unwrap();
    assert!(moved["body"]
        .as_str()
        .unwrap()
        .contains("#Удаление // автор\nБ = 2;\n#КонецУдаления\n"));
}
