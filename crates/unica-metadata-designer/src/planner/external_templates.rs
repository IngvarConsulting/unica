use crate::xml_model::MD_CLASSES_NS;
use unica_address::source_target::MetadataAddress;
use unica_xml_format::read::child_elements_in_namespace;

/// Resolve each property on the registered template. Preserve the bytes of
/// comments, lookalike elements and resources outside the requested fields.
pub(super) fn set_properties(
    source: &str,
    values: &serde_json::Map<String, serde_json::Value>,
    op_index: usize,
) -> Result<String, super::ApplyPlanError> {
    use super::{ApplyPlanError, ApplyPlanErrorKind};
    let invalid = |why: String| {
        ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, why)
            .at_path(format!("ops[{op_index}].args.at"))
    };
    let document = roxmltree::Document::parse(source).map_err(|err| invalid(err.to_string()))?;
    let artifact = child_elements_in_namespace(document.root_element(), "Template", MD_CLASSES_NS);
    let [artifact] = artifact.as_slice() else {
        return Err(invalid("expected one template".into()));
    };
    let properties = child_elements_in_namespace(*artifact, "Properties", MD_CLASSES_NS);
    let [properties] = properties.as_slice() else {
        return Err(invalid("expected one template Properties".into()));
    };
    let mut edits = Vec::new();
    for (key, tag) in [
        ("comment", "Comment"),
        ("synonym", "Synonym"),
        ("templateType", "TemplateType"),
    ] {
        let Some(raw) = values.get(key) else {
            continue;
        };
        let bad_value = |why: String| {
            ApplyPlanError::new(ApplyPlanErrorKind::BadValue, why)
                .at_path(format!("ops[{op_index}].args.values.{key}"))
        };
        let value = raw
            .as_str()
            .ok_or_else(|| bad_value(format!("{key} must be a string")))?;
        let fields = child_elements_in_namespace(*properties, tag, MD_CLASSES_NS);
        let [field] = fields.as_slice() else {
            return Err(invalid(format!("expected one template {tag}")));
        };
        let replacement = if key == "synonym" {
            let items = unica_metadata::parse_nstr(value)
                .map_err(bad_value)?
                .into_iter()
                .map(|item| (item.language, item.content))
                .collect::<Vec<_>>();
            unica_xml_format::localized::replace_language_values(source, *field, "\t\t\t", &items)
        } else {
            if field.children().any(|child| child.is_element()) {
                return Err(invalid(format!("template {tag} must be scalar")));
            }
            if key == "templateType" {
                unica_metadata::MetaTemplateKind::parse(value)
                    .map_err(|error| bad_value(error.message))?;
            }
            if unica_xml_format::read::direct_text(*field) == value {
                continue;
            }
            let escaped = unica_xml_format::text::escape_xml_text(value).replace('\r', "&#13;");
            let raw = &source[field.range()];
            if let Some(open) = raw.strip_suffix("/>") {
                let qname = open[1..]
                    .split_whitespace()
                    .next()
                    .expect("parsed element name");
                format!("{open}>{escaped}</{qname}>")
            } else {
                let mut text_nodes = field.children().filter(roxmltree::Node::is_text);
                if let Some(first) = text_nodes.next() {
                    edits.push((first.range(), escaped));
                    edits.extend(text_nodes.map(|node| (node.range(), String::new())));
                } else {
                    let close = field.range().start + raw.rfind("</").expect("parsed XML end tag");
                    edits.push((close..close, escaped));
                }
                continue;
            }
        };
        edits.push((field.range(), replacement));
    }
    edits.sort_by_key(|(range, _)| std::cmp::Reverse(range.start));
    let mut updated = source.to_owned();
    for (range, text) in edits {
        updated.replace_range(range, &text);
    }
    Ok(updated)
}

/// Insert only in the proven external object's immediate ChildObjects element.
pub(super) fn register(text: &str, owner: &MetadataAddress, name: &str) -> Result<String, String> {
    let document = roxmltree::Document::parse(text).map_err(|error| error.to_string())?;
    let container = owner_children(&document, owner)?;
    let artifact = container
        .parent_element()
        .expect("ChildObjects has an owner");
    if registration_count(container, owner, name)? != 0 {
        return Err(format!("template {name} is already registered"));
    }
    let range = container.range();
    let element = &text[range.clone()];
    let qname = element[1..]
        .split(|ch: char| ch.is_whitespace() || matches!(ch, '>' | '/'))
        .next()
        .expect("parsed element name");
    let prefix = qname
        .strip_suffix("ChildObjects")
        .expect("proved metadata container");
    let tag = format!("<{prefix}Template>{name}</{prefix}Template>");
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut updated = text.to_owned();
    if let Some(tail) = element.strip_suffix("/>") {
        let replacement = format!("{tail}>{newline}\t\t\t{tag}{newline}\t\t</{qname}>");
        updated.replace_range(range, &replacement);
    } else {
        let successor = unica_source_designer::registration::platform_child_object_successor(
            artifact.tag_name().name(),
            container,
            "Template",
        );
        let offset = if let Some(next) = successor {
            next.range().start
        } else {
            range.start
                + element
                    .rfind("</")
                    .ok_or("missing end of owner ChildObjects")?
        };
        let line = text[..offset].rfind('\n').map_or(0, |newline| newline + 1);
        if text[line..offset].trim().is_empty() {
            updated.insert_str(line, &format!("\t\t\t{tag}{newline}"));
        } else {
            updated.insert_str(offset, &tag);
        }
    }
    let document = roxmltree::Document::parse(&updated).map_err(|error| error.to_string())?;
    if registration_count(owner_children(&document, owner)?, owner, name)? != 1 {
        return Err(format!(
            "external owner must register template {name} exactly once"
        ));
    }
    Ok(updated)
}

fn owner_children<'a, 'input>(
    document: &'a roxmltree::Document<'input>,
    owner: &MetadataAddress,
) -> Result<roxmltree::Node<'a, 'input>, String> {
    let artifact = document
        .root_element()
        .children()
        .find(|node| node.is_element())
        .ok_or("missing external owner")?;
    crate::validation::validate_exact_owner_identity(artifact, owner)?;
    let containers = child_elements_in_namespace(artifact, "ChildObjects", MD_CLASSES_NS);
    let [container] = containers.as_slice() else {
        return Err("expected one external owner ChildObjects".into());
    };
    Ok(*container)
}

fn registration_count(
    container: roxmltree::Node<'_, '_>,
    owner: &MetadataAddress,
    name: &str,
) -> Result<usize, String> {
    let mut count = 0;
    for node in container
        .children()
        .filter(|child| child.has_tag_name((MD_CLASSES_NS, "Template")))
    {
        let entry = crate::validation::parse_owner_child_artifact(node, owner)?;
        if unica_metadata::metadata_name_eq(
            entry.child.as_str(),
            &format!("{owner}.Template.{name}"),
        ) {
            count += 1;
        }
    }
    Ok(count)
}
