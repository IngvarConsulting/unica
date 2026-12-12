//! Fields of value tree rows and tabular section rows.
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
    if let Some((tree, rows)) = chain.split_first() {
        if !tree.call
            && tree.indices.is_empty()
            && !rows.is_empty()
            && rows.iter().all(|row| {
                !row.call
                    && row.indices.len() == 1
                    && (same_name(&row.name, "Строки") || same_name(&row.name, "Rows"))
            })
            && completion_records::tree_row_items(parsed, offset, &tree.name, items)
        {
            return;
        }
    }

    let added = last.call
        && last.indices.is_empty()
        && (same_name(&last.name, "Добавить") || same_name(&last.name, "Add"));
    let (section, owner) = if added {
        let Some((section, owner)) = parents.split_last() else {
            return;
        };
        if section.call || !section.indices.is_empty() {
            return;
        }
        (section, owner)
    } else if !last.call && last.indices.len() == 1 {
        (last, parents)
    } else {
        return;
    };
    let Some((members, owner_name)) =
        section_owner(parsed, offset, owner, &section.name, sources, added)
    else {
        return;
    };
    let mut sections = members
        .tabular_sections
        .iter()
        .filter(|(name, _)| same_name(name, &section.name));
    if let (Some((_, fields)), None) = (sections.next(), sections.next()) {
        if let Some(ty) = sources
            .platform_catalog()
            .and_then(|catalog| catalog.type_by_name("Line of a tabular section"))
        {
            platform_items(ty, Some(&owner_name), sources, items);
        }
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
    mutable: bool,
) -> Option<(ObjectMembers, String)> {
    if parents.is_empty() {
        if has_variable_binding(parsed, offset, section) {
            return None;
        }
        let owner = sources.module_owner().filter(|owner| !owner.form)?;
        return Some((
            object_members(sources, &owner.kind, &owner.name)?,
            owner.name,
        ));
    }
    if let [root] = parents {
        if !root.call
            && root.indices.is_empty()
            && !has_variable_binding(parsed, offset, &root.name)
        {
            if same_name(&root.name, "ЭтотОбъект") || same_name(&root.name, "ThisObject")
            {
                if let Some(owner) = sources.module_owner().filter(|owner| !owner.form) {
                    return Some((
                        object_members(sources, &owner.kind, &owner.name)?,
                        owner.name,
                    ));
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
                    return Some((object_members(sources, kind, name)?, name.to_owned()));
                }
            }
        }
    }
    let receiver = typed_chain(parsed, offset, parents, sources, MAX_INFERENCE_DEPTH)?;
    let (kind, name) = receiver.owner?;
    let (family, _) = receiver.ty.en.split_once(".<")?;
    if family
        .strip_suffix("Object")
        .or_else(|| family.strip_suffix("Ref").filter(|_| !mutable))
        != Some(kind)
    {
        return None;
    }
    Some((object_members(sources, kind, &name)?, name))
}
