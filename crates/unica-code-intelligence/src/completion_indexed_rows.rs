//! Fields of a value tree row or an indexed tabular section.
use super::*;
use unica_bsl_parser::symbols::same_name;

pub(super) fn add(
    parsed: &ParsedModule<'_>,
    offset: usize,
    chain: &[ReceiverSegment],
    sources: &dyn CompletionSources,
    items: &mut Items,
) {
    let Some((last, parents)) = chain.split_last() else {
        return;
    };
    if last.call || last.indices != 1 {
        return;
    }
    if let Some((tree, rows)) = chain.split_first() {
        if !tree.call
            && tree.indices == 0
            && !rows.is_empty()
            && rows.iter().all(|row| {
                !row.call
                    && row.indices == 1
                    && (same_name(&row.name, "Строки") || same_name(&row.name, "Rows"))
            })
            && completion_records::tree_row_items(parsed, offset, &tree.name, items)
        {
            return;
        }
    }

    let Some(members) = section_owner(parsed, offset, parents, &last.name, sources) else {
        return;
    };
    let mut sections = members
        .tabular_sections
        .iter()
        .filter(|(name, _)| same_name(name, &last.name));
    if let (Some((_, fields)), None) = (sections.next(), sections.next()) {
        for name in fields {
            items.push(name, CompletionKind::Field, 0, None, None);
        }
    }
}

/// A section can belong to the current object, a form attribute or an
/// expression whose applied object type is known to the platform catalog.
fn section_owner(
    parsed: &ParsedModule<'_>,
    offset: usize,
    parents: &[ReceiverSegment],
    section: &str,
    sources: &dyn CompletionSources,
) -> Option<ObjectMembers> {
    if parents.is_empty() {
        if has_variable_binding(parsed, offset, section) {
            return None;
        }
        let owner = sources.module_owner().filter(|owner| !owner.form)?;
        return object_members(sources, &owner.kind, &owner.name);
    }
    if let [root] = parents {
        if !root.call && root.indices == 0 && !has_variable_binding(parsed, offset, &root.name) {
            if same_name(&root.name, "ЭтотОбъект") || same_name(&root.name, "ThisObject")
            {
                if let Some(owner) = sources.module_owner().filter(|owner| !owner.form) {
                    return object_members(sources, &owner.kind, &owner.name);
                }
            }
            if let Some(form) = sources.form_attributes() {
                let mut attributes = form
                    .attributes
                    .iter()
                    .filter(|(name, _)| same_name(name, &root.name));
                if let Some((_, ty)) = attributes.next() {
                    if attributes.next().is_some() {
                        return None;
                    }
                    let (class, name) = ty.as_deref()?.split_once('.')?;
                    let kind = class.strip_suffix("Object")?;
                    return object_members(sources, kind, name);
                }
            }
        }
    }
    let receiver = typed_chain(parsed, offset, parents, sources, MAX_INFERENCE_DEPTH)?;
    let (kind, name) = receiver.owner?;
    let (family, _) = receiver.ty.en.split_once(".<")?;
    if family
        .strip_suffix("Object")
        .or_else(|| family.strip_suffix("Ref"))
        != Some(kind)
    {
        return None;
    }
    object_members(sources, kind, &name)
}
