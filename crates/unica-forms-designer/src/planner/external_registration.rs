//! Form registration and default-form slots of one retained external artifact.
use super::{
    external, form_owner_child, form_owner_qname, form_owner_text, read_required,
    remove_form_files, utf8_body, ApplyPlanError, ApplyPlanErrorKind, ApplyProposal, DomainEvent,
    DomainEventKind, ExternalArtifactBinding, FormPlan, FormSlotTarget, ProvisionalApplyEffect,
    FORM_OWNER_MD_NS,
};
use roxmltree::Node;
use std::ops::Range;

pub fn stage_external_form_registration(
    staged: &mut ApplyProposal<'_>,
    binding: &ExternalArtifactBinding,
    plan: &FormPlan,
    index: usize,
    effects: &mut Vec<ProvisionalApplyEffect>,
) -> Result<(), ApplyPlanError> {
    let at = format!("ops[{index}].args.at");
    let invalid = |message: String| {
        ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message).at_path(&at)
    };
    let path = binding.descriptor();
    let old = read_required(staged, path, "the external form owner", &at)?;
    let text = utf8_body(&old, "the external form owner", &at)?;
    let doc = roxmltree::Document::parse(&text).map_err(|e| invalid(e.to_string()))?;
    let owner = form_owner_child(doc.root_element(), binding.kind())
        .map_err(invalid)?
        .ok_or_else(|| invalid("missing external form owner".into()))?;
    let properties = form_owner_child(owner, "Properties")
        .map_err(invalid)?
        .ok_or_else(|| invalid("missing form owner Properties".into()))?;
    let name = form_owner_child(properties, "Name")
        .map_err(invalid)?
        .ok_or_else(|| invalid("missing form owner Name".into()))?;
    if name.children().any(|n| n.is_element()) || form_owner_text(name).trim() != binding.name() {
        return Err(invalid(
            "form owner identity differs from the retained descriptor".into(),
        ));
    }
    let children = form_owner_child(owner, "ChildObjects").map_err(invalid)?;
    let forms_dir = binding.payload().join("Forms");
    let mut edits = Vec::new();
    let mut touched = Vec::new();
    let mut prove_form = |name: &str| -> Result<Range<usize>, ApplyPlanError> {
        let mut matches = children
            .into_iter()
            .flat_map(|node| node.children())
            .filter(|n| n.has_tag_name((FORM_OWNER_MD_NS, "Form")) && form_owner_text(*n).eq(name));
        let node = matches.next().ok_or_else(|| {
            ApplyPlanError::new(
                ApplyPlanErrorKind::NotFound,
                format!("form `{name}` is not registered by this owner"),
            )
            .at_path(&at)
        })?;
        if matches.next().is_some() || node.children().any(|n| n.is_element()) {
            return Err(invalid(format!(
                "form `{name}` has an ambiguous registration"
            )));
        }
        let bytes = read_required(
            staged,
            &forms_dir.join(format!("{name}.xml")),
            "the managed form descriptor",
            &at,
        )?;
        let desc = utf8_body(&bytes, "the managed form descriptor", &at)?;
        external::validate_descriptor(
            &desc,
            name,
            unica_source_contract::format_identity::INITIAL_DESIGNER_FORMAT,
        )
        .map_err(invalid)?;
        Ok(node.range())
    };
    let (kind, address) = match plan {
        FormPlan::FormSet { owner, defaults } => {
            for (property, target) in defaults {
                let value = match target {
                    FormSlotTarget::Clear => String::new(),
                    FormSlotTarget::Owned(form) => {
                        prove_form(form)?;
                        format!("{}.Form.{form}", owner.as_str())
                    }
                    FormSlotTarget::Common(_) => {
                        return Err(super::bad(
                            index,
                            "values",
                            "an external artifact can name only its own form",
                        ))
                    }
                };
                let node = form_owner_child(properties, property)
                    .map_err(invalid)?
                    .ok_or_else(|| invalid(format!("missing form slot {property}")))?;
                if form_owner_text(node) != value {
                    edits.push(slot_edit(&text, node, &value).map_err(invalid)?);
                }
            }
            (DomainEventKind::MetadataChanged, owner.as_str().to_owned())
        }
        FormPlan::FormRemove { owner, form } => {
            let qualified = format!("{}.Form.{form}", owner.as_str());
            let registration = prove_form(form)?;
            let range =
                unica_source_designer::registration::cf_edit_child_line_range(&text, &registration);
            edits.push((range, String::new()));
            let slots = unica_forms::contracts::form_slots_of(binding.kind()).unwrap_or_default();
            for (key, property) in unica_forms::contracts::FORM_SLOTS {
                if !slots.contains(&key) {
                    continue;
                }
                if let Some(node) = form_owner_child(properties, property).map_err(invalid)? {
                    if form_owner_text(node).trim() == qualified {
                        edits.push(slot_edit(&text, node, "").map_err(invalid)?);
                    }
                }
            }
            unica_source_designer::registration::require_untouched_staged_state(
                staged,
                "form.remove",
                &at,
            )?;
            touched = remove_form_files(staged, &forms_dir, form, &at)?;
            (DomainEventKind::FormChanged, qualified)
        }
        _ => {
            return Err(super::bad(
                index,
                "at",
                "expected an external form registration operation",
            ))
        }
    };
    if edits.is_empty() {
        return Ok(());
    }
    edits.sort_unstable_by_key(|(range, _)| range.start);
    let mut updated = text.clone();
    for (range, value) in edits.into_iter().rev() {
        updated.replace_range(range, &value);
    }
    let postimage =
        unica_source_designer::registration::preserve_descriptor_image(&old, &text, &updated);
    staged
        .replace(path, &old, postimage)
        .map_err(|e| ApplyPlanError::staging(e, at))?;
    touched.push(path.to_owned());
    effects.push(ProvisionalApplyEffect::spanning(
        touched,
        DomainEvent::new(kind, address),
        index,
    ));
    Ok(())
}

fn slot_edit(
    text: &str,
    node: Node<'_, '_>,
    value: &str,
) -> Result<(Range<usize>, String), String> {
    if node.attributes().len() != 0 || node.children().any(|child| !child.is_text()) {
        return Err(format!(
            "form slot {} contains unsupported markup",
            node.tag_name().name()
        ));
    }
    let tag = form_owner_qname(text, node);
    let replacement = if value.is_empty() {
        format!("<{tag}/>")
    } else {
        format!("<{tag}>{value}</{tag}>")
    };
    Ok((node.range(), replacement))
}
