use roxmltree::Document;
use serde_json::{Map as JsonMap, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use unica_address::source_target::MetadataAddress;
use unica_metadata::*;
use unica_xml_format::text::{resolve_observed_line_ending, LineEnding, SourceTextSnapshot};

use super::format_contract::*;
use super::template_catalog::*;
use super::xml_model::*;
#[derive(Debug, Default)]
pub struct MetaEditCounts {
    pub added: usize,
    pub modified: usize,
    pub removed: usize,
    pub effects: Vec<MetaMutationEffect>,
}
pub fn meta_edit_lf_to_eol(text: &str, eol: LineEnding) -> String {
    text.replace('\n', eol.as_str())
}
pub fn meta_edit_line_indent(text: &str, position: usize) -> String {
    let line_start = text[..position]
        .rfind(['\r', '\n'])
        .map_or(0, |index| index + 1);
    text[line_start..position]
        .chars()
        .take_while(|character| matches!(character, '\t' | ' '))
        .collect()
}
pub fn meta_edit_object_identity(xml_text: &str) -> Result<(String, String), String> {
    let doc = Document::parse(xml_text.trim_start_matches('\u{feff}'))
        .map_err(|err| format!("XML parse error: {err}"))?;
    let root = doc.root_element();
    if root.tag_name().name() != "MetaDataObject" {
        return Err(format!(
            "Root element must be MetaDataObject, got: {}",
            root.tag_name().name()
        ));
    }
    let object = root
        .children()
        .find(|node| node.is_element())
        .ok_or_else(|| "No object element found under MetaDataObject".to_string())?;
    let object_type = object.tag_name().name().to_string();
    let object_name = object
        .descendants()
        .find(|node| node.is_element() && node.tag_name().name() == "Name")
        .and_then(|node| node.text())
        .unwrap_or("")
        .to_string();
    Ok((object_type, object_name))
}
#[derive(Clone, Debug, Default)]
pub struct MetaEditInsertPosition {
    pub before: Option<String>,
    pub after: Option<String>,
}
impl MetaEditInsertPosition {
    pub fn is_empty(&self) -> bool {
        self.before.is_none() && self.after.is_none()
    }

    pub fn target(&self) -> Option<(&str, bool)> {
        if let Some(after) = self.after.as_deref() {
            Some((after, true))
        } else {
            self.before.as_deref().map(|before| (before, false))
        }
    }
}
pub fn emit_meta_simple_child<F>(
    lines: &mut Vec<String>,
    indent: &str,
    tag: &str,
    name: &str,
    lang: &str,
    next_uuid: &mut F,
) where
    F: FnMut() -> String,
{
    lines.push(format!("{indent}<{tag} uuid=\"{}\">", next_uuid()));
    lines.push(format!("{indent}\t<Properties>"));
    lines.push(format!(
        "{indent}\t\t<Name>{}</Name>",
        unica_xml_format::text::escape_xml(name)
    ));
    emit_meta_mltext(
        lines,
        &format!("{indent}\t\t"),
        "Synonym",
        lang,
        &split_meta_camel_case(name),
    );
    lines.push(format!("{indent}\t\t<Comment/>"));
    match tag {
        "Form" => {
            lines.push(format!("{indent}\t\t<FormType>Ordinary</FormType>"));
            lines.push(format!(
                "{indent}\t\t<IncludeHelpInContents>false</IncludeHelpInContents>"
            ));
            lines.push(format!("{indent}\t\t<UsePurposes/>"));
        }
        "Template" => {
            lines.push(format!(
                "{indent}\t\t<TemplateType>SpreadsheetDocument</TemplateType>"
            ));
        }
        "Command" => {
            // The full property set of an owner command in the 8.3.27
            // export: a load fills the omitted ones in (#1385).
            lines.push(format!(
                "{indent}\t\t<Group>FormNavigationPanelGoTo</Group>"
            ));
            lines.push(format!("{indent}\t\t<CommandParameterType/>"));
            lines.push(format!(
                "{indent}\t\t<ParameterUseMode>Single</ParameterUseMode>"
            ));
            lines.push(format!("{indent}\t\t<ModifiesData>false</ModifiesData>"));
            lines.push(format!("{indent}\t\t<Representation>Auto</Representation>"));
            lines.push(format!("{indent}\t\t<ToolTip/>"));
            lines.push(format!("{indent}\t\t<Picture/>"));
            lines.push(format!("{indent}\t\t<Shortcut/>"));
            lines.push(format!(
                "{indent}\t\t<OnMainServerUnavalableBehavior>Auto</OnMainServerUnavalableBehavior>"
            ));
        }
        _ => {}
    }
    lines.push(format!("{indent}\t</Properties>"));
    lines.push(format!("{indent}</{tag}>"));
}
pub fn meta_edit_property_child_indent(properties: &str) -> String {
    for tag in ["Name", "Synonym", "Comment", "Type"] {
        // The owner may spell its elements with a prefix, as `<md:Name>`.
        let found = properties
            .match_indices('<')
            .map(|(pos, _)| pos)
            .find(|pos| {
                let name = properties[pos + 1..]
                    .split(|ch: char| ch.is_whitespace() || ch == '/' || ch == '>')
                    .next()
                    .unwrap_or("");
                name.rsplit(':').next() == Some(tag)
            });
        if let Some(pos) = found {
            let line_start = properties[..pos]
                .rfind('\n')
                .map(|idx| idx + 1)
                .unwrap_or(0);
            let indent = &properties[line_start..pos];
            if indent.chars().all(|ch| ch == '\t' || ch == ' ') {
                return indent.to_string();
            }
        }
    }
    "\t\t\t\t\t".to_string()
}
/// The start of a scalar property element as the source spells it: `<`, the
/// qualified name and the element's own namespace declarations, without `>`.
/// Other attributes are not part of a scalar value and are not carried over.
fn scalar_element_shell(raw: &str) -> (String, &str) {
    let name_end = raw[1..]
        .find(|ch: char| ch.is_whitespace() || ch == '/' || ch == '>')
        .map_or(raw.len(), |end| end + 1);
    let qname = &raw[1..name_end];
    let mut opening = format!("<{qname}");
    let mut rest = &raw[name_end..];
    // Attributes up to the end of the start tag; values may hold `>` or `/`.
    loop {
        let trimmed = rest.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('>') || trimmed.starts_with('/') {
            break;
        }
        let Some(eq) = trimmed.find('=') else { break };
        let name = trimmed[..eq].trim_end();
        let after = trimmed[eq + 1..].trim_start();
        let Some(quote) = after.chars().next().filter(|ch| matches!(ch, '"' | '\'')) else {
            break;
        };
        let Some(close) = after[1..].find(quote) else {
            break;
        };
        let value_end = close + 2;
        if name == "xmlns" || name.starts_with("xmlns:") {
            opening.push(' ');
            opening.push_str(name);
            opening.push('=');
            opening.push_str(&after[..value_end]);
        }
        rest = &after[value_end..];
    }
    (opening, qname)
}

pub fn meta_edit_replace_or_insert_property(
    properties: &mut String,
    tag: &str,
    replacement: &str,
    child_indent: &str,
) -> Result<(), String> {
    let prefix = properties_prefix(properties).to_string();
    let replacement = qualify_property_element(replacement, tag, &prefix);
    if let Some(range) = meta_edit_xml_element_range(properties, tag)? {
        properties.replace_range(range, replacement.trim_start());
        return Ok(());
    }

    insert_member_property(properties, &prefix, &replacement, child_indent)
}

fn insert_member_property(
    properties: &mut String,
    prefix: &str,
    replacement: &str,
    child_indent: &str,
) -> Result<(), String> {
    let Some(close_pos) = properties.rfind(&format!("</{prefix}Properties>")) else {
        return Err(format!("No closing </{prefix}Properties> found"));
    };
    properties.insert_str(close_pos, &format!("{replacement}\n{child_indent}"));
    Ok(())
}
/// Sets the `lang` value of the multilingual `tag` inside a `<Properties>`
/// text, keeping its other languages byte for byte; a missing property is
/// inserted with the single `lang` item.
pub fn meta_edit_set_mltext_property(
    properties: &mut String,
    tag: &str,
    child_indent: &str,
    lang: &str,
    value: &str,
) -> Result<(), String> {
    if let Some(range) = meta_edit_xml_element_range(properties, tag)? {
        let replacement =
            meta_mltext_with_language_value(&properties[range.clone()], child_indent, lang, value)?;
        properties.replace_range(range, &replacement);
        return Ok(());
    }
    let mut lines = Vec::new();
    emit_meta_mltext(&mut lines, child_indent, tag, lang, value);
    meta_edit_replace_or_insert_property(properties, tag, &lines.join("\n"), child_indent)
}
/// The namespace prefix of a `<Properties>` container text, with its colon:
/// `md:` for `<md:Properties>`, empty for the default namespace or any other
/// text. Its child properties are spelled with the same prefix.
fn properties_prefix(text: &str) -> &str {
    let Some(start) = text.trim_start().strip_prefix('<') else {
        return "";
    };
    let name = start
        .split(|ch: char| ch.is_whitespace() || ch == '/' || ch == '>')
        .next()
        .unwrap_or("");
    match name.rsplit_once(':') {
        Some((prefix, "Properties")) if !prefix.is_empty() => &start[..prefix.len() + 1],
        _ => "",
    }
}

/// `replacement` with its outer element renamed to `prefix` + `tag`; other
/// elements keep their spelling.
fn qualify_property_element(replacement: &str, tag: &str, prefix: &str) -> String {
    if prefix.is_empty() {
        return replacement.to_string();
    }
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut text = replacement.to_string();
    if let Some(at) = text.find(&open).filter(|at| {
        text[at + open.len()..]
            .chars()
            .next()
            .is_none_or(|ch| ch == '>' || ch == '/' || ch.is_whitespace())
    }) {
        text.insert_str(at + 1, prefix);
    }
    if let Some(at) = text.rfind(&close) {
        text.insert_str(at + 2, prefix);
    }
    text
}

fn direct_member_field<'a, 'input>(
    owner: roxmltree::Node<'a, 'input>,
    name: &str,
) -> Result<Option<roxmltree::Node<'a, 'input>>, String> {
    let candidates = owner
        .children()
        .filter(|node| node.is_element() && node.tag_name().name() == name);
    let mut fields = candidates
        .clone()
        .filter(|node| node.tag_name().namespace() == owner.tag_name().namespace());
    let field = fields.next();
    if fields.next().is_some() {
        return Err(format!("duplicate member property `{name}`"));
    }
    if field.is_none() && candidates.count() != 0 {
        return Err(format!("member property `{name}` has a foreign namespace"));
    }
    Ok(field)
}

fn set_member_property(
    properties: &mut String,
    tag: &str,
    replacement: &str,
    indent: &str,
    namespaces: &str,
) -> Result<(), String> {
    let opening = format!("<w{namespaces}>");
    let wrapped = format!("{opening}{properties}</w>");
    let document = Document::parse(&wrapped).map_err(|error| error.to_string())?;
    let owner = document
        .root_element()
        .first_element_child()
        .ok_or("metadata member has no Properties")?;
    let prefix = properties_prefix(properties).to_owned();
    let replacement = qualify_property_element(replacement, tag, &prefix);
    if let Some(field) = direct_member_field(owner, tag)? {
        let range = field.range();
        properties.replace_range(
            range.start - opening.len()..range.end - opening.len(),
            replacement.trim_start(),
        );
        Ok(())
    } else {
        insert_member_property(properties, &prefix, &replacement, indent)
    }
}

/// Writes all translations using the namespace bindings of the owner.
fn meta_edit_set_mltext_values(
    properties: &mut String,
    tag: &str,
    indent: &str,
    items: &[unica_metadata::LocalizedItem],
    namespaces: &str,
) -> Result<(), String> {
    let opening = format!("<w{namespaces}>");
    let render = |properties: &str| -> Result<Option<(std::ops::Range<usize>, String)>, String> {
        let wrapped = format!("{opening}{properties}</w>");
        let document = Document::parse(&wrapped).map_err(|error| error.to_string())?;
        let owner = document
            .root_element()
            .children()
            .find(roxmltree::Node::is_element)
            .ok_or_else(|| "metadata element has no Properties".to_string())?;
        let Some(property) =
            crate::info_projection::direct_meta_info_property(owner, "metadata element", tag)
                .map_err(|error| error.message)?
        else {
            return Ok(None);
        };
        let range = property.range();
        let values = items
            .iter()
            .map(|item| (item.language.clone(), item.content.clone()))
            .collect::<Vec<_>>();
        let replacement = unica_xml_format::localized::replace_language_values(
            &wrapped, property, indent, &values,
        );
        Ok(Some((
            range.start - opening.len()..range.end - opening.len(),
            replacement,
        )))
    };
    let (range, replacement) = match render(properties)? {
        Some(edit) => edit,
        None if items.is_empty() => return Ok(()),
        None => {
            set_member_property(
                properties,
                tag,
                &format!("{indent}<{tag}/>"),
                indent,
                namespaces,
            )?;
            render(properties)?
                .ok_or_else(|| format!("multilingual property `{tag}` is missing"))?
        }
    };
    properties.replace_range(range, &replacement);
    Ok(())
}

fn synonym_update_error(message: String) -> MetaDiagnostic {
    localized_update_error("synonym", message)
}

fn localized_update_error(field: &str, message: String) -> MetaDiagnostic {
    typed_diagnostic(
        MetaDiagnosticCode::ProviderUnavailable,
        message,
        Some(field),
    )
}

pub fn meta_edit_xml_element_range(
    text: &str,
    tag: &str,
) -> Result<Option<std::ops::Range<usize>>, String> {
    // Child properties of a prefixed container share its prefix.
    let prefix = properties_prefix(text);
    let needle = format!("<{prefix}{tag}");
    let close = format!("</{prefix}{tag}>");
    let mut search_start = 0usize;

    while let Some(relative_start) = text[search_start..].find(&needle) {
        let start = search_start + relative_start;
        let after_tag = text[start + needle.len()..].chars().next();
        if after_tag.is_some_and(|ch| ch != '>' && ch != '/' && !ch.is_whitespace()) {
            search_start = start + needle.len();
            continue;
        }
        let Some(relative_open_end) = text[start..].find('>') else {
            return Err(format!("No closing > found for <{tag}>"));
        };
        let open_end = start + relative_open_end;
        let opening = &text[start..=open_end];
        if opening.trim_end().ends_with("/>") {
            return Ok(Some(start..open_end + 1));
        }
        let content_start = open_end + 1;
        let Some(relative_end) = text[content_start..].find(&close) else {
            return Err(format!("No closing </{tag}> found"));
        };
        let end = content_start + relative_end + close.len();
        return Ok(Some(start..end));
    }

    Ok(None)
}
pub fn meta_edit_object_node<'a, 'input>(
    doc: &'a Document<'input>,
) -> Result<roxmltree::Node<'a, 'input>, String> {
    let root = doc.root_element();
    if root.tag_name().name() != "MetaDataObject" {
        return Err(format!(
            "Root element must be MetaDataObject, got: {}",
            root.tag_name().name()
        ));
    }
    root.children()
        .find(|node| node.is_element())
        .ok_or_else(|| "No object element found under MetaDataObject".to_string())
}
pub fn meta_edit_child_object_name(node: roxmltree::Node<'_, '_>) -> Option<String> {
    unica_xml_format::read::child_element(node, "Properties")
        .and_then(|props| unica_xml_format::read::child_direct_text(props, "Name"))
}
pub fn meta_edit_ensure_top_child_name_free(
    xml_text: &str,
    tag: &str,
    name: &str,
) -> Result<(), String> {
    let doc = Document::parse(xml_text.trim_start_matches('\u{feff}'))
        .map_err(|err| format!("XML parse error: {err}"))?;
    let object = meta_edit_object_node(&doc)?;
    if matches!(tag, "Attribute" | "TabularSection") {
        if let Some(children) = direct_member_field(object, "ChildObjects")? {
            if find_unique_member(children, tag, name, AMBIGUOUS_SOURCE_MEMBER)?.is_some() {
                return Err(format!("{tag} '{name}' already exists"));
            }
        }
        return Ok(());
    }
    if let Some(child_objects) = unica_xml_format::read::child_element(object, "ChildObjects") {
        for child in unica_xml_format::read::child_elements(child_objects, tag) {
            // Forms and templates may be registered by name only (#1325).
            if typed_physical_owner_child_name(child)
                .is_some_and(|candidate| metadata_name_eq(&candidate, name))
            {
                return Err(format!("{tag} '{name}' already exists"));
            }
        }
    }
    Ok(())
}
pub fn meta_edit_find_tabular_section<'a, 'input>(
    object: roxmltree::Node<'a, 'input>,
    section_name: &str,
) -> Option<roxmltree::Node<'a, 'input>> {
    find_unique_tabular_section(object, section_name)
        .ok()
        .flatten()
}

const AMBIGUOUS_SOURCE_MEMBER: &str = "the source member name is ambiguous";
const AMBIGUOUS_SOURCE_SECTION: &str = "the source tabular section name is ambiguous";

fn find_unique_tabular_section<'a, 'input>(
    object: roxmltree::Node<'a, 'input>,
    section_name: &str,
) -> Result<Option<roxmltree::Node<'a, 'input>>, String> {
    let Some(children) = direct_member_field(object, "ChildObjects")? else {
        return Ok(None);
    };
    Ok(find_unique_member(
        children,
        "TabularSection",
        section_name,
        AMBIGUOUS_SOURCE_SECTION,
    )?
    .map(|(node, _)| node))
}

fn find_unique_member<'a, 'input>(
    children: roxmltree::Node<'a, 'input>,
    tag: &str,
    wanted: &str,
    ambiguous: &str,
) -> Result<Option<(roxmltree::Node<'a, 'input>, String)>, String> {
    let mut selected = None;
    for member in children.children().filter(|node| {
        node.has_tag_name(tag) && node.tag_name().namespace() == children.tag_name().namespace()
    }) {
        let props = direct_member_field(member, "Properties")?
            .ok_or_else(|| format!("{tag} is missing Properties"))?;
        let field =
            direct_member_field(props, "Name")?.ok_or_else(|| format!("{tag} is missing Name"))?;
        let name = unica_xml_format::read::direct_text(field);
        if field.children().any(|child| child.is_element()) || name.trim().is_empty() {
            return Err(format!("{tag} has an invalid Name"));
        }
        if metadata_name_eq(&name, wanted) && selected.replace((member, name)).is_some() {
            return Err(ambiguous.to_string());
        }
    }
    Ok(selected)
}

pub fn meta_edit_ensure_tabular_child_name_free(
    xml_text: &str,
    section_name: &str,
    tag: &str,
    name: &str,
) -> Result<(), String> {
    let doc = Document::parse(xml_text.trim_start_matches('\u{feff}'))
        .map_err(|err| format!("XML parse error: {err}"))?;
    let object = meta_edit_object_node(&doc)?;
    let section = meta_edit_find_tabular_section(object, section_name)
        .ok_or_else(|| format!("TabularSection '{section_name}' not found"))?;
    if let Some(child_objects) = direct_member_field(section, "ChildObjects")? {
        if tag == "Attribute" {
            if find_unique_member(child_objects, tag, name, AMBIGUOUS_SOURCE_MEMBER)?.is_some() {
                return Err(format!("{tag} '{section_name}.{name}' already exists"));
            }
            return Ok(());
        }
        for child in unica_xml_format::read::child_elements(child_objects, tag) {
            if meta_edit_child_object_name(child)
                .is_some_and(|candidate| metadata_name_eq(&candidate, name))
            {
                return Err(format!("{tag} '{section_name}.{name}' already exists"));
            }
        }
    }
    Ok(())
}
pub fn inserted_tag(lines: &[String]) -> Option<String> {
    let first = lines.first()?.trim_start();
    let rest = first.strip_prefix('<')?;
    let end = rest.find([' ', '>', '/'])?;
    Some(rest[..end].to_string())
}
pub fn meta_edit_insert_top_child_object(
    xml_text: &mut String,
    lines: &[String],
) -> Result<(), String> {
    let doc = Document::parse(xml_text.trim_start_matches('\u{feff}'))
        .map_err(|err| format!("XML parse error: {err}"))?;
    let object = meta_edit_object_node(&doc)?;
    if let Some(child_objects) = unica_xml_format::read::child_element(object, "ChildObjects") {
        // A new entry lands in its kind's platform slot: before the first
        // entry of a kind the export writes later, else after all of them.
        let anchor = inserted_tag(lines).and_then(|tag| {
            unica_source_designer::registration::platform_child_object_successor(
                object.tag_name().name(),
                child_objects,
                &tag,
            )
            .map(|child| child.range())
        });
        if let Some(anchor_range) = anchor {
            drop(doc);
            meta_edit_insert_lines_near_node(xml_text, anchor_range, false, lines);
            return Ok(());
        }
        let range = child_objects.range();
        drop(doc);
        return meta_edit_insert_lines_into_child_objects(xml_text, range, "\t\t", lines);
    }
    let range = object.range();
    let tag = object.tag_name().name().to_string();
    drop(doc);
    meta_edit_insert_child_objects_into_node(xml_text, range, &tag, "\t\t", lines)
}
pub fn meta_edit_insert_top_child_object_with_position(
    xml_text: &mut String,
    tag: &str,
    position: &MetaEditInsertPosition,
    lines: &[String],
) -> Result<(), String> {
    if position.is_empty() {
        return meta_edit_insert_top_child_object(xml_text, lines);
    }
    let doc = Document::parse(xml_text.trim_start_matches('\u{feff}'))
        .map_err(|err| format!("XML parse error: {err}"))?;
    let object = meta_edit_object_node(&doc)?;
    let child_objects = unica_xml_format::read::child_element(object, "ChildObjects")
        .ok_or_else(|| "ChildObjects not found for positional insert".to_string())?;
    let (target_name, after) = position
        .target()
        .ok_or_else(|| "Position target must be non-empty".to_string())?;
    // A form or template anchor may be registered by name only (#1325).
    let target = unica_xml_format::read::child_elements(child_objects, tag)
        .into_iter()
        .find(|child| {
            typed_physical_owner_child_name(*child)
                .is_some_and(|candidate| metadata_name_eq(&candidate, target_name))
        })
        .ok_or_else(|| format!("{tag} '{target_name}' not found for positional insert"))?;
    let range = target.range();
    drop(doc);
    meta_edit_insert_lines_near_node(xml_text, range, after, lines);
    Ok(())
}
pub fn meta_edit_insert_tabular_child_object(
    xml_text: &mut String,
    section_name: &str,
    lines: &[String],
) -> Result<(), String> {
    let doc = Document::parse(xml_text.trim_start_matches('\u{feff}'))
        .map_err(|err| format!("XML parse error: {err}"))?;
    let object = meta_edit_object_node(&doc)?;
    let section = meta_edit_find_tabular_section(object, section_name)
        .ok_or_else(|| format!("TabularSection '{section_name}' not found"))?;
    // Как и у владельца, новый член без позиции встаёт после существующих:
    // платформа выгружает реквизиты части в порядке добавления.
    if let Some(child_objects) = direct_member_field(section, "ChildObjects")? {
        let range = child_objects.range();
        drop(doc);
        return meta_edit_insert_lines_into_child_objects(xml_text, range, "\t\t\t\t", lines);
    }
    let range = section.range();
    drop(doc);
    meta_edit_insert_lines_into_node_child_objects(
        xml_text,
        range,
        "TabularSection",
        "\t\t\t\t",
        lines,
    )
}
pub fn meta_edit_insert_tabular_child_object_with_position(
    xml_text: &mut String,
    section_name: &str,
    tag: &str,
    position: &MetaEditInsertPosition,
    lines: &[String],
) -> Result<(), String> {
    if position.is_empty() {
        return meta_edit_insert_tabular_child_object(xml_text, section_name, lines);
    }
    let doc = Document::parse(xml_text.trim_start_matches('\u{feff}'))
        .map_err(|err| format!("XML parse error: {err}"))?;
    let object = meta_edit_object_node(&doc)?;
    let section = meta_edit_find_tabular_section(object, section_name)
        .ok_or_else(|| format!("TabularSection '{section_name}' not found"))?;
    let child_objects = direct_member_field(section, "ChildObjects")?
        .ok_or_else(|| format!("TabularSection '{section_name}' has no ChildObjects"))?;
    let (target_name, after) = position
        .target()
        .ok_or_else(|| "Position target must be non-empty".to_string())?;
    let target = unica_xml_format::read::child_elements(child_objects, tag)
        .into_iter()
        .find(|child| {
            meta_edit_child_object_name(*child)
                .is_some_and(|candidate| metadata_name_eq(&candidate, target_name))
        })
        .ok_or_else(|| {
            format!("{tag} '{section_name}.{target_name}' not found for positional insert")
        })?;
    let range = target.range();
    drop(doc);
    meta_edit_insert_lines_near_node(xml_text, range, after, lines);
    Ok(())
}
pub fn meta_edit_insert_lines_into_child_objects(
    xml_text: &mut String,
    range: std::ops::Range<usize>,
    close_indent: &str,
    lines: &[String],
) -> Result<(), String> {
    let content = lines.join("\n");
    let section_text = &xml_text[range.clone()];
    if section_text.trim_end().ends_with("/>") {
        xml_text.replace_range(
            range,
            &format!("<ChildObjects>\n{content}\n{close_indent}</ChildObjects>"),
        );
        return Ok(());
    }
    // A self-closing `<ChildObjects/>` whose parsed range stops short of its
    // terminator (fresh template descriptors): expand the tag in place.
    if !section_text.contains("</ChildObjects>") {
        if let Some(relative_end) = xml_text[range.start..].find("/>") {
            let end = range.start + relative_end + 2;
            if !xml_text[range.start + 1..end].contains('<') {
                xml_text.replace_range(
                    range.start..end,
                    &format!("<ChildObjects>\n{content}\n{close_indent}</ChildObjects>"),
                );
                return Ok(());
            }
        }
    }
    let Some(relative_pos) = section_text.rfind("</ChildObjects>") else {
        if section_text.trim_end().ends_with('>') {
            xml_text.insert_str(range.end, &format!("\n{content}\n{close_indent}"));
            return Ok(());
        }
        return Err("No closing </ChildObjects> found".to_string());
    };
    let close_pos = range.start + relative_pos;
    let line_start = xml_text[..close_pos]
        .rfind('\n')
        .map_or(close_pos, |index| index + 1);
    let insert_at_closing_indent = xml_text[line_start..close_pos]
        .chars()
        .all(|ch| ch == '\t' || ch == ' ');
    if insert_at_closing_indent {
        xml_text.insert_str(line_start, &format!("{content}\n"));
    } else {
        xml_text.insert_str(close_pos, &format!("{content}\n{close_indent}"));
    }
    Ok(())
}
pub fn meta_edit_insert_lines_near_node(
    xml_text: &mut String,
    range: std::ops::Range<usize>,
    after: bool,
    lines: &[String],
) {
    let content = lines.join("\n");
    if after {
        if let Some(relative_newline) = xml_text[range.end..].find('\n') {
            let insert_pos = range.end + relative_newline + 1;
            xml_text.insert_str(insert_pos, &format!("{content}\n"));
        } else {
            xml_text.insert_str(range.end, &format!("\n{content}"));
        }
        return;
    }

    let line_start = xml_text[..range.start]
        .rfind('\n')
        .map_or(0, |index| index + 1);
    let insert_pos = if xml_text[line_start..range.start]
        .chars()
        .all(|ch| ch == '\t' || ch == ' ')
    {
        line_start
    } else {
        range.start
    };
    xml_text.insert_str(insert_pos, &format!("{content}\n"));
}
pub fn meta_edit_insert_child_objects_into_node(
    xml_text: &mut String,
    range: std::ops::Range<usize>,
    tag: &str,
    close_indent: &str,
    lines: &[String],
) -> Result<(), String> {
    let content = lines.join("\n");
    let node_text = &xml_text[range.clone()];
    if let Some(relative_pos) = node_text.rfind("/>") {
        let pos = range.start + relative_pos;
        xml_text.replace_range(
            pos..pos + 2,
            &format!(">\n{close_indent}<ChildObjects>\n{content}\n{close_indent}</ChildObjects>\n\t</{tag}>"),
        );
        return Ok(());
    }
    let close = format!("</{tag}>");
    let Some(relative_pos) = node_text.rfind(&close) else {
        return Err(format!("No closing </{tag}> found"));
    };
    xml_text.insert_str(
        range.start + relative_pos,
        &format!("{close_indent}<ChildObjects>\n{content}\n{close_indent}</ChildObjects>\n"),
    );
    Ok(())
}
pub fn meta_edit_insert_lines_into_node_child_objects(
    xml_text: &mut String,
    range: std::ops::Range<usize>,
    tag: &str,
    close_indent: &str,
    lines: &[String],
) -> Result<(), String> {
    let content = lines.join("\n");
    let node_text = &xml_text[range.clone()];
    if let Some(relative_pos) = node_text.find("<ChildObjects/>") {
        let pos = range.start + relative_pos;
        xml_text.replace_range(
            pos..pos + "<ChildObjects/>".len(),
            &format!("<ChildObjects>\n{content}\n{close_indent}</ChildObjects>"),
        );
        return Ok(());
    }
    if let Some(relative_pos) = node_text.find("<ChildObjects>") {
        let pos = range.start + relative_pos + "<ChildObjects>".len();
        xml_text.insert_str(pos, &format!("\n{content}"));
        return Ok(());
    }
    meta_edit_insert_child_objects_into_node(xml_text, range, tag, close_indent, lines)
}
pub fn meta_edit_remove_xml_node_range(xml_text: &mut String, range: std::ops::Range<usize>) {
    let mut start = range.start;
    let mut end = range.end;

    if let Some(line_start) = xml_text[..start].rfind('\n') {
        let prefix = &xml_text[line_start + 1..start];
        if prefix.trim().is_empty() {
            start = line_start + 1;
        }
    }

    if end < xml_text.len() {
        if let Some(line_end) = xml_text[end..].find('\n') {
            let suffix_end = end + line_end;
            let suffix = &xml_text[end..suffix_end];
            if suffix.trim().is_empty() {
                end = suffix_end + 1;
            }
        }
    }

    xml_text.replace_range(start..end, "");
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypedChildDescriptorStorage {
    Standalone,
    InlineOwner,
}
#[derive(Debug, Clone, Copy)]
pub struct TypedChildStorageProfile {
    pub directory: &'static str,
    pub resource: MetaPublicationResource,
    pub descriptor: TypedChildDescriptorStorage,
}
const TYPED_COMMAND_STORAGE_PROFILE: TypedChildStorageProfile = TypedChildStorageProfile {
    directory: "Commands",
    resource: MetaPublicationResource::Command,
    descriptor: TypedChildDescriptorStorage::InlineOwner,
};
/// Whether applying `operations` writes a multilingual value: a synonym set
/// through properties or an element update, or any new element, whose
/// template always carries a synonym.
pub fn typed_operations_write_multilingual_text(operations: &[MetaEditOperation]) -> bool {
    operations.iter().any(|operation| match operation {
        // Every language of a full multilingual value is named by the caller.
        MetaEditOperation::SetProperties { values } => {
            values.entries().iter().any(|(key, value)| {
                key.is_localized() && matches!(value, MetaPropertyValue::String(_))
            })
        }
        MetaEditOperation::Add { .. } => true,
        // A listed synonym names all its languages itself.
        MetaEditOperation::Update { .. } => false,
        // A copy carries the source's own translations, never new text.
        MetaEditOperation::SetOwnerFillingValue { .. }
        | MetaEditOperation::Remove { .. }
        | MetaEditOperation::Copy { .. }
        | MetaEditOperation::EditRelations { .. }
        | MetaEditOperation::AddHelp { .. }
        | MetaEditOperation::AddPredefinedItems { .. }
        | MetaEditOperation::UpdatePredefinedItems { .. }
        | MetaEditOperation::RemovePredefinedItems { .. } => false,
    })
}
pub fn typed_physical_owner_child_name(node: roxmltree::Node<'_, '_>) -> Option<String> {
    meta_edit_child_object_name(node).or_else(|| {
        (!node.children().any(|child| child.is_element()))
            .then(|| unica_xml_format::read::direct_text(node).trim().to_string())
            .filter(|name| !name.is_empty())
    })
}
pub fn typed_command_module_path(descriptor_path: &Path, name: &str) -> PathBuf {
    descriptor_path
        .with_extension("")
        .join(TYPED_COMMAND_STORAGE_PROFILE.directory)
        .join(name)
        .join(TYPED_COMMAND_MODULE_PATH)
}
pub fn canonical_typed_command_name(
    xml_text: &str,
    name: &str,
) -> Result<String, unica_metadata::request::MetaFailure> {
    find_typed_element_identity(xml_text, "Command", None, name)
        .map(|(_, name)| name)
        .map_err(unica_metadata::request::MetaFailure::from)
}
pub const TYPED_COMMAND_MODULE_PATH: &str = "Ext/CommandModule.bsl";
pub fn apply_typed_operations_with_uuid<F>(
    xml_text: &mut String,
    operations: &[MetaEditOperation],
    lang: &str,
    next_uuid: &mut F,
) -> Result<MetaEditCounts, unica_metadata::request::MetaFailure>
where
    F: FnMut() -> String,
{
    // Writers spell MDClasses elements in the default namespace; a prefixed
    // descriptor is written in that form and gets its prefix back below.
    let (mut working, form) = unica_xml_format::prefix_form::PrefixForm::normalize(xml_text)
        .map_err(|message| {
            unica_metadata::request::MetaFailure::from(typed_diagnostic(
                MetaDiagnosticCode::ProviderUnavailable,
                message,
                None,
            ))
        })?;
    let mut counts = MetaEditCounts::default();
    for (operation_index, operation) in operations.iter().enumerate() {
        if matches!(
            operation,
            MetaEditOperation::AddPredefinedItems { .. }
                | MetaEditOperation::UpdatePredefinedItems { .. }
                | MetaEditOperation::RemovePredefinedItems { .. }
        ) {
            continue;
        }
        // Capture before applying, but let the writer own invalid-operation
        // diagnostics. A missing remove/update target must stay target_not_found
        // rather than being replaced by an effect-projection failure.
        let before = match typed_operation_effect_value(&working, operation, false) {
            Err(_)
                if matches!(
                    operation,
                    MetaEditOperation::EditRelations {
                        relation: MetaRelation::Source,
                        mode: RelationEditMode::Replace,
                        ..
                    }
                ) =>
            {
                Ok(Some(Value::Null))
            }
            other => other,
        };
        if let Err(diagnostic) =
            apply_typed_operation(&mut working, operation, &mut counts, lang, next_uuid)
        {
            let mut diagnostic = diagnostic.with_operation_index(operation_index);
            if let Some(field) = diagnostic.field.as_mut() {
                if !field.starts_with("operations[") {
                    *field = format!("operations[{operation_index}].{field}");
                }
            }
            return Err(diagnostic.into());
        }
        Document::parse(working.trim_start_matches('\u{feff}')).map_err(|_| {
            unica_metadata::request::MetaFailure::from(
                typed_diagnostic(
                    MetaDiagnosticCode::ValidationFailed,
                    "typed metadata operation produced invalid XML",
                    None,
                )
                .with_operation_index(operation_index),
            )
        })?;
        validate_metadata_boolean_contract(&working, "meta.edit").map_err(|_| {
            unica_metadata::request::MetaFailure::from(
                typed_diagnostic(
                    MetaDiagnosticCode::ValidationFailed,
                    "typed metadata operation violates the boolean format contract",
                    None,
                )
                .with_operation_index(operation_index),
            )
        })?;
        validate_metadata_enum_contract(&working, "meta.edit").map_err(|_| {
            unica_metadata::request::MetaFailure::from(
                typed_diagnostic(
                    MetaDiagnosticCode::ValidationFailed,
                    "typed metadata operation violates the enum format contract",
                    None,
                )
                .with_operation_index(operation_index),
            )
        })?;
        let before = before.map_err(|diagnostic| {
            unica_metadata::request::MetaFailure::from(
                diagnostic.with_operation_index(operation_index),
            )
        })?;
        let after =
            typed_operation_effect_value(&working, operation, true).map_err(|diagnostic| {
                unica_metadata::request::MetaFailure::from(
                    diagnostic.with_operation_index(operation_index),
                )
            })?;
        counts.effects.push(MetaMutationEffect {
            operation_index: Some(operation_index as u64),
            operation: typed_operation_name(operation).to_string(),
            target: typed_operation_target(&working, operation)?,
            before,
            after,
        });
    }
    validate_typed_event_source_final_state(&working, operations)?;
    *xml_text = form.restore(&working).map_err(|message| {
        unica_metadata::request::MetaFailure::from(typed_diagnostic(
            MetaDiagnosticCode::ValidationFailed,
            message,
            None,
        ))
    })?;
    Ok(counts)
}
pub fn validate_typed_event_source_final_state(
    xml: &str,
    operations: &[MetaEditOperation],
) -> Result<(), unica_metadata::request::MetaFailure> {
    if !operations.iter().any(|operation| {
        matches!(
            operation,
            MetaEditOperation::EditRelations {
                relation: MetaRelation::Source,
                ..
            }
        )
    }) {
        return Ok(());
    }
    let document = Document::parse(xml.trim_start_matches('\u{feff}')).map_err(|_| {
        unica_metadata::request::MetaFailure::from(typed_diagnostic(
            MetaDiagnosticCode::ProviderUnavailable,
            "EventSubscription post-image is not valid XML",
            Some("relations.source"),
        ))
    })?;
    let source = meta_event_subscription_source_node(&document).map_err(|message| {
        unica_metadata::request::MetaFailure::from(typed_diagnostic(
            MetaDiagnosticCode::ProviderUnavailable,
            message,
            Some("relations.source"),
        ))
    })?;
    let observed = parse_meta_event_subscription_source(source).map_err(|message| {
        unica_metadata::request::MetaFailure::from(typed_diagnostic(
            MetaDiagnosticCode::InvalidArguments,
            message,
            Some("relations.source"),
        ))
    })?;
    if observed.sources.is_empty() {
        return Err(unica_metadata::request::MetaFailure::from(
            typed_diagnostic(
                MetaDiagnosticCode::InvalidArguments,
                "EventSubscription Source must retain at least one logical event source",
                Some("relations.source"),
            ),
        ));
    }
    Ok(())
}
pub fn typed_operation_name(operation: &MetaEditOperation) -> &'static str {
    match operation {
        MetaEditOperation::SetProperties { .. }
        | MetaEditOperation::SetOwnerFillingValue { .. } => "setProperties",
        MetaEditOperation::Add { .. } => "add",
        MetaEditOperation::Update { .. } => "update",
        MetaEditOperation::Remove { .. } => "remove",
        MetaEditOperation::Copy { .. } => "copy",
        MetaEditOperation::EditRelations { .. } => "editRelations",
        MetaEditOperation::AddHelp { .. } => "addHelp",
        MetaEditOperation::AddPredefinedItems { .. } => "add",
        MetaEditOperation::UpdatePredefinedItems { .. } => "update",
        MetaEditOperation::RemovePredefinedItems { .. } => "remove",
    }
}
pub fn typed_operation_target(
    xml: &str,
    operation: &MetaEditOperation,
) -> Result<String, unica_metadata::request::MetaFailure> {
    let (kind, name) = meta_edit_object_identity(xml).map_err(|_| {
        unica_metadata::request::MetaFailure::from(typed_diagnostic(
            MetaDiagnosticCode::ProviderUnavailable,
            "metadata descriptor identity is unavailable for semantic effect",
            None,
        ))
    })?;
    let base = format!("{kind}.{name}");
    Ok(match operation {
        MetaEditOperation::SetProperties { .. } => format!("{base}.properties"),
        MetaEditOperation::SetOwnerFillingValue { .. } => format!("{base}.StandardAttribute.Owner"),
        MetaEditOperation::Add {
            collection, scope, ..
        }
        | MetaEditOperation::Update {
            collection, scope, ..
        }
        | MetaEditOperation::Remove {
            collection, scope, ..
        }
        | MetaEditOperation::Copy {
            collection, scope, ..
        } => match scope {
            Some(scope) => format!(
                "{base}.collections.tabularSections.{}.{}",
                scope.tabular_section,
                collection.as_str()
            ),
            None => format!("{base}.collections.{}", collection.as_str()),
        },
        MetaEditOperation::EditRelations { relation, .. } => {
            format!("{base}.relations.{}", relation.as_str())
        }
        MetaEditOperation::AddHelp { .. } => format!("{base}.help"),
        MetaEditOperation::AddPredefinedItems { .. }
        | MetaEditOperation::UpdatePredefinedItems { .. }
        | MetaEditOperation::RemovePredefinedItems { .. } => {
            format!("{base}.collections.predefinedItems")
        }
    })
}
fn typed_operation_profile(kind: &str, operation: &MetaEditOperation) -> Option<MetadataKind> {
    MetadataKind::parse(kind).ok().or_else(|| {
        if !operation.edits_attribute_or_section() && !operation.edits_external_root_properties() {
            return None;
        }
        let kind = unica_address::address::NodeKind::parse(kind).ok()?;
        unica_metadata::site::external_member_profile(kind)
    })
}

pub fn typed_operation_effect_value(
    xml: &str,
    operation: &MetaEditOperation,
    after: bool,
) -> Result<Option<Value>, MetaDiagnostic> {
    match operation {
        MetaEditOperation::Add { .. } | MetaEditOperation::Copy { .. } if !after => {
            return Ok(None)
        }
        MetaEditOperation::Remove { .. } if after => return Ok(None),
        _ => {}
    }
    let (kind_name, object_name) = meta_edit_object_identity(xml).map_err(|_| {
        typed_diagnostic(
            MetaDiagnosticCode::ProviderUnavailable,
            "metadata descriptor identity is unavailable for semantic effect",
            None,
        )
    })?;
    let kind = typed_operation_profile(&kind_name, operation).ok_or_else(|| {
        typed_diagnostic(
            MetaDiagnosticCode::ProviderUnavailable,
            "metadata descriptor kind is unavailable for semantic effect",
            None,
        )
    })?;
    let target =
        MetadataAddress::parse_logical(&format!("{kind_name}.{object_name}")).map_err(|_| {
            typed_diagnostic(
                MetaDiagnosticCode::ProviderUnavailable,
                "metadata descriptor address is unavailable for semantic effect",
                None,
            )
        })?;
    let document = Document::parse(xml.trim_start_matches('\u{feff}')).map_err(|_| {
        typed_diagnostic(
            MetaDiagnosticCode::ProviderUnavailable,
            "metadata descriptor is not valid XML",
            None,
        )
    })?;
    let object = meta_edit_object_node(&document).map_err(|_| {
        typed_diagnostic(
            MetaDiagnosticCode::ProviderUnavailable,
            "metadata object is unavailable for semantic effect",
            None,
        )
    })?;
    let properties = unica_xml_format::read::child_element(object, "Properties");
    let value = match operation {
        MetaEditOperation::SetOwnerFillingValue { .. } => serde_json::json!({
            "FillFromFillingValue": crate::owner_filling::observe(xml)?.0
        }),
        MetaEditOperation::AddHelp { lang } => serde_json::json!({"lang": lang}),
        MetaEditOperation::SetProperties { values } => {
            let observed = super::info::typed_properties(properties, kind);
            let mut selected = JsonMap::new();
            for (key, _) in values.entries() {
                let public_key = serde_json::to_value(key)
                    .ok()
                    .and_then(|value| value.as_str().map(str::to_string))
                    .ok_or_else(|| {
                        typed_diagnostic(
                            MetaDiagnosticCode::ProviderUnavailable,
                            "metadata property name cannot be normalized",
                            Some("values"),
                        )
                    })?;
                if *key == MetaPropertyKey::Type {
                    let properties = properties.ok_or_else(|| {
                        typed_diagnostic(
                            MetaDiagnosticCode::ProviderUnavailable,
                            "metadata Type has no Properties",
                            Some("values.Type"),
                        )
                    })?;
                    let observed_type =
                        super::info_projection::parse_observed_metadata_type_node(properties)?;
                    selected.insert(
                        public_key,
                        serde_json::to_value(observed_type).map_err(|_| {
                            typed_diagnostic(
                                MetaDiagnosticCode::ProviderUnavailable,
                                "metadata Type cannot be normalized",
                                Some("values.Type"),
                            )
                        })?,
                    );
                    continue;
                }
                if key.is_localized() {
                    let properties = properties.ok_or_else(|| {
                        synonym_update_error(format!("metadata {public_key} has no Properties"))
                    })?;
                    let value = super::info_projection::localized_property_as_nstr(
                        properties,
                        kind.as_str(),
                        &public_key,
                    )
                    .map_err(synonym_update_error)?
                    .unwrap_or_default();
                    selected.insert(public_key, Value::String(value));
                    continue;
                }
                let property = observed
                    .iter()
                    .find(|property| property.key == public_key)
                    .ok_or_else(|| {
                        typed_diagnostic(
                            MetaDiagnosticCode::ProviderUnavailable,
                            "metadata property is unavailable for semantic effect",
                            Some("values"),
                        )
                    })?;
                selected.insert(
                    public_key,
                    serde_json::to_value(&property.value).map_err(|_| {
                        typed_diagnostic(
                            MetaDiagnosticCode::ProviderUnavailable,
                            "metadata property value cannot be normalized",
                            Some("values"),
                        )
                    })?,
                );
            }
            Value::Object(selected)
        }
        MetaEditOperation::Add {
            collection,
            scope,
            elements,
        } => typed_collection_effect_value(
            xml,
            object,
            *collection,
            scope.as_ref(),
            elements.iter().map(|element| element.name.as_str()),
            &target,
            false,
        )?,
        MetaEditOperation::Update {
            collection,
            scope,
            elements,
        } => {
            let value = typed_collection_effect_value(
                xml,
                object,
                *collection,
                scope.as_ref(),
                elements.iter().map(|element| {
                    if after {
                        element.new_name.as_deref().unwrap_or(&element.name)
                    } else {
                        &element.name
                    }
                }),
                &target,
                elements.iter().any(|element| element.tool_tip.is_some()),
            )?;
            if elements
                .iter()
                .any(|element| element.type_reduction_mode.is_some())
            {
                crate::dimension_reduction::effect(
                    xml,
                    object,
                    value,
                    &elements
                        .iter()
                        .filter(|element| element.type_reduction_mode.is_some())
                        .map(|element| {
                            if after {
                                element.new_name.as_deref().unwrap_or(&element.name)
                            } else {
                                &element.name
                            }
                        })
                        .collect::<Vec<_>>(),
                )?
            } else {
                value
            }
        }
        MetaEditOperation::Remove {
            collection,
            scope,
            names,
        } => typed_collection_effect_value(
            xml,
            object,
            *collection,
            scope.as_ref(),
            names.iter().map(String::as_str),
            &target,
            false,
        )?,
        MetaEditOperation::Copy {
            collection,
            scope,
            new_name,
            ..
        } => typed_collection_effect_value(
            xml,
            object,
            *collection,
            scope.as_ref(),
            std::iter::once(new_name.as_str()),
            &target,
            false,
        )?,
        MetaEditOperation::EditRelations { relation, .. } => {
            let mut diagnostics = Vec::new();
            let relations = super::info::typed_relations(
                &document,
                properties,
                kind,
                &target,
                &mut diagnostics,
            );
            if let Some(diagnostic) = diagnostics.into_iter().next() {
                return Err(diagnostic);
            }
            match relation {
                MetaRelation::Owners => serde_json::to_value(relations.owners),
                MetaRelation::RegisterRecords => serde_json::to_value(relations.register_records),
                MetaRelation::BasedOn => serde_json::to_value(relations.based_on),
                MetaRelation::InputByString => serde_json::to_value(relations.input_by_string),
                MetaRelation::Source => serde_json::to_value(relations.source),
            }
            .map_err(|_| {
                typed_diagnostic(
                    MetaDiagnosticCode::ProviderUnavailable,
                    "metadata relations cannot be normalized",
                    Some("relation"),
                )
            })?
        }
        MetaEditOperation::AddPredefinedItems { .. }
        | MetaEditOperation::UpdatePredefinedItems { .. }
        | MetaEditOperation::RemovePredefinedItems { .. } => {
            return Err(typed_diagnostic(
                MetaDiagnosticCode::ProviderUnavailable,
                "predefined effects are projected by the predefined resource writer",
                None,
            ))
        }
    };
    Ok(Some(value))
}
pub fn typed_collection_effect_value<'a>(
    xml: &str,
    object: roxmltree::Node<'a, 'a>,
    collection: MetaCollection,
    scope: Option<&unica_metadata::MetaScope>,
    names: impl Iterator<Item = &'a str>,
    target: &MetadataAddress,
    include_tool_tip: bool,
) -> Result<Value, MetaDiagnostic> {
    let top = unica_xml_format::read::child_element(object, "ChildObjects");
    let parent = if let Some(scope) = scope {
        let section =
            meta_edit_find_tabular_section(object, &scope.tabular_section).ok_or_else(|| {
                typed_diagnostic(
                    MetaDiagnosticCode::TargetNotFound,
                    "metadata effect scope was not found",
                    Some("scope"),
                )
            })?;
        unica_xml_format::read::child_element(section, "ChildObjects")
    } else {
        top
    };
    let requested = names.collect::<Vec<_>>();
    let mut diagnostics = Vec::new();
    let elements = super::info::typed_elements_with_diagnostics(
        xml,
        parent,
        collection_tag(collection),
        collection == MetaCollection::TabularSections,
        "effect",
        target,
        &mut diagnostics,
    );
    if let Some(diagnostic) = diagnostics
        .into_iter()
        .find(|diagnostic| diagnostic.severity == unica_metadata::MetaDiagnosticSeverity::Error)
    {
        return Err(diagnostic);
    }
    let selected = elements
        .into_iter()
        .filter(|element| {
            requested
                .iter()
                .any(|requested| metadata_name_eq(element.name.as_str(), requested))
        })
        .collect::<Vec<_>>();
    if selected.len() != requested.len() {
        return Err(typed_diagnostic(
            MetaDiagnosticCode::ProviderUnavailable,
            "metadata element is unavailable for semantic effect",
            Some("elements"),
        ));
    }
    let tool_tips = if include_tool_tip {
        selected
            .iter()
            .map(|element| {
                let properties = parent
                    .into_iter()
                    .flat_map(|node| unica_xml_format::read::child_elements(node, "Attribute"))
                    .find(|node| {
                        meta_edit_child_object_name(*node)
                            .is_some_and(|name| metadata_name_eq(&name, &element.name))
                    })
                    .and_then(|node| unica_xml_format::read::child_element(node, "Properties"))
                    .ok_or_else(|| {
                        localized_update_error("toolTip", "attribute has no Properties".into())
                    })?;
                crate::info_projection::localized_property_as_nstr(
                    properties,
                    "Attribute",
                    "ToolTip",
                )
                .map_err(|message| localized_update_error("toolTip", message))
            })
            .collect::<Result<Vec<_>, _>>()?
    } else {
        Vec::new()
    };
    let mut effect = serde_json::to_value(selected).map_err(|_| {
        typed_diagnostic(
            MetaDiagnosticCode::ProviderUnavailable,
            "metadata elements cannot be normalized",
            Some("elements"),
        )
    })?;
    if let Some(rows) = effect.as_array_mut() {
        for (row, value) in rows.iter_mut().zip(tool_tips) {
            row["toolTip"] = serde_json::json!(value.unwrap_or_default());
        }
    }
    Ok(effect)
}
pub fn apply_typed_operation<F>(
    xml_text: &mut String,
    operation: &MetaEditOperation,
    counts: &mut MetaEditCounts,
    lang: &str,
    next_uuid: &mut F,
) -> Result<(), MetaDiagnostic>
where
    F: FnMut() -> String,
{
    let (object_kind, object_name) = meta_edit_object_identity(xml_text).map_err(|_| {
        typed_diagnostic(
            MetaDiagnosticCode::ProviderUnavailable,
            "metadata descriptor identity is unavailable",
            None,
        )
    })?;
    let owner_kind = typed_operation_profile(&object_kind, operation).ok_or_else(|| {
        typed_diagnostic(
            MetaDiagnosticCode::UnsupportedKind,
            format!("metadata kind `{object_kind}` has no typed operation profile"),
            None,
        )
    })?;
    let owner =
        MetadataAddress::parse_logical(&format!("{object_kind}.{object_name}")).map_err(|_| {
            typed_diagnostic(
                MetaDiagnosticCode::ProviderUnavailable,
                "metadata descriptor identity is not a canonical logical address",
                None,
            )
        })?;
    validate_metadata_operation_capabilities(owner_kind, &owner, operation)?;
    match operation {
        // ADR-0072: справка живёт рядом с дескриптором, сам текст дескриптора
        // не меняется; файлы планирует `help_facet` из того же построения
        // post-image.
        MetaEditOperation::AddHelp { .. } => {
            counts.added += 1;
        }
        MetaEditOperation::SetOwnerFillingValue { enabled } => {
            crate::owner_filling::apply(xml_text, *enabled)?;
            counts.modified += 1;
        }
        MetaEditOperation::SetProperties { values } => {
            apply_typed_properties(xml_text, values, lang)?;
            counts.modified += values.entries().len();
        }
        MetaEditOperation::Add {
            collection,
            scope,
            elements,
        } => {
            ensure_typed_scope_exists(
                xml_text,
                scope.as_ref().map(|scope| scope.tabular_section.as_str()),
            )?;
            for (index, element) in elements.iter().enumerate() {
                add_typed_element(
                    xml_text,
                    owner_kind.as_str(),
                    &object_name,
                    *collection,
                    scope.as_ref().map(|scope| scope.tabular_section.as_str()),
                    element,
                    lang,
                    next_uuid,
                )
                .map_err(|diagnostic| qualify_element_diagnostic(diagnostic, index))?;
                counts.added += 1;
            }
        }
        MetaEditOperation::Update {
            collection,
            scope,
            elements,
        } => {
            ensure_typed_scope_exists(
                xml_text,
                scope.as_ref().map(|scope| scope.tabular_section.as_str()),
            )?;
            for (index, element) in elements.iter().enumerate() {
                update_typed_element(
                    xml_text,
                    *collection,
                    scope.as_ref().map(|scope| scope.tabular_section.as_str()),
                    element,
                )
                .map_err(|diagnostic| qualify_element_diagnostic(diagnostic, index))?;
                counts.modified += 1;
            }
        }
        MetaEditOperation::Remove {
            collection,
            scope,
            names,
        } => {
            ensure_typed_scope_exists(
                xml_text,
                scope.as_ref().map(|scope| scope.tabular_section.as_str()),
            )?;
            for (index, name) in names.iter().enumerate() {
                remove_typed_element(
                    xml_text,
                    *collection,
                    scope.as_ref().map(|scope| scope.tabular_section.as_str()),
                    name,
                )
                .map_err(|mut diagnostic| {
                    diagnostic.field = Some(format!("names[{index}]"));
                    diagnostic
                })?;
                counts.removed += 1;
            }
        }
        MetaEditOperation::Copy {
            collection,
            scope,
            name,
            new_name,
        } => {
            let section = scope.as_ref().map(|scope| scope.tabular_section.as_str());
            ensure_typed_scope_exists(xml_text, section)?;
            copy_typed_element(
                xml_text,
                &object_kind,
                &object_name,
                *collection,
                section,
                name,
                new_name,
                next_uuid,
            )?;
            counts.added += 1;
        }
        MetaEditOperation::EditRelations {
            relation,
            mode,
            targets,
        } => {
            apply_typed_relations(xml_text, *relation, *mode, targets)?;
            counts.modified += 1;
        }
        MetaEditOperation::AddPredefinedItems { .. }
        | MetaEditOperation::UpdatePredefinedItems { .. }
        | MetaEditOperation::RemovePredefinedItems { .. } => {
            unreachable!("predefined operations are applied by their companion-resource writer")
        }
    }
    Ok(())
}
pub fn qualify_element_diagnostic(mut diagnostic: MetaDiagnostic, index: usize) -> MetaDiagnostic {
    diagnostic.field = Some(match diagnostic.field.take() {
        Some(field) if field.starts_with("scope") || field.starts_with("collection") => field,
        Some(field) => format!("elements[{index}].{field}"),
        None => format!("elements[{index}]"),
    });
    diagnostic
}
pub fn ensure_typed_scope_exists(
    xml_text: &str,
    scope: Option<&str>,
) -> Result<(), MetaDiagnostic> {
    let Some(scope) = scope else {
        return Ok(());
    };
    let document = Document::parse(xml_text.trim_start_matches('\u{feff}')).map_err(|_| {
        typed_diagnostic(
            MetaDiagnosticCode::ProviderUnavailable,
            "metadata descriptor is not valid XML",
            None,
        )
    })?;
    let object = meta_edit_object_node(&document).map_err(|_| {
        typed_diagnostic(
            MetaDiagnosticCode::ProviderUnavailable,
            "metadata object is unavailable",
            None,
        )
    })?;
    let section = find_unique_tabular_section(object, scope).map_err(|message| {
        typed_diagnostic(MetaDiagnosticCode::InvalidArguments, message, Some("at"))
    })?;
    if section.is_some() {
        Ok(())
    } else {
        Err(typed_diagnostic(
            MetaDiagnosticCode::TargetNotFound,
            "tabular section scope was not found",
            Some("scope.tabularSection"),
        ))
    }
}
pub fn typed_diagnostic(
    code: MetaDiagnosticCode,
    message: impl Into<String>,
    field: Option<&str>,
) -> MetaDiagnostic {
    let diagnostic = MetaDiagnostic::error(code, message);
    match field {
        Some(field) => diagnostic.with_field(field),
        None => diagnostic,
    }
}
pub fn apply_typed_properties(
    xml_text: &mut String,
    changes: &unica_metadata::MetaPropertyChanges,
    lang: &str,
) -> Result<(), MetaDiagnostic> {
    let parsed_body = xml_text.trim_start_matches('\u{feff}');
    let prefix_len = xml_text.len() - parsed_body.len();
    let doc = Document::parse(parsed_body).map_err(|_| {
        typed_diagnostic(
            MetaDiagnosticCode::ProviderUnavailable,
            "metadata descriptor is not valid XML",
            None,
        )
    })?;
    let object = meta_edit_object_node(&doc).map_err(|_| {
        typed_diagnostic(
            MetaDiagnosticCode::ProviderUnavailable,
            "metadata descriptor object is unavailable",
            None,
        )
    })?;
    let changes_key = changes
        .entries()
        .iter()
        .any(|(key, _)| *key == MetaPropertyKey::Key);
    let external_kind = match object.tag_name().name() {
        "ExternalDataProcessor" => Some(MetadataKind::DataProcessor),
        "ExternalReport" => Some(MetadataKind::Report),
        _ => None,
    };
    let properties = if external_kind.is_some() {
        direct_member_field(object, "Properties")
            .map_err(|error| localized_update_error("values", error))?
            .ok_or_else(|| {
                localized_update_error("values", "missing descriptor Properties".into())
            })?
    } else if changes_key {
        super::scheduled_job_key::properties(object)?
    } else {
        unica_xml_format::read::child_element(object, "Properties").ok_or_else(|| {
            typed_diagnostic(
                MetaDiagnosticCode::ProviderUnavailable,
                "metadata descriptor has no Properties",
                None,
            )
        })?
    };
    if external_kind.is_some() {
        let name = direct_member_field(properties, "Name")
            .map_err(|error| localized_update_error("at", error))?
            .ok_or_else(|| localized_update_error("at", "missing descriptor Name".into()))?;
        if name.children().any(|n| n.is_element()) {
            return Err(localized_update_error(
                "at",
                "invalid descriptor Name".into(),
            ));
        }
    }
    let kind = external_kind
        .or_else(|| MetadataKind::parse(object.tag_name().name()).ok())
        .ok_or_else(|| {
            typed_diagnostic(
                MetaDiagnosticCode::ProviderUnavailable,
                "metadata descriptor kind is unavailable",
                None,
            )
        })?;
    let previous_type = if changes
        .entries()
        .iter()
        .any(|(key, _)| *key == MetaPropertyKey::Type)
    {
        let observed = super::info_projection::parse_observed_metadata_type_node(properties)?;
        // Recognition of object/record-set types must not introduce a new write
        // capability. Legacy Characteristic/TypeId can still be explicitly
        // replaced by a complete supported type without narrowing the old one.
        if observed.variants.iter().any(|variant| {
            matches!(
                variant,
                ObservedMetadataTypeVariant::Object { .. }
                    | ObservedMetadataTypeVariant::RecordSet { .. }
            )
        }) {
            return Err(typed_diagnostic(
                MetaDiagnosticCode::InvalidArguments,
                "existing metadata type is outside the public mutation algebra",
                Some("values.Type"),
            ));
        }
        Some(observed)
    } else {
        None
    };
    let range = properties.range();
    let mut text = parsed_body[range.clone()].to_string();
    let indent = meta_edit_property_child_indent(&text);
    let mut replacements = Vec::new();
    for (key, value) in changes.entries() {
        let spec = METADATA_PROPERTY_SPECS
            .iter()
            .find(|spec| spec.key == *key && spec.allowed_kinds.contains(&kind))
            .ok_or_else(|| {
                typed_diagnostic(
                    MetaDiagnosticCode::ProviderUnavailable,
                    "metadata property registry is unavailable for this kind",
                    Some("values"),
                )
            })?;
        if *key == MetaPropertyKey::EditType {
            let (field, observed) =
                crate::edit_type::existing(object, kind).map_err(|message| {
                    typed_diagnostic(
                        MetaDiagnosticCode::ProviderUnavailable,
                        message,
                        Some("values.EditType"),
                    )
                })?;
            let MetaPropertyValue::String(value) = value else {
                unreachable!("the EditType profile proved a string enumeration")
            };
            if observed == *value {
                continue;
            }
            let replacement =
                crate::edit_type::replacement(parsed_body, field, value).map_err(|message| {
                    typed_diagnostic(
                        MetaDiagnosticCode::ProviderUnavailable,
                        message,
                        Some("values.EditType"),
                    )
                })?;
            let field_range = field.range();
            replacements.push((
                field_range.start - range.start..field_range.end - range.start,
                replacement,
            ));
            continue;
        }
        let tag = spec.xml_name;
        let property = if external_kind.is_some() {
            if !matches!(key, MetaPropertyKey::Comment | MetaPropertyKey::Synonym) {
                return Err(localized_update_error(
                    "values",
                    format!("unsupported external property {tag}"),
                ));
            }
            direct_member_field(properties, tag)
                .map_err(|error| localized_update_error("values", error))?
                .ok_or_else(|| {
                    localized_update_error("values", format!("missing property {tag}"))
                })?
        } else if *key == MetaPropertyKey::Key {
            let (node, previous) = super::scheduled_job_key::leaf(properties)?;
            if matches!(value, MetaPropertyValue::String(next) if next == &previous) {
                continue;
            }
            node
        } else {
            let property = if *key == MetaPropertyKey::RegisterType {
                super::info_projection::direct_meta_info_property(properties, kind.as_str(), tag)
                    .map_err(|error| {
                        typed_diagnostic(error.code, error.message, Some("values.RegisterType"))
                    })?
            } else {
                unica_xml_format::read::child_element(properties, tag)
            };
            property.ok_or_else(|| {
                typed_diagnostic(
                    MetaDiagnosticCode::InvalidArguments,
                    format!("property `{tag}` is not present on this metadata object"),
                    Some("values"),
                )
            })?
        };
        if *key == MetaPropertyKey::DataHistory {
            let same_name_count = properties
                .children()
                .filter(|node| node.is_element() && node.tag_name().name() == tag)
                .count();
            let observed: String = property
                .children()
                .filter(|node| node.is_text())
                .filter_map(|node| node.text())
                .collect();
            if same_name_count != 1
                || property.tag_name().namespace() != Some("http://v8.1c.ru/8.3/MDClasses")
                || property.attributes().len() != 0
                || property.children().any(|node| node.is_element())
                || !spec.enum_values.contains(&observed.as_str())
            {
                return Err(typed_diagnostic(
                    MetaDiagnosticCode::InvalidArguments,
                    "existing DataHistory is damaged; restore a confirmed valid source before changing it",
                    Some("values.DataHistory"),
                ));
            }
        }
        let history_value = match (key, value) {
            (MetaPropertyKey::DataHistory, MetaPropertyValue::String(value)) => Some(value.clone()),
            (
                MetaPropertyKey::UpdateDataHistoryImmediatelyAfterWrite
                | MetaPropertyKey::ExecuteAfterWriteDataHistoryVersionProcessing,
                MetaPropertyValue::Boolean(value),
            ) => Some(value.to_string()),
            _ => None,
        };
        if let Some(value) = history_value {
            let observed: String = property
                .children()
                .filter(|node| node.is_text())
                .filter_map(|node| node.text())
                .collect();
            if *key != MetaPropertyKey::DataHistory
                && (properties
                    .children()
                    .filter(|node| node.is_element() && node.tag_name().name() == tag)
                    .count()
                    != 1
                    || property.tag_name().namespace() != Some("http://v8.1c.ru/8.3/MDClasses")
                    || property.attributes().len() != 0
                    || property.children().any(|node| node.is_element())
                    || !matches!(observed.as_str(), "true" | "false"))
            {
                return Err(typed_diagnostic(
                    MetaDiagnosticCode::InvalidArguments,
                    format!("existing {tag} is damaged; restore a confirmed valid source before changing it"),
                    Some(&format!("values.{tag}")),
                ));
            }
            if observed != value {
                // Preserve the qualified history element and its namespace bindings.
                let raw = &parsed_body[property.range()];
                let mut quote = None;
                let content_start = raw
                    .bytes()
                    .enumerate()
                    .find_map(|(index, byte)| {
                        if let Some(delimiter) = quote {
                            if byte == delimiter {
                                quote = None;
                            }
                        } else if matches!(byte, b'\'' | b'"') {
                            quote = Some(byte);
                        } else if byte == b'>' {
                            return Some(index + 1);
                        }
                        None
                    })
                    .expect("parsed opening tag");
                let content_end = raw
                    .rfind("</")
                    .expect("nonempty history scalar closing tag");
                let replacement =
                    format!("{}{}{}", &raw[..content_start], value, &raw[content_end..]);
                let property_range = property.range();
                replacements.push((
                    property_range.start - range.start..property_range.end - range.start,
                    replacement,
                ));
            }
            continue;
        }
        if spec.in_place(kind) {
            let same_name_count = properties
                .children()
                .filter(|node| node.is_element() && node.tag_name().name() == tag)
                .count();
            let observed: String = property
                .children()
                .filter(|node| node.is_text())
                .filter_map(|node| node.text())
                .collect();
            if same_name_count != 1
                || property.tag_name().namespace() != Some("http://v8.1c.ru/8.3/MDClasses")
                || property.attributes().len() != 0
                || property.children().any(|node| node.is_element())
                || !spec.enum_values.contains(&observed.as_str())
            {
                return Err(typed_diagnostic(MetaDiagnosticCode::InvalidArguments, format!("existing {tag} is damaged; restore a confirmed valid source before changing it"), Some(&format!("values.{tag}"))));
            }
            if let MetaPropertyValue::String(value) = value {
                if observed != *value {
                    // Keep the original qualified element and its namespace
                    // declarations; only the confirmed scalar content changes.
                    let raw = &parsed_body[property.range()];
                    let mut quote = None;
                    let content_start = raw
                        .bytes()
                        .enumerate()
                        .find_map(|(index, byte)| {
                            if let Some(delimiter) = quote {
                                if byte == delimiter {
                                    quote = None;
                                }
                            } else if matches!(byte, b'\'' | b'"') {
                                quote = Some(byte);
                            } else if byte == b'>' {
                                return Some(index + 1);
                            }
                            None
                        })
                        .expect("parsed opening tag");
                    let content_end = raw.rfind("</").expect("nonempty enum closing tag");
                    let replacement =
                        format!("{}{}{}", &raw[..content_start], value, &raw[content_end..]);
                    let property_range = property.range();
                    replacements.push((
                        property_range.start - range.start..property_range.end - range.start,
                        replacement,
                    ));
                }
                continue;
            }
        }
        if let (MetaPropertyKey::RegisterType, MetaPropertyValue::String(value)) = (key, value) {
            if let Some((attributes, replacement)) =
                accumulation_register_attributes_for_type(parsed_body, properties, value)
            {
                replacements.push((
                    attributes.start - range.start..attributes.end - range.start,
                    replacement,
                ));
            }
        }
        // The written element keeps the owner's qualified name and its own
        // namespace declarations, so a prefixed descriptor stays in MDClasses.
        let (opening, qname) = scalar_element_shell(&parsed_body[property.range()]);
        let replacement = match (key, value) {
            (MetaPropertyKey::CodeType, MetaPropertyValue::String(value))
                if kind == MetadataKind::ChartOfCalculationTypes
                    && matches!(
                        super::info_projection::observe_meta_info_property(properties, kind, tag),
                        Ok(Some(MetaInfoPropertyValue::String(current))) if current == *value
                    ) =>
            {
                // An equivalent mode preserves its lexical bytes and does not
                // turn a no-op into a change requiring companion validation.
                continue;
            }
            (MetaPropertyKey::Type, MetaPropertyValue::Type(metadata_type)) => {
                if previous_type
                    .as_ref()
                    .and_then(|observed| MetadataType::try_from(observed.clone()).ok())
                    .as_ref()
                    == Some(metadata_type)
                {
                    continue;
                }
                let mut lines = Vec::new();
                emit_meta_typed_value_type(&mut lines, &indent, metadata_type);
                // The replacement owns these QName bindings even when the
                // original descriptor uses aliases or shadows canonical names.
                lines[0] = format!(
                    r#"{indent}<Type xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:v8="http://v8.1c.ru/8.1/data/core" xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:cfg="http://v8.1c.ru/8.1/data/enterprise/current-config">"#
                );
                lines.join("\n")
            }
            (_, MetaPropertyValue::Type(_)) => {
                return Err(typed_diagnostic(
                    MetaDiagnosticCode::InvalidArguments,
                    "structured Type is only a Constant Type property",
                    Some("values.Type"),
                ))
            }
            (key, MetaPropertyValue::String(value)) if key.is_localized() => {
                unica_xml_format::localized::replace_language_value(
                    parsed_body,
                    property,
                    &indent,
                    lang,
                    value,
                )
            }
            (MetaPropertyKey::Key, MetaPropertyValue::String(value)) => {
                // XML readers normalize literal CR; references preserve the requested value.
                let escaped = unica_xml_format::text::escape_xml(value).replace('\r', "&#13;");
                if value.is_empty() {
                    format!("{indent}{opening}/>")
                } else {
                    format!("{indent}{opening}>{escaped}</{qname}>")
                }
            }
            (key, MetaPropertyValue::Localized(items)) if key.is_localized() => {
                let values = items
                    .iter()
                    .map(|item| (item.language.clone(), item.content.clone()))
                    .collect::<Vec<_>>();
                unica_xml_format::localized::replace_language_values(
                    parsed_body,
                    property,
                    &indent,
                    &values,
                )
            }
            (_, MetaPropertyValue::Localized(_)) => {
                return Err(typed_diagnostic(
                    MetaDiagnosticCode::InvalidArguments,
                    format!("property `{tag}` takes a single text value"),
                    Some("values"),
                ))
            }
            (MetaPropertyKey::Comment, MetaPropertyValue::String(value)) if value.is_empty() => {
                format!("{indent}{opening}/>")
            }
            // Чтение XML нормализует литеральный CR; ссылка сохраняет
            // переводы строк комментария такими, какими их передали.
            (MetaPropertyKey::Comment, MetaPropertyValue::String(value)) => {
                format!(
                    "{indent}{opening}>{}</{qname}>",
                    unica_xml_format::text::escape_xml(value).replace('\r', "&#13;")
                )
            }
            (_, MetaPropertyValue::String(value)) => {
                format!(
                    "{indent}{opening}>{}</{qname}>",
                    unica_xml_format::text::escape_xml(value)
                )
            }
            (_, MetaPropertyValue::Boolean(value)) => {
                format!("{indent}{opening}>{value}</{qname}>")
            }
            (_, MetaPropertyValue::UnsignedInteger(value)) => {
                format!("{indent}{opening}>{value}</{qname}>")
            }
        };
        let property_range = property.range();
        replacements.push((
            property_range.start - range.start..property_range.end - range.start,
            replacement.trim_start().to_string(),
        ));
    }
    // XML node ranges include nested elements with the same local name.
    // Apply from the end so earlier replacements keep their original offsets.
    replacements.sort_by_key(|(range, _)| std::cmp::Reverse(range.start));
    for (property_range, replacement) in replacements {
        text.replace_range(property_range, &replacement);
    }
    drop(doc);
    xml_text.replace_range(range.start + prefix_len..range.end + prefix_len, &text);
    Ok(())
}

fn accumulation_register_attributes_for_type(
    xml: &str,
    properties: roxmltree::Node<'_, '_>,
    register_type: &str,
) -> Option<(std::ops::Range<usize>, String)> {
    use crate::validation_context::READABLE_NS;
    use unica_xml_format::read::{child_element_in_namespace, child_elements_in_namespace};

    // An omitted collection delegates standard attributes to the platform.
    let attributes = child_element_in_namespace(properties, "StandardAttributes", MD_CLASSES_NS)?;
    let members = child_elements_in_namespace(attributes, "StandardAttribute", READABLE_NS);
    let record_types = members
        .iter()
        .filter(|member| member.attribute("name") == Some("RecordType"))
        .collect::<Vec<_>>();
    let range = attributes.range();
    if register_type == "Turnovers" && !record_types.is_empty() {
        let mut text = xml[range.clone()].to_owned();
        for member in record_types.into_iter().rev() {
            let member = member.range();
            let mut local = member.start - range.start..member.end - range.start;
            // Remove the padding only when the element occupies its own line.
            if let Some(separator) = standard_attribute_line_separator(&text, local.start) {
                let tail = text[local.end..].trim_start_matches([' ', '\t']);
                if tail.starts_with(['\r', '\n']) {
                    local.start -= separator.trim_start_matches(['\r', '\n']).len();
                    local.end =
                        text.len() - tail.len() + if tail.starts_with("\r\n") { 2 } else { 1 };
                }
            }
            text.replace_range(local, "");
        }
        return Some((range, text));
    }
    if register_type != "Balance" || !record_types.is_empty() {
        return None;
    }

    let offset = members.first()?.range().start;
    let separator = standard_attribute_line_separator(xml, offset).unwrap_or_default();
    let indent = separator.trim_start_matches(['\r', '\n']);
    let mut lines = Vec::new();
    emit_meta_standard_attribute(&mut lines, indent, "AccumulationRegister", "RecordType");
    for (prefix, uri) in [
        ("xr", READABLE_NS),
        ("xsi", "http://www.w3.org/2001/XMLSchema-instance"),
    ] {
        if attributes.lookup_namespace_uri(Some(prefix)) != Some(uri) {
            let opening = &mut lines[0];
            opening.insert_str(opening.len() - 1, &format!(r#" xmlns:{prefix}="{uri}""#));
        }
    }
    let insertion = if separator.is_empty() {
        lines.iter().map(|line| line.trim_start()).collect()
    } else {
        let newline = separator.trim_end_matches([' ', '\t']);
        format!("{}{separator}", lines.join(newline).trim_start())
    };
    let mut text = xml[range.clone()].to_owned();
    text.insert_str(offset - range.start, &insertion);
    Some((range, text))
}

fn standard_attribute_line_separator(xml: &str, offset: usize) -> Option<&str> {
    let before = &xml[..offset];
    let line_end = before.rfind(['\r', '\n'])?;
    let indent = &before[line_end + 1..];
    if !indent.bytes().all(|byte| matches!(byte, b' ' | b'\t')) {
        return None;
    }
    let newline_width = if before[..=line_end].ends_with("\r\n") {
        2
    } else {
        1
    };
    Some(&before[line_end + 1 - newline_width..])
}

/// Closes the `Properties` of a new `tag` child with the properties the
/// export format of its object adds (INV.SOURCE.WRITABLE-PROFILE).
fn append_format_child_properties(object_xml: &str, tag: &str, lines: &mut Vec<String>) {
    let version = crate::dialect::root_version::of_set(object_xml);
    let added = (crate::dialect::for_version(Some(&version)).added_child_properties)(tag);
    let Some(close) = lines.iter().position(|line| line.trim() == "</Properties>") else {
        return;
    };
    let line = &lines[close];
    let indent = format!("{}\t", &line[..line.len() - line.trim_start().len()]);
    for (offset, property) in added.iter().enumerate() {
        lines.insert(close + offset, format!("{indent}{property}"));
    }
}

pub fn collection_tag(collection: MetaCollection) -> &'static str {
    match collection {
        MetaCollection::Attributes => "Attribute",
        MetaCollection::TabularSections => "TabularSection",
        MetaCollection::Dimensions => "Dimension",
        MetaCollection::Resources => "Resource",
        MetaCollection::EnumValues => "EnumValue",
        MetaCollection::Columns => "Column",
        MetaCollection::Forms => "Form",
        MetaCollection::Templates => "Template",
        MetaCollection::Commands => "Command",
        MetaCollection::PredefinedItems => {
            unreachable!("predefined items are not descriptor child objects")
        }
    }
}
#[allow(clippy::too_many_arguments)]
pub fn add_typed_element<F>(
    xml_text: &mut String,
    object_kind: &str,
    object_name: &str,
    collection: MetaCollection,
    scope: Option<&str>,
    element: &MetaElementDefinition,
    lang: &str,
    next_uuid: &mut F,
) -> Result<(), MetaDiagnostic>
where
    F: FnMut() -> String,
{
    if !unica_metadata::identifier::is_1c_identifier(&element.name) {
        return Err(typed_diagnostic(
            MetaDiagnosticCode::InvalidArguments,
            "metadata element name is invalid",
            Some("name"),
        ));
    }
    let tag = collection_tag(collection);
    ensure_typed_name_free(xml_text, tag, scope, &element.name)?;
    let position = typed_insert_position(element.position.as_ref());
    let mut lines = render_typed_element(
        object_kind,
        object_name,
        collection,
        scope.is_some(),
        element,
        lang,
        next_uuid,
    )?;
    if matches!(
        collection,
        MetaCollection::Dimensions | MetaCollection::Resources
    ) {
        inherit_unspecified_register_settings(
            xml_text,
            tag,
            &mut lines,
            element.indexing.is_some(),
        );
    }
    append_format_child_properties(xml_text, tag, &mut lines);
    let lines = lines;
    let result = match scope {
        Some(section) => meta_edit_insert_tabular_child_object_with_position(
            xml_text, section, tag, &position, &lines,
        ),
        None => meta_edit_insert_top_child_object_with_position(xml_text, tag, &position, &lines),
    };
    result.map_err(|_| {
        let field = if element.position.is_some() {
            "position"
        } else if scope.is_some() {
            "scope"
        } else {
            "position"
        };
        typed_diagnostic(
            MetaDiagnosticCode::TargetNotFound,
            "metadata position or scope target was not found",
            Some(field),
        )
    })
}
pub fn typed_insert_position(position: Option<&MetaPosition>) -> MetaEditInsertPosition {
    position.map_or_else(MetaEditInsertPosition::default, |position| {
        MetaEditInsertPosition {
            before: position.before.clone(),
            after: position.after.clone(),
        }
    })
}
pub fn ensure_typed_name_free(
    xml_text: &str,
    tag: &str,
    scope: Option<&str>,
    name: &str,
) -> Result<(), MetaDiagnostic> {
    let result = match scope {
        Some(section) => meta_edit_ensure_tabular_child_name_free(xml_text, section, tag, name),
        None => meta_edit_ensure_top_child_name_free(xml_text, tag, name),
    };
    result.map_err(|message| {
        if message.contains("already exists") {
            typed_diagnostic(MetaDiagnosticCode::AlreadyExists, message, Some("name"))
        } else {
            typed_diagnostic(
                MetaDiagnosticCode::TargetNotFound,
                "metadata element identity is not available",
                Some("name"),
            )
        }
    })
}
/// Settings a new register field takes from the fields already in the register.
///
/// There is no single platform value to default to: a 8.3.27 vendor dump has
/// 2169 of 2490 information-register resources on `Use`/`Use`, 139 on
/// `DontUse`/`Use`, and 42 registers that disagree inside themselves. So the
/// value is inherited only where every sibling of the same tag already agrees,
/// and the template default stands otherwise. What #323 reported is the case
/// where the siblings do agree and the new field silently did not join them.
const INHERITED_REGISTER_FIELD_SETTINGS: &[&str] = &["Indexing", "FullTextSearch", "DataHistory"];
pub fn inherit_register_field_settings(xml: &str, tag: &str, rendered: &mut [String]) {
    inherit_unspecified_register_settings(xml, tag, rendered, false);
}

fn inherit_unspecified_register_settings(
    xml: &str,
    tag: &str,
    rendered: &mut [String],
    explicit_indexing: bool,
) {
    for property in INHERITED_REGISTER_FIELD_SETTINGS {
        if explicit_indexing && *property == "Indexing" {
            continue;
        }
        let Some(agreed) = agreed_sibling_setting(xml, tag, property) else {
            continue;
        };
        let open = format!("<{property}>");
        let close = format!("</{property}>");
        for line in rendered.iter_mut() {
            let Some(current) = element_text_between(line, &open, &close) else {
                continue;
            };
            if current != agreed {
                *line = line.replace(
                    &format!("{open}{current}{close}"),
                    &format!("{open}{agreed}{close}"),
                );
            }
        }
    }
}
/// The value every existing `<tag>` carries for `property`, or `None` when
/// there is no sibling or the siblings disagree.
pub fn agreed_sibling_setting(xml: &str, tag: &str, property: &str) -> Option<String> {
    let open_tag = format!("<{tag} uuid=");
    let close_tag = format!("</{tag}>");
    let open = format!("<{property}>");
    let close = format!("</{property}>");
    let mut agreed: Option<String> = None;
    let mut rest = xml;
    while let Some(start) = rest.find(&open_tag) {
        let block = &rest[start..];
        let end = block.find(&close_tag)?;
        let value = element_text_between(&block[..end], &open, &close)?;
        match &agreed {
            Some(seen) if seen != &value => return None,
            Some(_) => {}
            None => agreed = Some(value),
        }
        rest = &block[end + close_tag.len()..];
    }
    agreed
}
pub fn element_text_between(haystack: &str, open: &str, close: &str) -> Option<String> {
    let start = haystack.find(open)? + open.len();
    let end = haystack[start..].find(close)? + start;
    Some(haystack[start..end].to_string())
}
pub fn render_typed_element<F>(
    object_kind: &str,
    object_name: &str,
    collection: MetaCollection,
    in_tabular_section: bool,
    element: &MetaElementDefinition,
    lang: &str,
    next_uuid: &mut F,
) -> Result<Vec<String>, MetaDiagnostic>
where
    F: FnMut() -> String,
{
    let mut lines = Vec::new();
    let attr = || MetadataAttributeTemplate {
        name: element.name.clone(),
        // A listed synonym replaces this one with all its languages below.
        synonym: split_meta_camel_case(&element.name),
        required: element.required.unwrap_or(false),
    };
    match collection {
        // A tabular-section column sits two levels deeper
        // (`TabularSection/ChildObjects`) and has its own platform profile.
        MetaCollection::Attributes if in_tabular_section => emit_meta_attribute(
            &mut lines,
            "\t\t\t\t\t",
            &attr(),
            meta_tabular_attribute_context(object_kind),
            lang,
            next_uuid,
        ),
        MetaCollection::Attributes => emit_meta_attribute(
            &mut lines,
            "\t\t\t",
            &attr(),
            meta_attribute_context(object_kind),
            lang,
            next_uuid,
        ),
        MetaCollection::TabularSections => {
            let ordered_attributes = order_typed_nested_attributes(&element.attributes)?;
            let columns = ordered_attributes
                .iter()
                .map(|attribute| MetadataAttributeTemplate {
                    name: attribute.name.clone(),
                    // A listed synonym replaces this one with all its languages below.
                    synonym: split_meta_camel_case(&attribute.name),
                    required: attribute.required.unwrap_or(false),
                })
                .collect();
            emit_meta_tabular_section(
                &mut lines,
                "\t\t\t",
                &MetadataTabularSectionTemplate {
                    name: element.name.clone(),
                    columns,
                },
                object_kind,
                object_name,
                lang,
                next_uuid,
            );
            let mut rendered = lines.join("\n");
            apply_typed_element_fields(&mut rendered, element)?;
            apply_typed_nested_attribute_fields(&mut rendered, &ordered_attributes)?;
            return Ok(rendered.lines().map(ToOwned::to_owned).collect());
        }
        MetaCollection::Dimensions | MetaCollection::Resources => emit_meta_register_field(
            &mut lines,
            "\t\t\t",
            collection_tag(collection),
            &attr(),
            object_kind,
            lang,
            next_uuid,
        ),
        MetaCollection::EnumValues => emit_meta_enum_value(
            &mut lines,
            "\t\t\t",
            &MetadataEnumValueTemplate {
                name: element.name.clone(),
                // A listed synonym replaces this one with all its languages below.
                synonym: split_meta_camel_case(&element.name),
                comment: element.comment.clone().unwrap_or_default(),
            },
            lang,
            next_uuid,
        ),
        MetaCollection::Columns
        | MetaCollection::Forms
        | MetaCollection::Templates
        | MetaCollection::Commands => emit_meta_simple_child(
            &mut lines,
            "\t\t\t",
            collection_tag(collection),
            &element.name,
            lang,
            next_uuid,
        ),
        MetaCollection::PredefinedItems => {
            unreachable!("predefined items are rendered in Ext/Predefined.xml")
        }
    }
    let mut rendered = lines.join("\n");
    if collection == MetaCollection::Templates {
        if let Some(kind) = element.template_type {
            rendered = rendered.replace(
                "<TemplateType>SpreadsheetDocument</TemplateType>",
                &format!("<TemplateType>{}</TemplateType>", kind.as_str()),
            );
        }
    }
    if collection == MetaCollection::Forms {
        rendered = rendered
            .replace("<FormType>Ordinary</FormType>", "<FormType>Managed</FormType>")
            .replace(
                "<UsePurposes/>",
                concat!(
                    "<UsePurposes>\n",
                    "\t\t\t\t\t<v8:Value xsi:type=\"app:ApplicationUsePurpose\">PlatformApplication</v8:Value>\n",
                    "\t\t\t\t\t<v8:Value xsi:type=\"app:ApplicationUsePurpose\">MobilePlatformApplication</v8:Value>\n",
                    "\t\t\t\t</UsePurposes>"
                ),
            );
    }
    apply_typed_element_fields(&mut rendered, element)?;
    Ok(rendered.lines().map(ToOwned::to_owned).collect())
}
pub fn order_typed_nested_attributes(
    attributes: &[MetaElementDefinition],
) -> Result<Vec<MetaElementDefinition>, MetaDiagnostic> {
    let mut ordered = Vec::<MetaElementDefinition>::with_capacity(attributes.len());
    for (index, attribute) in attributes.iter().cloned().enumerate() {
        let position = attribute.position.clone();
        ordered.push(attribute);
        let Some(position) = position else {
            continue;
        };
        let anchor = position
            .before
            .as_ref()
            .or(position.after.as_ref())
            .unwrap();
        let Some(anchor_index) = ordered
            .iter()
            .position(|candidate| &candidate.name == anchor)
        else {
            return Err(typed_diagnostic(
                MetaDiagnosticCode::TargetNotFound,
                "nested attribute position target was not found",
                Some(&format!("attributes[{index}].position")),
            ));
        };
        let current = ordered.pop().unwrap();
        let insertion = if position.before.is_some() {
            anchor_index
        } else {
            anchor_index + 1
        };
        ordered.insert(insertion, current);
    }
    Ok(ordered)
}
pub fn apply_typed_nested_attribute_fields(
    xml: &mut String,
    attributes: &[MetaElementDefinition],
) -> Result<(), MetaDiagnostic> {
    const WRAPPER: &str = "<MetaDataObject xmlns=\"http://v8.1c.ru/8.3/MDClasses\" xmlns:v8=\"http://v8.1c.ru/8.1/data/core\" xmlns:xr=\"http://v8.1c.ru/8.3/xcf/readable\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\">";
    for attribute in attributes {
        let wrapped = format!("{WRAPPER}{xml}</MetaDataObject>");
        let document = Document::parse(&wrapped).map_err(|_| {
            typed_diagnostic(
                MetaDiagnosticCode::ProviderUnavailable,
                "rendered tabular section is not valid XML",
                None,
            )
        })?;
        let range = document
            .descendants()
            .filter(|node| node.is_element() && node.tag_name().name() == "Attribute")
            .find(|node| meta_edit_child_object_name(*node).as_deref() == Some(&attribute.name))
            .map(|node| {
                let range = node.range();
                range.start - WRAPPER.len()..range.end - WRAPPER.len()
            })
            .ok_or_else(|| {
                typed_diagnostic(
                    MetaDiagnosticCode::ProviderUnavailable,
                    "rendered nested attribute is unavailable",
                    Some("attributes"),
                )
            })?;
        drop(document);
        let mut attribute_xml = xml[range.clone()].to_string();
        apply_typed_element_fields(&mut attribute_xml, attribute)?;
        xml.replace_range(range, &attribute_xml);
    }
    Ok(())
}
fn apply_typed_element_fields(
    xml: &mut String,
    element: &MetaElementDefinition,
) -> Result<(), MetaDiagnostic> {
    let range = typed_properties_text_range(xml).ok_or_else(|| {
        synonym_update_error("the rendered element has no Properties".to_string())
    })?;
    let mut text = xml[range.clone()].to_string();
    let indent = meta_edit_property_child_indent(&text);
    if let Some(synonym) = &element.synonym {
        const TEMPLATE_NAMESPACES: &str = concat!(
            " xmlns=\"http://v8.1c.ru/8.3/MDClasses\" xmlns:v8=\"http://v8.1c.ru/8.1/data/core\"",
            " xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\"",
            " xmlns:xr=\"http://v8.1c.ru/8.3/xcf/readable\""
        );
        meta_edit_set_mltext_values(&mut text, "Synonym", &indent, synonym, TEMPLATE_NAMESPACES)
            .map_err(synonym_update_error)?;
    }
    if let Some(comment) = &element.comment {
        let replacement = if comment.is_empty() {
            format!("{indent}<Comment/>")
        } else {
            format!(
                "{indent}<Comment>{}</Comment>",
                unica_xml_format::text::escape_xml(comment)
            )
        };
        let _ = meta_edit_replace_or_insert_property(&mut text, "Comment", &replacement, &indent);
    }
    if let Some(metadata_type) = &element.r#type {
        let mut lines = Vec::new();
        emit_meta_typed_value_type(&mut lines, &indent, metadata_type);
        let _ = meta_edit_replace_or_insert_property(&mut text, "Type", &lines.join("\n"), &indent);
    }
    if element.fill_value.is_some() {
        let mut lines = Vec::new();
        emit_meta_typed_fill_value(&mut lines, &indent, element.fill_value.as_ref());
        let _ = meta_edit_replace_or_insert_property(
            &mut text,
            "FillValue",
            &lines.join("\n"),
            &indent,
        );
    }
    if let Some(required) = element.required {
        let replacement = format!(
            "{indent}<FillChecking>{}</FillChecking>",
            if required { "ShowError" } else { "DontCheck" }
        );
        let _ =
            meta_edit_replace_or_insert_property(&mut text, "FillChecking", &replacement, &indent);
    }
    if let Some(indexing) = &element.indexing {
        let replacement = format!(
            "{indent}<Indexing>{}</Indexing>",
            unica_xml_format::text::escape_xml(indexing)
        );
        let _ = meta_edit_replace_or_insert_property(&mut text, "Indexing", &replacement, &indent);
    }
    for (tag, value) in [
        ("Master", element.master),
        ("MainFilter", element.main_filter),
        ("DenyIncompleteValues", element.deny_incomplete_values),
    ] {
        if let Some(value) = value {
            // These defaults are emitted by the proven register template.
            text = text.replace(
                &format!("<{tag}>false</{tag}>"),
                &format!("<{tag}>{value}</{tag}>"),
            );
        }
    }
    xml.replace_range(range, &text);
    Ok(())
}
/// The first `<Properties>` container of `text`, also when it is spelled with a
/// namespace prefix such as `<md:Properties>`.
pub fn typed_properties_text_range(text: &str) -> Option<std::ops::Range<usize>> {
    let (start, prefix) = text.match_indices('<').find_map(|(at, _)| {
        let name = text[at + 1..].split('>').next()?;
        let prefix = name.strip_suffix("Properties")?;
        (prefix.is_empty()
            || (prefix.ends_with(':')
                && prefix[..prefix.len() - 1]
                    .chars()
                    .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.'))))
        .then_some((at, prefix))
    })?;
    let close = format!("</{prefix}Properties>");
    let relative_end = text[start..].find(&close)?;
    Some(start..start + relative_end + close.len())
}
pub fn find_typed_element_range(
    xml_text: &str,
    tag: &str,
    scope: Option<&str>,
    name: &str,
) -> Result<std::ops::Range<usize>, MetaDiagnostic> {
    find_typed_element_identity(xml_text, tag, scope, name).map(|(range, _)| range)
}
pub fn find_typed_element_identity(
    xml_text: &str,
    tag: &str,
    scope: Option<&str>,
    name: &str,
) -> Result<(std::ops::Range<usize>, String), MetaDiagnostic> {
    let doc = Document::parse(xml_text.trim_start_matches('\u{feff}')).map_err(|_| {
        typed_diagnostic(
            MetaDiagnosticCode::ProviderUnavailable,
            "metadata descriptor is not valid XML",
            None,
        )
    })?;
    find_typed_member(&doc, tag, scope, name).map(|(node, name)| (node.range(), name))
}

fn find_typed_member<'a, 'input>(
    doc: &'a Document<'input>,
    tag: &str,
    scope: Option<&str>,
    name: &str,
) -> Result<(roxmltree::Node<'a, 'input>, String), MetaDiagnostic> {
    let object = meta_edit_object_node(doc).map_err(|_| {
        typed_diagnostic(
            MetaDiagnosticCode::ProviderUnavailable,
            "metadata object is unavailable",
            None,
        )
    })?;
    let owner = if let Some(section_name) = scope {
        find_unique_tabular_section(object, section_name)
            .map_err(|message| {
                typed_diagnostic(MetaDiagnosticCode::InvalidArguments, message, Some("at"))
            })?
            .ok_or_else(|| {
                typed_diagnostic(
                    MetaDiagnosticCode::TargetNotFound,
                    "tabular section scope was not found",
                    Some("scope.tabularSection"),
                )
            })?
    } else {
        object
    };
    let parent = direct_member_field(owner, "ChildObjects")
        .map_err(|message| localized_update_error("name", message))?
        .ok_or_else(|| {
            typed_diagnostic(
                MetaDiagnosticCode::TargetNotFound,
                "metadata collection is empty",
                Some("name"),
            )
        })?;
    if matches!(tag, "Attribute" | "TabularSection") {
        return find_unique_member(parent, tag, name, AMBIGUOUS_SOURCE_MEMBER)
            .map_err(|message| {
                typed_diagnostic(MetaDiagnosticCode::InvalidArguments, message, Some("at"))
            })?
            .ok_or_else(|| {
                typed_diagnostic(
                    MetaDiagnosticCode::TargetNotFound,
                    format!("element `{name}` was not found"),
                    Some("name"),
                )
            });
    }
    unica_xml_format::read::child_elements(parent, tag)
        .into_iter()
        .filter(|node| node.tag_name().namespace() == parent.tag_name().namespace())
        .find_map(|node| {
            let properties = direct_member_field(node, "Properties").ok()??;
            let name_field = direct_member_field(properties, "Name").ok()??;
            let canonical_name = unica_xml_format::read::direct_text(name_field);
            metadata_name_eq(&canonical_name, name).then_some((node, canonical_name))
        })
        .ok_or_else(|| {
            typed_diagnostic(
                MetaDiagnosticCode::TargetNotFound,
                format!("element `{name}` was not found"),
                Some("name"),
            )
        })
}
// The caller has parsed the whole document and proved a boolean text leaf.
// Keep lexical whitespace (including character references) outside the value.
fn boolean_text_range(
    xml: &str,
    range: std::ops::Range<usize>,
    decode_references: bool,
) -> Option<std::ops::Range<usize>> {
    let mut cursor = range.start;
    let mut first = None;
    let mut last = range.start;
    while cursor < range.end {
        let raw = &xml[cursor..range.end];
        let (value, length) = if decode_references && raw.starts_with("&#") {
            let end = raw.find(';')?;
            let number = &raw[2..end];
            let code = if let Some(hex) = number.strip_prefix('x') {
                u32::from_str_radix(hex, 16).ok()?
            } else {
                number.parse().ok()?
            };
            (char::from_u32(code)?, end + 1)
        } else {
            let value = raw.chars().next()?;
            (value, value.len_utf8())
        };
        if !crate::info::dimension_boolean_xml_space(value) {
            first.get_or_insert(cursor);
            last = cursor + length;
        }
        cursor += length;
    }
    first.map(|start| start..last)
}

// roxmltree merges adjacent Text/CDATA nodes without extending their source
// range. Scan the already validated leaf instead, retaining its markup.
pub(crate) fn boolean_text_edits(
    xml: &str,
    flag: roxmltree::Node<'_, '_>,
    replacement: &'static str,
) -> Option<Vec<(std::ops::Range<usize>, &'static str)>> {
    let range = flag.range();
    let end = range.start + xml[range.clone()].rfind("</")?;
    let mut cursor = flag.first_child()?.range().start;
    let mut edits = Vec::new();
    while cursor < end {
        let rest = &xml[cursor..end];
        if rest.starts_with("<!--") {
            cursor += rest.find("-->")? + 3;
            continue;
        }
        if rest.starts_with("<?") {
            cursor += rest.find("?>")? + 2;
            continue;
        }
        let (text, decode_references) = if rest.starts_with("<![CDATA[") {
            let start = cursor + 9;
            let close = start + xml[start..end].find("]]>")?;
            cursor = close + 3;
            (start..close, false)
        } else {
            let start = cursor;
            cursor += rest.find('<').unwrap_or(rest.len());
            if cursor == start {
                return None;
            }
            (start..cursor, true)
        };
        if let Some(range) = boolean_text_range(xml, text, decode_references) {
            edits.push((range, if edits.is_empty() { replacement } else { "" }));
        }
    }
    (!edits.is_empty()).then_some(edits)
}

// Read the original document so inherited namespace bindings remain authoritative.
// Replace only the boolean text; markup and unrelated bytes stay unchanged.
fn dimension_boolean_edit(
    xml: &str,
    element_range: std::ops::Range<usize>,
    tag: &str,
    field: &str,
    value: bool,
) -> Result<Vec<(std::ops::Range<usize>, &'static str)>, MetaDiagnostic> {
    const MD: &str = "http://v8.1c.ru/8.3/MDClasses";
    let refused =
        || {
            typed_diagnostic(
        MetaDiagnosticCode::InvalidArguments,
        format!("the dimension's {tag} must be one metadata element containing only true or false"),
        Some(field),
    )
        };
    let document = Document::parse(xml).map_err(|_| refused())?;
    let element = document
        .descendants()
        .find(|node| node.is_element() && node.range() == element_range)
        .ok_or_else(refused)?;
    let properties = element
        .children()
        .filter(|node| node.is_element() && node.tag_name().name() == "Properties")
        .collect::<Vec<_>>();
    let [properties] = properties.as_slice() else {
        return Err(refused());
    };
    if properties.tag_name().namespace() != Some(MD) {
        return Err(refused());
    }
    let flags = properties
        .children()
        .filter(|node| node.is_element() && node.tag_name().name() == tag)
        .collect::<Vec<_>>();
    let [flag] = flags.as_slice() else {
        return Err(refused());
    };
    if flag.tag_name().namespace() != Some(MD) || flag.attributes().len() != 0 {
        return Err(refused());
    }
    let current = crate::info::dimension_boolean_value(*flag).ok_or_else(refused)?;
    let replacements = if current == value {
        Vec::new()
    } else {
        let replacement = if value { "true" } else { "false" };
        boolean_text_edits(xml, *flag, replacement).ok_or_else(refused)?
    };
    Ok(replacements)
}

pub fn update_typed_element(
    xml_text: &mut String,
    collection: MetaCollection,
    scope: Option<&str>,
    update: &MetaElementUpdate,
) -> Result<(), MetaDiagnostic> {
    let tag = collection_tag(collection);
    let document = Document::parse(xml_text)
        .map_err(|error| localized_update_error("name", error.to_string()))?;
    let (element, _) = find_typed_member(&document, tag, scope, &update.name)?;
    let range = element.range();
    if let Some(new_name) = update
        .new_name
        .as_deref()
        .filter(|name| *name != update.name)
    {
        ensure_typed_name_free(xml_text, tag, scope, new_name)?;
    }
    let node_xml = xml_text[range.clone()].to_string();
    let mut flag_edits = Vec::new();
    for (tag, field, value) in [
        ("Master", "master", update.master),
        ("MainFilter", "mainFilter", update.main_filter),
        (
            "DenyIncompleteValues",
            "denyIncompleteValues",
            update.deny_incomplete_values,
        ),
    ] {
        if let Some(value) = value {
            let edit = dimension_boolean_edit(xml_text, range.clone(), tag, field, value)?;
            flag_edits.extend(
                edit.into_iter()
                    .map(|(range, value)| (range, value.to_owned())),
            );
        }
    }
    let properties = direct_member_field(element, "Properties")
        .map_err(|message| localized_update_error("name", message))?
        .ok_or_else(|| {
            localized_update_error("name", "metadata element has no Properties".into())
        })?;
    let mut namespaces = String::new();
    for namespace in properties.namespaces() {
        let prefix = namespace
            .name()
            .map_or(String::new(), |name| format!(":{name}"));
        namespaces.push_str(&format!(
            " xmlns{prefix}=\"{}\"",
            unica_xml_format::text::escape_xml(namespace.uri())
        ));
    }
    let property_span = properties.range();
    let properties_range = property_span.start - range.start..property_span.end - range.start;
    let mut properties_text = node_xml[properties_range.clone()].to_string();
    if let Some(value) = &update.type_reduction_mode {
        if let Some(edit) = crate::dimension_reduction::edit(xml_text, range.clone(), value)? {
            flag_edits.push(edit);
        }
    }
    let properties_start = range.start + properties_range.start;
    if let Some(color) = &update.color {
        // The value of a set whose line has the color: its export carries it.
        let open = properties_text.find("<Color>").ok_or_else(|| {
            typed_diagnostic(
                MetaDiagnosticCode::InvalidArguments,
                "the enumeration value has no Color property to set",
                Some("color"),
            )
        })?;
        let value_start = open + "<Color>".len();
        let value_end = value_start
            + properties_text[value_start..]
                .find("</Color>")
                .ok_or_else(|| {
                    typed_diagnostic(
                        MetaDiagnosticCode::ProviderUnavailable,
                        "the enumeration value has a malformed Color property",
                        Some("color"),
                    )
                })?;
        flag_edits.push((
            properties_start + value_start..properties_start + value_end,
            // The platform writes a color as its public text: `#RRGGBB` in
            // upper case.
            unica_metadata::style_color::StyleItemColor::parse_argument(color)
                .map_or_else(|| color.clone(), |color| color.public_text()),
        ));
    }
    flag_edits.sort_by_key(|(range, _)| std::cmp::Reverse(range.start));
    for (range, value) in flag_edits {
        properties_text.replace_range(
            range.start - properties_start..range.end - properties_start,
            &value,
        );
    }

    if let Some(metadata_type) = &update.r#type {
        let fill_value = match &update.fill_value {
            Some(fill_value) => Some(fill_value.clone()),
            None => parse_typed_fill_value_at_element(xml_text, range.clone())?,
        };
        validate_metadata_element_value_profile(
            Some(metadata_type),
            fill_value.as_ref(),
            MetaValueProfileContext::NewElement,
        )
        .map_err(|mut diagnostic| {
            if update.fill_value.is_none() && diagnostic.field.as_deref() == Some("fillValue") {
                diagnostic.field = Some("type".to_string());
            }
            diagnostic
        })?;
    } else if let Some(fill_value) = &update.fill_value {
        let metadata_type = parse_typed_metadata_type_at_element(xml_text, range.clone())?;
        validate_metadata_element_value_profile(
            Some(&metadata_type),
            Some(fill_value),
            MetaValueProfileContext::NewElement,
        )?;
    }
    let indent = meta_edit_property_child_indent(&properties_text);
    if let Some(new_name) = &update.new_name {
        let replacement = format!(
            "{indent}<Name>{}</Name>",
            unica_xml_format::text::escape_xml(new_name)
        );
        set_member_property(
            &mut properties_text,
            "Name",
            &replacement,
            &indent,
            &namespaces,
        )
        .map_err(|_| {
            typed_diagnostic(
                MetaDiagnosticCode::ProviderUnavailable,
                "metadata element name could not be updated",
                Some("newName"),
            )
        })?;
    }
    if update.synonym.is_some() || update.tool_tip.is_some() {
        for (field, tag, items) in [
            ("synonym", "Synonym", update.synonym.as_ref()),
            ("toolTip", "ToolTip", update.tool_tip.as_ref()),
        ] {
            if let Some(items) = items {
                meta_edit_set_mltext_values(&mut properties_text, tag, &indent, items, &namespaces)
                    .map_err(|message| localized_update_error(field, message))?;
            }
        }
    }
    if let Some(comment) = &update.comment {
        let replacement = if comment.is_empty() {
            format!("{indent}<Comment/>")
        } else {
            format!(
                "{indent}<Comment>{}</Comment>",
                unica_xml_format::text::escape_xml(comment)
            )
        };
        set_member_property(
            &mut properties_text,
            "Comment",
            &replacement,
            &indent,
            &namespaces,
        )
        .map_err(|_| {
            typed_diagnostic(
                MetaDiagnosticCode::ProviderUnavailable,
                "metadata comment could not be updated",
                Some("comment"),
            )
        })?;
    }
    if let Some(metadata_type) = &update.r#type {
        let mut lines = Vec::new();
        emit_meta_typed_value_type(&mut lines, &indent, metadata_type);
        set_member_property(
            &mut properties_text,
            "Type",
            &lines.join("\n"),
            &indent,
            &namespaces,
        )
        .map_err(|_| {
            typed_diagnostic(
                MetaDiagnosticCode::ProviderUnavailable,
                "metadata type could not be updated",
                Some("type"),
            )
        })?;
    }
    if let Some(fill_value) = &update.fill_value {
        let mut lines = Vec::new();
        emit_meta_typed_fill_value(&mut lines, &indent, Some(fill_value));
        set_member_property(
            &mut properties_text,
            "FillValue",
            &lines.join("\n"),
            &indent,
            &namespaces,
        )
        .map_err(|_| {
            typed_diagnostic(
                MetaDiagnosticCode::ProviderUnavailable,
                "metadata fill value could not be updated",
                Some("fillValue"),
            )
        })?;
    }
    if let Some(required) = update.required {
        let replacement = format!(
            "{indent}<FillChecking>{}</FillChecking>",
            if required { "ShowError" } else { "DontCheck" }
        );
        set_member_property(
            &mut properties_text,
            "FillChecking",
            &replacement,
            &indent,
            &namespaces,
        )
        .map_err(|_| {
            typed_diagnostic(
                MetaDiagnosticCode::ProviderUnavailable,
                "metadata required flag could not be updated",
                Some("required"),
            )
        })?;
    }
    if let Some(indexing) = &update.indexing {
        let replacement = format!(
            "{indent}<Indexing>{}</Indexing>",
            unica_xml_format::text::escape_xml(indexing)
        );
        set_member_property(
            &mut properties_text,
            "Indexing",
            &replacement,
            &indent,
            &namespaces,
        )
        .map_err(|_| {
            typed_diagnostic(
                MetaDiagnosticCode::ProviderUnavailable,
                "metadata indexing could not be updated",
                Some("indexing"),
            )
        })?;
    }
    let mut updated_node = node_xml;
    updated_node.replace_range(properties_range, &properties_text);
    xml_text.replace_range(range, &updated_node);
    if let Some(new_name) = update
        .new_name
        .as_deref()
        .filter(|name| *name != update.name)
    {
        if collection == MetaCollection::TabularSections {
            rename_tabular_section_generated_types(xml_text, new_name)?;
        }
    }
    if let Some(position) = &update.position {
        let current_name = update.new_name.as_deref().unwrap_or(&update.name);
        let range = find_typed_element_range(xml_text, tag, scope, current_name)?;
        let node = xml_text[range.clone()].to_string();
        meta_edit_remove_xml_node_range(xml_text, range);
        let lines = node.lines().map(ToOwned::to_owned).collect::<Vec<_>>();
        let position = typed_insert_position(Some(position));
        let result = match scope {
            Some(section) => meta_edit_insert_tabular_child_object_with_position(
                xml_text, section, tag, &position, &lines,
            ),
            None => {
                meta_edit_insert_top_child_object_with_position(xml_text, tag, &position, &lines)
            }
        };
        result.map_err(|_| {
            typed_diagnostic(
                MetaDiagnosticCode::TargetNotFound,
                "metadata position anchor was not found",
                Some("position"),
            )
        })?;
    }
    Ok(())
}
/// A tabular section's generated types carry its name
/// (`CatalogTabularSection.<Owner>.<Name>`, `CatalogTabularSectionRow.<Owner>.<Name>`).
/// The platform renames them with the section, so a rename that kept the old
/// names would be rewritten by the first load and export (#1385). Their
/// `TypeId`/`ValueId` stay: the types are the same, only their names change.
pub fn rename_tabular_section_generated_types(
    xml_text: &mut String,
    section_name: &str,
) -> Result<(), MetaDiagnostic> {
    let body = xml_text.trim_start_matches('\u{feff}');
    let shift = xml_text.len() - body.len();
    let unavailable = || {
        typed_diagnostic(
            MetaDiagnosticCode::ProviderUnavailable,
            "tabular section generated types could not be renamed",
            Some("newName"),
        )
    };
    let doc = Document::parse(body).map_err(|_| unavailable())?;
    let object = meta_edit_object_node(&doc).map_err(|_| unavailable())?;
    let section = meta_edit_find_tabular_section(object, section_name).ok_or_else(unavailable)?;
    let mut edits = Vec::new();
    if let Some(internal_info) =
        direct_member_field(section, "InternalInfo").map_err(|_| unavailable())?
    {
        for generated in internal_info
            .children()
            .filter(|node| node.has_tag_name(("http://v8.1c.ru/8.3/xcf/readable", "GeneratedType")))
        {
            if !matches!(
                generated.attribute("category"),
                Some("TabularSection" | "TabularSectionRow")
            ) {
                continue;
            }
            let Some(name) = generated
                .attributes()
                .find(|attribute| attribute.name() == "name" && attribute.namespace().is_none())
            else {
                continue;
            };
            let Some((prefix, _)) = name.value().rsplit_once('.') else {
                continue;
            };
            let range = name.range_value();
            edits.push((
                shift + range.start..shift + range.end,
                unica_xml_format::text::escape_xml(&format!("{prefix}.{section_name}")),
            ));
        }
    }
    drop(doc);
    for (range, value) in edits.into_iter().rev() {
        xml_text.replace_range(range, &value);
    }
    Ok(())
}
pub fn parse_typed_fill_value_node(
    properties: roxmltree::Node<'_, '_>,
) -> Result<Option<MetaFillValue>, MetaDiagnostic> {
    const MD_NAMESPACE: &str = "http://v8.1c.ru/8.3/MDClasses";
    const XSI_NAMESPACE: &str = "http://www.w3.org/2001/XMLSchema-instance";
    const XSD_NAMESPACE: &str = "http://www.w3.org/2001/XMLSchema";
    const READABLE_NAMESPACE: &str = "http://v8.1c.ru/8.3/xcf/readable";
    let properties = if properties.tag_name().namespace() == Some(MD_NAMESPACE)
        && properties.tag_name().name() == "Properties"
    {
        properties
    } else {
        properties
            .children()
            .find(|node| {
                node.is_element()
                    && node.tag_name().namespace() == Some(MD_NAMESPACE)
                    && node.tag_name().name() == "Properties"
            })
            .unwrap_or(properties)
    };
    let fills = properties
        .children()
        .filter(|node| {
            node.is_element()
                && node.tag_name().namespace() == Some(MD_NAMESPACE)
                && node.tag_name().name() == "FillValue"
        })
        .collect::<Vec<_>>();
    let ([] | [_]) = fills.as_slice() else {
        return Err(typed_diagnostic(
            MetaDiagnosticCode::ProviderUnavailable,
            "metadata properties contain duplicate FillValue elements",
            Some("fillValue"),
        ));
    };
    let Some(fill) = fills.first().copied() else {
        return Ok(None);
    };
    if fill.children().any(|child| child.is_element()) {
        return Err(typed_diagnostic(
            MetaDiagnosticCode::ProviderUnavailable,
            "existing fill value contains unsupported nested markup",
            Some("fillValue"),
        ));
    }
    let nil = fill.attribute((XSI_NAMESPACE, "nil"));
    let value_type = fill.attribute((XSI_NAMESPACE, "type"));
    let value = super::info_projection::direct_text_content(fill);
    if nil == Some("true") {
        if fill.attributes().len() != 1 || value_type.is_some() || !value.trim().is_empty() {
            return Err(typed_diagnostic(
                MetaDiagnosticCode::ProviderUnavailable,
                "existing nil fill value contains unsupported structure",
                Some("fillValue"),
            ));
        }
        return Ok(None);
    }
    if fill.attributes().len() != 1 {
        return Err(typed_diagnostic(
            MetaDiagnosticCode::ProviderUnavailable,
            "existing fill value must contain exactly one xsi:type attribute",
            Some("fillValue"),
        ));
    }
    let value_type = value_type.ok_or_else(|| {
        typed_diagnostic(
            MetaDiagnosticCode::ProviderUnavailable,
            "existing fill value has no xsi:type attribute",
            Some("fillValue"),
        )
    })?;
    let (prefix, local_name) = value_type.split_once(':').ok_or_else(|| {
        typed_diagnostic(
            MetaDiagnosticCode::ValidationFailed,
            "existing fill value type is not a qualified name",
            Some("fillValue"),
        )
    })?;
    let namespace = fill.lookup_namespace_uri(Some(prefix)).ok_or_else(|| {
        typed_diagnostic(
            MetaDiagnosticCode::ValidationFailed,
            "existing fill value type prefix is not bound",
            Some("fillValue"),
        )
    })?;
    match (namespace, local_name) {
        (XSD_NAMESPACE, "string") => Ok(Some(MetaFillValue::String(value))),
        (XSD_NAMESPACE, "decimal") if metadata_decimal_shape(&value).is_some() => {
            Ok(Some(MetaFillValue::Number(value)))
        }
        (XSD_NAMESPACE, "decimal") => Err(typed_diagnostic(
            MetaDiagnosticCode::ValidationFailed,
            "existing numeric fill value is not canonical",
            Some("fillValue"),
        )),
        (XSD_NAMESPACE, "boolean") => match value.as_str() {
            "true" => Ok(Some(MetaFillValue::Boolean(true))),
            "false" => Ok(Some(MetaFillValue::Boolean(false))),
            _ => Err(typed_diagnostic(
                MetaDiagnosticCode::ValidationFailed,
                "existing boolean fill value is not canonical",
                Some("fillValue"),
            )),
        },
        (XSD_NAMESPACE, "dateTime") if metadata_xs_datetime_is_valid(&value) => {
            Ok(Some(MetaFillValue::DateTime(value)))
        }
        (XSD_NAMESPACE, "dateTime") => Err(typed_diagnostic(
            MetaDiagnosticCode::ValidationFailed,
            "existing date-time fill value is not canonical",
            Some("fillValue"),
        )),
        (READABLE_NAMESPACE, "DesignTimeRef") => {
            // Platform dumps encode an unset reference as a typed empty node.
            // Structural and namespace checks above still reject malformed XML.
            if value.is_empty() {
                return Ok(None);
            }
            // Real platform dumps carry item designators after the metadata
            // address — `Catalog.Валюты.EmptyRef` or a predefined item name.
            // The address prefix is validated; the designator round-trips
            // verbatim so re-emission cannot corrupt the value.
            let parts = value.split('.').collect::<Vec<_>>();
            if parts.first() == Some(&"Enum") && parts.get(2) == Some(&"EnumValue") {
                if parts.len() != 4
                    || !unica_metadata::identifier::is_1c_identifier(parts[1])
                    || !unica_metadata::identifier::is_1c_identifier(parts[3])
                {
                    return Err(typed_diagnostic(
                        MetaDiagnosticCode::ValidationFailed,
                        "existing enum fill value is not a canonical item address",
                        Some("fillValue"),
                    ));
                }
                let metadata_path = MetadataAddress::parse_logical(&format!("Enum.{}", parts[1]))
                    .map_err(|error| {
                    typed_diagnostic(
                        MetaDiagnosticCode::ValidationFailed,
                        error.to_string(),
                        Some("fillValue"),
                    )
                })?;
                return Ok(Some(MetaFillValue::DesignTimeItemRef {
                    reference: unica_metadata::MetadataReference { metadata_path },
                    item: format!("EnumValue.{}", parts[3]),
                }));
            }
            if let Ok(metadata_path) = MetadataAddress::parse_logical(&value) {
                return Ok(Some(MetaFillValue::Reference(
                    unica_metadata::MetadataReference { metadata_path },
                )));
            }
            let Some((prefix, item)) = value.rsplit_once('.') else {
                return Err(typed_diagnostic(
                    MetaDiagnosticCode::ValidationFailed,
                    "existing reference fill value is not a metadata address",
                    Some("fillValue"),
                ));
            };
            let metadata_path = MetadataAddress::parse_logical(prefix).map_err(|_| {
                typed_diagnostic(
                    MetaDiagnosticCode::ValidationFailed,
                    "existing reference fill value is not a metadata address",
                    Some("fillValue"),
                )
            })?;
            if item.is_empty() {
                return Err(typed_diagnostic(
                    MetaDiagnosticCode::ValidationFailed,
                    "existing reference fill value is not a metadata address",
                    Some("fillValue"),
                ));
            }
            Ok(Some(MetaFillValue::DesignTimeItemRef {
                reference: unica_metadata::MetadataReference { metadata_path },
                item: item.to_string(),
            }))
        }
        _ => Err(typed_diagnostic(
            MetaDiagnosticCode::ValidationFailed,
            "existing fill value type is unsupported by typed metadata edit",
            Some("fillValue"),
        )),
    }
}
pub fn parse_typed_fill_value_at_element(
    xml_text: &str,
    element_range: std::ops::Range<usize>,
) -> Result<Option<MetaFillValue>, MetaDiagnostic> {
    let document = Document::parse(xml_text.trim_start_matches('\u{feff}')).map_err(|_| {
        typed_diagnostic(
            MetaDiagnosticCode::ProviderUnavailable,
            "metadata descriptor is not valid XML",
            Some("fillValue"),
        )
    })?;
    let element = document
        .descendants()
        .find(|node| node.is_element() && node.range() == element_range)
        .ok_or_else(|| {
            typed_diagnostic(
                MetaDiagnosticCode::ProviderUnavailable,
                "metadata element is unavailable",
                Some("fillValue"),
            )
        })?;
    let properties =
        super::info_projection::direct_md_child(element, "Properties").ok_or_else(|| {
            typed_diagnostic(
                MetaDiagnosticCode::ProviderUnavailable,
                "metadata element has no Properties",
                Some("fillValue"),
            )
        })?;
    parse_typed_fill_value_node(properties)
}
pub fn parse_typed_metadata_type_at_element(
    xml_text: &str,
    element_range: std::ops::Range<usize>,
) -> Result<MetadataType, MetaDiagnostic> {
    let document = Document::parse(xml_text.trim_start_matches('\u{feff}')).map_err(|_| {
        typed_diagnostic(
            MetaDiagnosticCode::ProviderUnavailable,
            "metadata descriptor is not valid XML",
            Some("type"),
        )
    })?;
    let element = document
        .descendants()
        .find(|node| node.is_element() && node.range() == element_range)
        .ok_or_else(|| {
            typed_diagnostic(
                MetaDiagnosticCode::ProviderUnavailable,
                "metadata element is unavailable",
                Some("type"),
            )
        })?;
    let properties =
        super::info_projection::direct_md_child(element, "Properties").ok_or_else(|| {
            typed_diagnostic(
                MetaDiagnosticCode::ProviderUnavailable,
                "metadata element has no Properties",
                Some("type"),
            )
        })?;
    let observed = super::info_projection::parse_observed_metadata_type_node(properties)?;
    narrow_observed_metadata_type(observed)
}
pub fn narrow_observed_metadata_type(
    observed: unica_metadata::ObservedMetadataType,
) -> Result<MetadataType, MetaDiagnostic> {
    MetadataType::try_from(observed).map_err(|mut diagnostic| {
        diagnostic.message =
            "existing metadata type is outside the public mutation algebra".to_string();
        diagnostic.field = Some("type".to_string());
        diagnostic
    })
}
/// Insert a copy of member `name` after the last member of its collection.
///
/// The copy keeps the source text byte for byte, so every setting and every
/// translation stays, and changes only its own `uuid` and `Name`. A source
/// whose text declares further identities or names its own UUID or path
/// cannot be copied without guessing which reference should follow.
#[allow(clippy::too_many_arguments)]
pub fn copy_typed_element<F>(
    xml_text: &mut String,
    object_kind: &str,
    object_name: &str,
    collection: MetaCollection,
    scope: Option<&str>,
    name: &str,
    new_name: &str,
    next_uuid: &mut F,
) -> Result<(), MetaDiagnostic>
where
    F: FnMut() -> String,
{
    if !unica_metadata::identifier::is_1c_identifier(new_name) {
        return Err(typed_diagnostic(
            MetaDiagnosticCode::InvalidArguments,
            "metadata element name is invalid",
            Some("values.name"),
        ));
    }
    let tag = collection_tag(collection);
    let (source_range, source_name) = find_typed_element_identity(xml_text, tag, scope, name)
        .map_err(|mut diagnostic| {
            if diagnostic.code == MetaDiagnosticCode::TargetNotFound {
                diagnostic.field = None;
            }
            diagnostic
        })?;
    // A taken name is the caller's to change, not a provider failure.
    ensure_typed_name_free(xml_text, tag, scope, new_name).map_err(|_| {
        typed_diagnostic(
            MetaDiagnosticCode::InvalidArguments,
            format!("`{new_name}` is already the name of a member of this collection"),
            Some("values.name"),
        )
    })?;
    let unsupported =
        |message: &str| typed_diagnostic(MetaDiagnosticCode::InvalidArguments, message, Some("at"));
    let document = Document::parse(xml_text.trim_start_matches('\u{feff}')).map_err(|_| {
        typed_diagnostic(
            MetaDiagnosticCode::ProviderUnavailable,
            "metadata descriptor is not valid XML",
            None,
        )
    })?;
    let offset = xml_text.len() - xml_text.trim_start_matches('\u{feff}').len();
    let source = document
        .descendants()
        .find(|node| node.is_element() && node.range().start == source_range.start)
        .expect("the found member is an element of the same text");
    let ambiguous_name = |parent: roxmltree::Node<'_, '_>, tag: &str, name: &str| {
        unica_xml_format::read::child_elements(parent, tag)
            .into_iter()
            .filter(|node| {
                meta_edit_child_object_name(*node)
                    .is_some_and(|candidate| metadata_name_eq(&candidate, name))
            })
            .take(2)
            .count()
            > 1
    };
    let parent = source.parent().expect("a member has its collection");
    if ambiguous_name(parent, tag, &source_name) {
        return Err(unsupported(AMBIGUOUS_SOURCE_MEMBER));
    }
    if let Some(section_name) = scope {
        let section = parent
            .parent()
            .expect("a scoped member has its tabular section");
        if section
            .parent()
            .is_some_and(|owner| ambiguous_name(owner, "TabularSection", section_name))
        {
            return Err(unsupported(AMBIGUOUS_SOURCE_SECTION));
        }
    }
    let elements = source
        .children()
        .filter(|child| child.is_element())
        .collect::<Vec<_>>();
    let properties = match elements.as_slice() {
        [properties] if properties.tag_name().name() == "Properties" => *properties,
        _ => {
            return Err(unsupported(
                "the source member must hold exactly one Properties element",
            ))
        }
    };
    let uuid = source
        .attribute("uuid")
        .ok_or_else(|| unsupported("the source member has no uuid"))?;
    if source
        .attributes()
        .any(|attribute| attribute.name() != "uuid")
        || properties.descendants().any(|node| {
            node.is_element()
                && node
                    .attributes()
                    .any(|attribute| matches!(attribute.name(), "uuid" | "id"))
        })
    {
        return Err(unsupported(
            "the source member declares nested identities; this copy supports only a member without them",
        ));
    }
    // References name the canonical declaration, so the path is built from
    // the names written in the descriptor, not from the caller's spelling.
    let declared_name = |node: roxmltree::Node<'_, '_>| {
        unica_xml_format::read::child_element(node, "Properties")
            .and_then(|properties| unica_xml_format::read::child_element(properties, "Name"))
            .and_then(|name| name.text())
            .map(str::trim)
            .map(str::to_string)
    };
    let section_name = match scope {
        Some(_) => Some(
            source
                .parent()
                .and_then(|children| children.parent())
                .and_then(declared_name)
                .ok_or_else(|| unsupported("the source member's tabular section has no name"))?,
        ),
        None => None,
    };
    let own_path = match &section_name {
        Some(section) => {
            format!("{object_kind}.{object_name}.TabularSection.{section}.{tag}.{source_name}")
        }
        None => format!("{object_kind}.{object_name}.{tag}.{source_name}"),
    }
    .to_lowercase();
    // A longer name such as `…Attribute.СвойствоДоп` is a neighbour.
    let names_itself = |value: &str| {
        let value = value.to_lowercase();
        value.match_indices(own_path.as_str()).any(|(at, _)| {
            !value[at + own_path.len()..]
                .chars()
                .next()
                .is_some_and(|next| next.is_alphanumeric() || next == '_')
        })
    };
    let source_range = (source_range.start + offset)..(source_range.end + offset);
    let text = &xml_text[source_range.clone()];
    let refers_to_itself = properties.descendants().any(|node| {
        node.text().is_some_and(|value| {
            let value = value.trim();
            value.eq_ignore_ascii_case(uuid) || names_itself(value)
        })
    });
    if refers_to_itself {
        return Err(unsupported(
            "the source member refers to its own name or uuid; such references cannot be copied unambiguously",
        ));
    }
    let name_node = unica_xml_format::read::child_element(properties, "Name")
        .and_then(|node| node.first_child().filter(|child| child.is_text()))
        .ok_or_else(|| unsupported("the source member has no Name"))?;
    let local = |range: std::ops::Range<usize>| {
        (range.start + offset - source_range.start)..(range.end + offset - source_range.start)
    };
    let uuid_range = local(
        source
            .attributes()
            .find(|attribute| attribute.name() == "uuid")
            .expect("checked above")
            .range_value(),
    );
    let name_range = local(name_node.range());
    let mut copy = String::with_capacity(text.len() + new_name.len());
    copy.push_str(&text[..uuid_range.start]);
    copy.push_str(&next_uuid());
    copy.push_str(&text[uuid_range.end..name_range.start]);
    copy.push_str(new_name);
    copy.push_str(&text[name_range.end..]);
    // The copy follows the last member of the collection with the layout
    // observed in front of it.
    let last = unica_xml_format::read::child_elements(parent, tag)
        .into_iter()
        .last()
        .expect("the source is one of the members");
    let last_start = last.range().start + offset;
    let line_start = xml_text[..last_start]
        .rfind('\n')
        .map_or(0, |index| index + 1);
    let indent = &xml_text[line_start..last_start];
    if !indent
        .chars()
        .all(|character| matches!(character, ' ' | '\t'))
    {
        return Err(unsupported("the member layout is not one element per line"));
    }
    let eol = if xml_text[..line_start].ends_with("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let insertion = last.range().end + offset;
    let fragment = format!("{eol}{indent}{copy}");
    xml_text.insert_str(insertion, &fragment);
    Ok(())
}
pub fn remove_typed_element(
    xml_text: &mut String,
    collection: MetaCollection,
    scope: Option<&str>,
    name: &str,
) -> Result<(), MetaDiagnostic> {
    let tag = collection_tag(collection);
    let range = find_typed_element_range(xml_text, tag, scope, name)?;
    if let Some(updated) = unica_source_designer::registration::empty_child_objects_after_removal(
        xml_text,
        range.clone(),
    ) {
        *xml_text = updated;
    } else {
        meta_edit_remove_xml_node_range(xml_text, range);
    }
    Ok(())
}
pub fn apply_typed_relations(
    xml_text: &mut String,
    relation: MetaRelation,
    mode: RelationEditMode,
    targets: &[unica_metadata::MetaRelationTarget],
) -> Result<(), MetaDiagnostic> {
    if relation == MetaRelation::Source {
        return apply_typed_event_subscription_source(xml_text, mode, targets);
    }
    let tag = match relation {
        MetaRelation::Owners => "Owners",
        MetaRelation::RegisterRecords => "RegisterRecords",
        MetaRelation::BasedOn => "BasedOn",
        MetaRelation::InputByString => "InputByString",
        MetaRelation::Source => {
            return Err(typed_diagnostic(
                MetaDiagnosticCode::InvalidArguments,
                "EventSubscription Source requires replace mode",
                Some("relation"),
            ))
        }
    };
    let item_tag = if relation == MetaRelation::InputByString {
        "xr:Field"
    } else {
        "xr:Item"
    };
    let doc = Document::parse(xml_text.trim_start_matches('\u{feff}')).map_err(|_| {
        typed_diagnostic(
            MetaDiagnosticCode::ProviderUnavailable,
            "metadata descriptor is not valid XML",
            None,
        )
    })?;
    let object = meta_edit_object_node(&doc).map_err(|_| {
        typed_diagnostic(
            MetaDiagnosticCode::ProviderUnavailable,
            "metadata object is unavailable",
            None,
        )
    })?;
    let properties =
        unica_xml_format::read::child_element(object, "Properties").ok_or_else(|| {
            typed_diagnostic(
                MetaDiagnosticCode::ProviderUnavailable,
                "metadata descriptor has no Properties",
                None,
            )
        })?;
    let relation_node =
        unica_xml_format::read::child_element(properties, tag).ok_or_else(|| {
            typed_diagnostic(
                MetaDiagnosticCode::InvalidArguments,
                format!(
                    "relation `{}` is not present on this metadata object",
                    relation.as_str()
                ),
                Some("relation"),
            )
        })?;
    let mut values = relation_node
        .children()
        .filter(|child| child.is_element())
        .filter_map(|child| child.text())
        .map(ToOwned::to_owned)
        .collect::<Vec<_>>();
    let range = properties.range();
    drop(doc);
    for (index, target) in targets.iter().enumerate() {
        let valid_shape = matches!(
            (relation, target),
            (
                MetaRelation::InputByString,
                unica_metadata::MetaRelationTarget::Field(_)
            ) | (
                MetaRelation::Owners | MetaRelation::RegisterRecords | MetaRelation::BasedOn,
                unica_metadata::MetaRelationTarget::Object(_)
            )
        );
        if !valid_shape {
            return Err(typed_diagnostic(
                MetaDiagnosticCode::InvalidArguments,
                "relation target has the wrong typed shape",
                Some(&format!("targets[{index}]")),
            ));
        }
    }
    let requested = targets
        .iter()
        .map(|target| target.wire_value().to_string())
        .collect::<Vec<_>>();
    match mode {
        RelationEditMode::Add => {
            for (target_index, target) in requested.into_iter().enumerate() {
                if values.contains(&target) {
                    return Err(typed_diagnostic(
                        MetaDiagnosticCode::AlreadyExists,
                        "metadata relation target already exists",
                        Some(&format!("targets[{target_index}]")),
                    ));
                }
                values.push(target);
            }
        }
        RelationEditMode::Remove => {
            for (target_index, target) in requested.into_iter().enumerate() {
                let Some(index) = values.iter().position(|value| value == &target) else {
                    return Err(typed_diagnostic(
                        MetaDiagnosticCode::TargetNotFound,
                        "metadata relation target was not found",
                        Some(&format!("targets[{target_index}]")),
                    ));
                };
                values.remove(index);
            }
        }
        RelationEditMode::Replace => {
            let mut unique = std::collections::HashSet::new();
            for (target_index, target) in requested.iter().enumerate() {
                if !unique.insert(target) {
                    return Err(typed_diagnostic(
                        MetaDiagnosticCode::InvalidArguments,
                        "metadata relation targets contain duplicates",
                        Some(&format!("targets[{target_index}]")),
                    ));
                }
            }
            values = requested;
        }
    }
    let mut properties_text = xml_text[range.clone()].to_string();
    let indent = meta_edit_property_child_indent(&properties_text);
    let replacement = if values.is_empty() {
        format!("{indent}<{tag}/>")
    } else {
        let items = values
            .iter()
            .map(|value| {
                if relation == MetaRelation::InputByString {
                    format!(
                        "{indent}\t<{item_tag}>{}</{item_tag}>",
                        unica_xml_format::text::escape_xml(value)
                    )
                } else {
                    format!(
                        "{indent}\t<{item_tag} xsi:type=\"xr:MDObjectRef\">{}</{item_tag}>",
                        unica_xml_format::text::escape_xml(value)
                    )
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        format!("{indent}<{tag}>\n{items}\n{indent}</{tag}>")
    };
    meta_edit_replace_or_insert_property(&mut properties_text, tag, &replacement, &indent)
        .map_err(|_| {
            typed_diagnostic(
                MetaDiagnosticCode::ProviderUnavailable,
                "metadata relation could not be updated",
                Some("relation"),
            )
        })?;
    xml_text.replace_range(range, &properties_text);
    Ok(())
}
pub fn apply_typed_event_subscription_source(
    xml_text: &mut String,
    mode: RelationEditMode,
    targets: &[unica_metadata::MetaRelationTarget],
) -> Result<(), MetaDiagnostic> {
    let requested = targets
        .iter()
        .enumerate()
        .map(|(index, target)| match target {
            unica_metadata::MetaRelationTarget::EventSource(source) => Ok(source.clone()),
            _ => Err(typed_diagnostic(
                MetaDiagnosticCode::InvalidArguments,
                "Source relation target has the wrong typed shape",
                Some(&format!("targets[{index}]")),
            )),
        })
        .collect::<Result<Vec<_>, _>>()?;
    let source_text = xml_text.trim_start_matches('\u{feff}');
    let source_offset = xml_text.len() - source_text.len();
    let document = Document::parse(source_text).map_err(|_| {
        typed_diagnostic(
            MetaDiagnosticCode::ProviderUnavailable,
            "metadata descriptor is not valid XML",
            None,
        )
    })?;
    let source_node = meta_event_subscription_source_node(&document).map_err(|message| {
        typed_diagnostic(
            MetaDiagnosticCode::ProviderUnavailable,
            message,
            Some("relation"),
        )
    })?;
    if mode != RelationEditMode::Replace {
        let range = source_node.range();
        let indent = meta_edit_line_indent(source_text, range.start);
        let replacement = super::xml_model::edit_meta_event_subscription_members(
            source_text,
            source_node,
            mode,
            &requested,
            &indent,
        )
        .map_err(|message| {
            typed_diagnostic(
                MetaDiagnosticCode::InvalidArguments,
                message,
                Some("relation"),
            )
        })?;
        let range = range.start + source_offset..range.end + source_offset;
        drop(document);
        xml_text.replace_range(range, &replacement);
        return Ok(());
    }
    // A replace operation is also the repair path for a syntactically readable
    // legacy TypeDescription source. Failure to project the old wire value into
    // the logical algebra must not prevent replacing it with a valid target.
    let current = parse_meta_event_subscription_source(source_node).ok();
    // `v8:TypeId` members name types of the extended configuration that the
    // logical algebra cannot express; replace acts on logical members only
    // and keeps them verbatim (#1361).
    let kept_type_ids = current
        .as_ref()
        .map(|current| current.type_ids.clone())
        .unwrap_or_default();
    let requested = canonical_meta_event_sources(&requested);
    if current
        .as_ref()
        .is_some_and(|current| canonical_meta_event_sources(&current.sources) == requested)
    {
        return Ok(());
    }
    let range = source_node.range();
    let range = range.start + source_offset..range.end + source_offset;
    let indent = meta_edit_line_indent(xml_text, range.start);
    let current_source = &xml_text[range.clone()];
    let replacement_eol_source = if current_source
        .as_bytes()
        .iter()
        .any(|byte| matches!(*byte, b'\r' | b'\n'))
    {
        current_source
    } else {
        xml_text.as_str()
    };
    let replacement_snapshot = SourceTextSnapshot::from_bytes(replacement_eol_source.as_bytes())
        .map_err(|error| {
            typed_diagnostic(
                MetaDiagnosticCode::ProviderUnavailable,
                format!("metadata descriptor snapshot failed: {error}"),
                Some("relation"),
            )
        })?;
    let replacement_eol =
        resolve_observed_line_ending(&replacement_snapshot, None).map_err(|error| {
            typed_diagnostic(
                MetaDiagnosticCode::ValidationFailed,
                format!("metadata descriptor EOL policy failed: {error}"),
                Some("relation"),
            )
        })?;
    let replacement =
        emit_meta_event_subscription_source(&indent, &requested, &kept_type_ids, source_node)
            .map_err(|message| {
                typed_diagnostic(
                    MetaDiagnosticCode::InvalidArguments,
                    message,
                    Some("relation"),
                )
            })?;
    let replacement = meta_edit_lf_to_eol(replacement.trim_start(), replacement_eol);
    drop(document);
    xml_text.replace_range(range, &replacement);
    Ok(())
}

pub fn typed_template_primary_path(
    template_type: unica_metadata::validation_subject::MetadataTemplateType,
) -> &'static str {
    match template_type {
        unica_metadata::validation_subject::MetadataTemplateType::HtmlDocument
        | unica_metadata::validation_subject::MetadataTemplateType::SpreadsheetDocument
        | unica_metadata::validation_subject::MetadataTemplateType::DataCompositionSchema
        | unica_metadata::validation_subject::MetadataTemplateType::DataCompositionAppearanceTemplate => "Ext/Template.xml",
        unica_metadata::validation_subject::MetadataTemplateType::TextDocument => "Ext/Template.txt",
        unica_metadata::validation_subject::MetadataTemplateType::BinaryData | unica_metadata::validation_subject::MetadataTemplateType::AddIn => "Ext/Template.bin",
    }
}

pub fn apply_typed_operations_to_image_with_seed(
    xml_text: &mut String,
    operations: &[unica_metadata::MetaEditOperation],
    lang: &str,
    seed: &[u8],
) -> Result<(), unica_metadata::request::MetaFailure> {
    use sha2::{Digest, Sha256};

    let mut counter = 0_u64;
    let mut next_uuid = || {
        let mut hasher = Sha256::new();
        hasher.update(b"unica-v13-metadata-uuid-v1\0");
        hasher.update(seed);
        hasher.update(counter.to_be_bytes());
        counter = counter.saturating_add(1);
        let digest = hasher.finalize();
        let mut bytes = [0_u8; 16];
        bytes.copy_from_slice(&digest[..16]);
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        uuid::Uuid::from_bytes(bytes).to_string()
    };
    apply_typed_operations_with_uuid(xml_text, operations, lang, &mut next_uuid).map(|_| ())
}

pub fn typed_child_storage_profile(collection: MetaCollection) -> Option<TypedChildStorageProfile> {
    match collection {
        MetaCollection::Forms => Some(TypedChildStorageProfile {
            directory: "Forms",
            resource: MetaPublicationResource::Form,
            descriptor: TypedChildDescriptorStorage::Standalone,
        }),
        MetaCollection::Templates => Some(TypedChildStorageProfile {
            directory: "Templates",
            resource: MetaPublicationResource::Template,
            descriptor: TypedChildDescriptorStorage::Standalone,
        }),
        MetaCollection::Commands => Some(TYPED_COMMAND_STORAGE_PROFILE),
        _ => None,
    }
}

#[derive(Debug)]
pub struct TypedChildFootprintProfile {
    pub logical_profile: unica_metadata::validation_subject::MetadataChildProfile,
    pub required_files: BTreeSet<PathBuf>,
    pub optional_files: BTreeSet<PathBuf>,
}

pub fn typed_child_footprint_profile(
    collection: MetaCollection,
    template_type: Option<unica_metadata::validation_subject::MetadataTemplateType>,
    child: &MetadataAddress,
) -> Result<TypedChildFootprintProfile, unica_metadata::request::MetaFailure> {
    let paths = |values: &[&str]| values.iter().map(PathBuf::from).collect::<BTreeSet<_>>();
    match collection {
        MetaCollection::Forms => Ok(TypedChildFootprintProfile {
            logical_profile: unica_metadata::validation_subject::MetadataChildProfile::Form,
            required_files: paths(&[TYPED_FORM_CONTENT_PATH]),
            optional_files: paths(&[TYPED_FORM_MODULE_PATH]),
        }),
        MetaCollection::Commands => Ok(TypedChildFootprintProfile {
            logical_profile: unica_metadata::validation_subject::MetadataChildProfile::Command,
            required_files: BTreeSet::new(),
            optional_files: paths(&[TYPED_COMMAND_MODULE_PATH]),
        }),
        MetaCollection::Templates => {
            let template_type = template_type.ok_or_else(|| {
                typed_child_resource_failure(
                    child,
                    "template payload has no closed TemplateType evidence",
                )
            })?;
            Ok(TypedChildFootprintProfile {
                logical_profile: unica_metadata::validation_subject::MetadataChildProfile::Template(
                    template_type,
                ),
                required_files: paths(&[typed_template_primary_path(template_type)]),
                optional_files: BTreeSet::new(),
            })
        }
        _ => unreachable!(),
    }
}

pub const TYPED_FORM_CONTENT_PATH: &str = "Ext/Form.xml";

pub const TYPED_ORDINARY_FORM_CONTENT_PATH: &str = "Ext/Form.bin";

/// A managed form's module. Designer nests it one level below the other `Ext`
/// members — `Ext/Form/Module.bsl`, not `Ext/Module.bsl`, which is where an
/// *object* module lives. Every other reader in the crate already uses this
/// path; the footprint contract used to disagree with them (issue #360).
pub const TYPED_FORM_MODULE_PATH: &str = "Ext/Form/Module.bsl";

pub fn typed_template_page_path(page: &str) -> PathBuf {
    PathBuf::from(format!("Ext/Template/{page}.html"))
}

/// The payload members Unica models for a child: the ones it parses, rewrites
/// and can address. Everything else a real payload holds is retained instead
/// (see [`typed_child_retained_payload`]). Both the planner and the validator
/// derive their expectations from here, so neither can drift from the other.
pub fn typed_child_modelled_payload(
    profile: unica_metadata::validation_subject::MetadataChildProfile,
    has_module: bool,
    html_pages: &[String],
) -> BTreeSet<PathBuf> {
    let mut files = BTreeSet::new();
    match profile {
        unica_metadata::validation_subject::MetadataChildProfile::OrdinaryForm => {
            files.insert(PathBuf::from(TYPED_ORDINARY_FORM_CONTENT_PATH));
        }
        unica_metadata::validation_subject::MetadataChildProfile::Form => {
            files.insert(PathBuf::from(TYPED_FORM_CONTENT_PATH));
            if has_module {
                files.insert(PathBuf::from(TYPED_FORM_MODULE_PATH));
            }
        }
        unica_metadata::validation_subject::MetadataChildProfile::Command => {
            if has_module {
                files.insert(PathBuf::from(TYPED_COMMAND_MODULE_PATH));
            }
        }
        unica_metadata::validation_subject::MetadataChildProfile::Template(template_type) => {
            files.insert(PathBuf::from(typed_template_primary_path(template_type)));
            if template_type
                == unica_metadata::validation_subject::MetadataTemplateType::HtmlDocument
            {
                files.extend(html_pages.iter().map(|page| typed_template_page_path(page)));
            }
        }
    }
    files
}

/// Payload members the platform writes beside a child that Unica carries
/// verbatim instead of interpreting. Measured against a real 8.3.27 Designer
/// dump: form help and its assets, per-item pictures, HTML template assets.
///
/// The shapes stay closed so a mutation still refuses to touch a child whose
/// directory holds bytes this contract does not recognise.
pub fn typed_child_retained_payload(
    profile: unica_metadata::validation_subject::MetadataChildProfile,
    relative: &Path,
) -> bool {
    match profile {
        unica_metadata::validation_subject::MetadataChildProfile::OrdinaryForm => {
            relative == Path::new("Ext/Help.xml") || relative.starts_with("Ext/Help")
        }
        unica_metadata::validation_subject::MetadataChildProfile::Form => {
            relative == Path::new("Ext/Help.xml")
                || relative.starts_with("Ext/Help")
                || relative.starts_with("Ext/Form/Items")
        }
        unica_metadata::validation_subject::MetadataChildProfile::Template(
            unica_metadata::validation_subject::MetadataTemplateType::HtmlDocument,
        ) => relative.starts_with("Ext/Template/_files"),
        unica_metadata::validation_subject::MetadataChildProfile::Command
        | unica_metadata::validation_subject::MetadataChildProfile::Template(_) => false,
    }
}

/// The directory topology of a child payload is exactly the parent closure of
/// its files: every directory holds something, and nothing holds nothing. That
/// single rule reproduces each shape the platform writes and still rejects a
/// stray empty directory.
pub fn typed_child_payload_directories<'a>(
    files: impl IntoIterator<Item = &'a PathBuf>,
) -> BTreeSet<PathBuf> {
    let mut directories = BTreeSet::new();
    for file in files {
        let mut next = file.parent();
        while let Some(directory) = next {
            directories.insert(directory.to_path_buf());
            if directory.as_os_str().is_empty() {
                break;
            }
            next = directory.parent();
        }
    }
    directories
}

pub fn typed_child_directory_kind(
    relative: &Path,
) -> unica_metadata::validation_subject::MetadataChildDirectoryKind {
    if relative.as_os_str().is_empty() {
        unica_metadata::validation_subject::MetadataChildDirectoryKind::Root
    } else if relative == Path::new("Ext") {
        unica_metadata::validation_subject::MetadataChildDirectoryKind::Extension
    } else if relative == Path::new("Ext/Template") {
        unica_metadata::validation_subject::MetadataChildDirectoryKind::HtmlPages
    } else {
        unica_metadata::validation_subject::MetadataChildDirectoryKind::Nested
    }
}

pub fn validate_typed_child_footprint(
    collection: MetaCollection,
    template_type: Option<unica_metadata::validation_subject::MetadataTemplateType>,
    child: &MetadataAddress,
    files: &[(PathBuf, Vec<u8>)],
    directories: &[PathBuf],
) -> Result<
    unica_metadata::validation_subject::MetadataChildFootprintEvidence,
    unica_metadata::request::MetaFailure,
> {
    let profile = typed_child_footprint_profile(collection, template_type, child)?;
    validate_child_footprint_profile(profile, child, files, directories)
}

pub fn validate_child_footprint_profile(
    profile: TypedChildFootprintProfile,
    child: &MetadataAddress,
    files: &[(PathBuf, Vec<u8>)],
    directories: &[PathBuf],
) -> Result<
    unica_metadata::validation_subject::MetadataChildFootprintEvidence,
    unica_metadata::request::MetaFailure,
> {
    let mut required_files = profile.required_files.clone();
    if profile.logical_profile
        == unica_metadata::validation_subject::MetadataChildProfile::Template(
            unica_metadata::validation_subject::MetadataTemplateType::HtmlDocument,
        )
    {
        let descriptor = files
            .iter()
            .find(|(relative, _)| relative == Path::new("Ext/Template.xml"))
            .ok_or_else(|| {
                typed_child_resource_failure(child, "HTML template descriptor is unavailable")
            })?;
        let pages = super::validation::html_template_page_names(&descriptor.1)
            .map_err(|message| typed_child_resource_failure(child, &message))?;
        required_files.extend(
            pages
                .into_iter()
                .map(|page| PathBuf::from(format!("Ext/Template/{page}.html"))),
        );
    }
    let observed_files = files
        .iter()
        .map(|(relative, _)| relative.clone())
        .collect::<BTreeSet<_>>();
    let modelled_files = required_files
        .union(&profile.optional_files)
        .cloned()
        .collect::<BTreeSet<_>>();
    let retained = observed_files
        .difference(&modelled_files)
        .cloned()
        .collect::<Vec<_>>();
    if !required_files.is_subset(&observed_files)
        || observed_files.len() != files.len()
        || !retained
            .iter()
            .all(|relative| typed_child_retained_payload(profile.logical_profile, relative))
    {
        return Err(typed_child_resource_failure(
            child,
            "child payload does not contain its exact required resource set",
        ));
    }

    let observed_directories = directories.iter().cloned().collect::<BTreeSet<_>>();
    let expected_directories = typed_child_payload_directories(&observed_files);
    if observed_directories != expected_directories
        || observed_directories.len() != directories.len()
    {
        return Err(typed_child_topology_failure(
            child,
            "child payload does not contain its exact required directory topology",
        ));
    }

    Ok(
        unica_metadata::validation_subject::MetadataChildFootprintEvidence {
            child: child.clone(),
            profile: profile.logical_profile,
            directories: observed_directories
                .iter()
                .map(|relative| typed_child_directory_kind(relative))
                .collect(),
            retained,
        },
    )
}

pub fn typed_child_resource_failure(
    child: &MetadataAddress,
    message: &str,
) -> unica_metadata::request::MetaFailure {
    typed_diagnostic(
        MetaDiagnosticCode::ProviderUnavailable,
        format!("{message}: {child}"),
        Some("resources.child.payload"),
    )
    .with_metadata_path(child.clone())
    .into()
}

pub fn typed_child_topology_failure(
    child: &MetadataAddress,
    message: &str,
) -> unica_metadata::request::MetaFailure {
    typed_diagnostic(
        MetaDiagnosticCode::ProviderUnavailable,
        format!("{message}: {child}"),
        Some("resources.child.topology"),
    )
    .with_metadata_path(child.clone())
    .into()
}

pub fn typed_child_descriptor_image(
    owner_xml: &str,
    tag: &str,
    name: &str,
) -> Result<Vec<u8>, unica_metadata::request::MetaFailure> {
    let version = crate::dialect::root_version::of_set(owner_xml);
    typed_child_element_xml(owner_xml, tag, name)
        .map(|child_xml| wrap_standalone_descriptor(&child_xml, &version))
}

/// A standalone descriptor of one child in the format `version` of its set.
pub fn wrap_standalone_descriptor(child_xml: &str, version: &str) -> Vec<u8> {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<MetaDataObject {} version=\"{}\">\n{}\n</MetaDataObject>",
        crate::template_catalog::meta_xmlns_decl(version),
        version,
        child_xml
    )
    .into_bytes()
}

pub fn typed_child_element_xml(
    owner_xml: &str,
    tag: &str,
    name: &str,
) -> Result<String, unica_metadata::request::MetaFailure> {
    let document = Document::parse(owner_xml.trim_start_matches('\u{feff}')).map_err(|_| {
        unica_metadata::request::MetaFailure::from(typed_diagnostic(
            MetaDiagnosticCode::ProviderUnavailable,
            "typed owner post-image is not valid XML",
            None,
        ))
    })?;
    let child = document
        .descendants()
        .filter(|node| node.is_element() && node.tag_name().name() == tag)
        .find(|node| meta_edit_child_object_name(*node).as_deref() == Some(name))
        .ok_or_else(|| {
            unica_metadata::request::MetaFailure::from(typed_diagnostic(
                MetaDiagnosticCode::ProviderUnavailable,
                "typed child descriptor is missing from owner post-image",
                Some("elements"),
            ))
        })?;
    Ok(owner_xml[child.range()].to_string())
}

pub fn restore_initial_empty_top_child_objects(pre_image: &str, post_image: &mut String) {
    let Ok(pre_document) = Document::parse(pre_image) else {
        return;
    };
    let Ok(pre_object) = meta_edit_object_node(&pre_document) else {
        return;
    };
    let Some(pre_children) = unica_xml_format::read::child_element(pre_object, "ChildObjects")
    else {
        return;
    };
    let pre_range = pre_children.range();
    let pre_source = &pre_image[pre_range.clone()];
    if pre_children.children().any(|child| child.is_element()) {
        return;
    }

    let Ok(post_document) = Document::parse(post_image.as_str()) else {
        return;
    };
    let Ok(post_object) = meta_edit_object_node(&post_document) else {
        return;
    };
    let Some(post_children) = unica_xml_format::read::child_element(post_object, "ChildObjects")
    else {
        return;
    };
    if post_children.children().any(|child| child.is_element()) {
        return;
    }
    let post_range = post_children.range();
    drop(post_document);
    post_image.replace_range(post_range, pre_source);
}

/// Top-level owner `ChildObjects` children whose descriptors live in their
/// own files (`Forms/<Name>.xml`, `Templates/<Name>.xml`).
pub const STANDALONE_CHILD_TAGS: [(MetaCollection, &str); 2] = [
    (MetaCollection::Forms, "Form"),
    (MetaCollection::Templates, "Template"),
];

/// Names of standalone children that an owner image describes inline.
pub fn inline_standalone_child_names(owner_xml: &str) -> BTreeSet<(&'static str, String)> {
    let mut names = BTreeSet::new();
    let Ok(document) = Document::parse(owner_xml.trim_start_matches('\u{feff}')) else {
        return names;
    };
    let Ok(object) = meta_edit_object_node(&document) else {
        return names;
    };
    let Some(children) = unica_xml_format::read::child_element(object, "ChildObjects") else {
        return names;
    };
    for (_, tag) in STANDALONE_CHILD_TAGS {
        for child in unica_xml_format::read::child_elements(children, tag) {
            if let Some(name) = meta_edit_child_object_name(child) {
                names.insert((tag, name));
            }
        }
    }
    names
}

/// The platform registers forms and templates in the owner by name only. A
/// typed update or removal edits the element's `Properties`, so the working
/// image temporarily carries the standalone descriptor in place of the name;
/// [`collapse_standalone_child_descriptors`] restores the reference after the
/// child resources are planned. A child whose descriptor cannot be read or
/// spliced keeps its reference and fails later as an unknown element.
pub fn expand_standalone_children_for_operations(
    reader: &dyn unica_source_contract::discovery::ProjectDiscoveryRead,
    xml: &mut String,
    descriptor_path: &Path,
    operations: &[MetaEditOperation],
) {
    let mut targets = Vec::<(MetaCollection, String)>::new();
    for operation in operations {
        match operation {
            MetaEditOperation::Update {
                collection,
                scope: None,
                elements,
            } => targets.extend(
                elements
                    .iter()
                    .map(|element| (*collection, element.name.clone())),
            ),
            MetaEditOperation::Remove {
                collection,
                scope: None,
                names,
            } => targets.extend(names.iter().map(|name| (*collection, name.clone()))),
            _ => {}
        }
    }
    let object_dir = descriptor_path.with_extension("");
    for (collection, name) in targets {
        let Some((_, tag)) = STANDALONE_CHILD_TAGS
            .iter()
            .find(|(candidate, _)| *candidate == collection)
        else {
            continue;
        };
        let Some(profile) = typed_child_storage_profile(collection) else {
            continue;
        };
        let reference = {
            let Ok(document) = Document::parse(xml.as_str()) else {
                return;
            };
            let Ok(object) = meta_edit_object_node(&document) else {
                return;
            };
            let Some(children) = unica_xml_format::read::child_element(object, "ChildObjects")
            else {
                return;
            };
            unica_xml_format::read::child_elements(children, tag)
                .into_iter()
                .filter(|child| !child.children().any(|node| node.is_element()))
                .find_map(|child| {
                    let text = unica_xml_format::read::direct_text(child)
                        .trim()
                        .to_string();
                    metadata_name_eq(&text, &name).then(|| (child.range(), text))
                })
        };
        let Some((range, physical_name)) = reference else {
            continue;
        };
        let path = object_dir
            .join(profile.directory)
            .join(format!("{physical_name}.xml"));
        let Ok(bytes) = unica_source_designer::read::read_bytes(reader, &path) else {
            continue;
        };
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        let text = text.trim_start_matches('\u{feff}');
        let element = {
            let Ok(document) = Document::parse(text) else {
                continue;
            };
            let Some(child) = document
                .root_element()
                .children()
                .find(|node| node.is_element() && node.tag_name().name() == *tag)
            else {
                continue;
            };
            if meta_edit_child_object_name(child)
                .is_none_or(|candidate| !metadata_name_eq(&candidate, &physical_name))
            {
                continue;
            }
            text[child.range()].to_string()
        };
        let mut expanded = xml.clone();
        expanded.replace_range(range, &element);
        if Document::parse(&expanded).is_ok() {
            *xml = expanded;
        }
    }
}

/// Replace every inline form or template that the initial owner image did not
/// already describe inline with the platform's by-name registration.
pub fn collapse_standalone_child_descriptors(pre_image: &str, post_image: &mut String) {
    let initially_inline = inline_standalone_child_names(pre_image);
    collapse_children(post_image, &|tag, name, _| {
        !initially_inline.iter().any(|(inline_tag, inline_name)| {
            *inline_tag == tag && metadata_name_eq(inline_name, name)
        })
    });
}

/// Legacy inline form and template registrations of an edited owner (#1370):
/// before #1325 the owner carried the whole description next to the
/// standalone `Forms/<Name>.xml` or `Templates/<Name>.xml`, and 1C 8.3.27
/// then imports the configuration endlessly. Each inline registration whose
/// standalone descriptor `has_descriptor` becomes the by-name reference; the
/// collapsed `(tag, name)` pairs are returned for the plan's warning.
pub fn collapse_legacy_inline_children(
    image: &mut String,
    has_descriptor: &dyn Fn(&'static str, &str) -> bool,
) -> Vec<(&'static str, String)> {
    collapse_children(image, &|tag, name, inline| {
        inline && has_descriptor(tag, name)
    })
}

/// Rewrite to `<Tag>Name</Tag>` each form or template child that `collapse`
/// selects by tag, name and whether it is described inline; return the
/// inline ones rewritten.
fn collapse_children(
    post_image: &mut String,
    collapse: &dyn Fn(&'static str, &str, bool) -> bool,
) -> Vec<(&'static str, String)> {
    let mut collapsed = Vec::new();
    let replacements = {
        let Ok(document) = Document::parse(post_image.as_str()) else {
            return collapsed;
        };
        let Ok(object) = meta_edit_object_node(&document) else {
            return collapsed;
        };
        let Some(children) = unica_xml_format::read::child_element(object, "ChildObjects") else {
            return collapsed;
        };
        let mut replacements = Vec::new();
        for (_, tag) in STANDALONE_CHILD_TAGS {
            for child in unica_xml_format::read::child_elements(children, tag) {
                let Some(name) = meta_edit_child_object_name(child) else {
                    continue;
                };
                let inline = child.children().any(|node| node.is_element());
                if !collapse(tag, &name, inline) {
                    continue;
                }
                if inline {
                    collapsed.push((tag, name.clone()));
                }
                // Keep the element's own qualified name, so an owner that
                // spells MDClasses elements with a prefix stays in that
                // namespace.
                let range = child.range();
                let open = &post_image[range.start + 1..range.end];
                let qname_end = open
                    .find(|ch: char| ch.is_whitespace() || ch == '>' || ch == '/')
                    .unwrap_or(open.len());
                let qname = &open[..qname_end];
                replacements.push((
                    range,
                    format!(
                        "<{qname}>{}</{qname}>",
                        unica_xml_format::text::escape_xml(&name)
                    ),
                ));
            }
        }
        replacements
    };
    let mut replacements = replacements;
    replacements.sort_by_key(|(range, _)| std::cmp::Reverse(range.start));
    for (range, reference) in replacements {
        post_image.replace_range(range, &reference);
    }
    collapsed
}

#[cfg(test)]
mod legacy_inline_collapse_tests {
    use super::collapse_legacy_inline_children;

    /// An inline form or template with a standalone descriptor becomes the
    /// by-name reference in the owner's own namespace prefix; one without a
    /// descriptor, a by-name reference and an inline command stay.
    #[test]
    fn only_described_inline_forms_and_templates_are_collapsed() {
        let owner = concat!(
            "<md:MetaDataObject xmlns:md=\"http://v8.1c.ru/8.3/MDClasses\" version=\"2.20\">",
            "<md:Catalog uuid=\"1\"><md:Properties><md:Name>Items</md:Name></md:Properties>",
            "<md:ChildObjects>",
            "<md:Form uuid=\"2\"><md:Properties><md:Name>Main</md:Name></md:Properties></md:Form>",
            "<md:Form uuid=\"3\"><md:Properties><md:Name>Orphan</md:Name></md:Properties></md:Form>",
            "<md:Form>List</md:Form>",
            "<md:Template uuid=\"4\"><md:Properties><md:Name>Print</md:Name></md:Properties></md:Template>",
            "<md:Command uuid=\"5\"><md:Properties><md:Name>Open</md:Name></md:Properties></md:Command>",
            "</md:ChildObjects></md:Catalog></md:MetaDataObject>"
        );
        let mut image = owner.to_string();
        let collapsed = collapse_legacy_inline_children(&mut image, &|tag, name| {
            matches!(
                (tag, name),
                ("Form", "Main") | ("Form", "List") | ("Template", "Print")
            )
        });
        assert_eq!(
            collapsed,
            vec![
                ("Form", "Main".to_string()),
                ("Template", "Print".to_string())
            ]
        );
        assert!(image.contains("<md:Form>Main</md:Form>"), "{image}");
        assert!(
            image.contains("<md:Template>Print</md:Template>"),
            "{image}"
        );
        assert!(image.contains("<md:Name>Orphan</md:Name>"), "{image}");
        assert!(image.contains("<md:Form>List</md:Form>"), "{image}");
        assert!(image.contains("<md:Name>Open</md:Name>"), "{image}");
    }
}

#[cfg(test)]
#[path = "../tests/platform/edit_empty_child_objects.rs"]
mod empty_child_objects_tests;

#[cfg(test)]
#[path = "../tests/platform/dump_parity.rs"]
mod dump_parity_tests;

#[cfg(test)]
#[path = "../tests/platform/edit_dimension_deny.rs"]
mod dimension_deny_tests;

#[cfg(test)]
#[path = "../tests/platform/edit_attribute_copy.rs"]
mod attribute_copy_tests;

#[cfg(test)]
#[path = "../tests/platform/edit_catalog_code_series.rs"]
mod catalog_code_series_tests;

#[cfg(test)]
mod observed_type_property_tests {
    use super::*;

    fn descriptor(type_body: &str) -> String {
        format!("\u{feff}<MetaDataObject xmlns=\"http://v8.1c.ru/8.3/MDClasses\" xmlns:v8=\"http://v8.1c.ru/8.1/data/core\" xmlns:cfg=\"http://v8.1c.ru/8.1/data/enterprise/current-config\" version=\"2.20\"><Constant uuid=\"22222222-2222-4222-8222-222222222222\"><Properties><Name>Objects</Name>\r\n<Comment>before</Comment><Type>{type_body}</Type></Properties></Constant></MetaDataObject>")
    }

    fn changes(include_type: bool) -> MetaPropertyChanges {
        let mut values = vec![MetaPropertyInput::new(
            "Comment",
            MetaPropertyValue::String("after".into()),
        )];
        if include_type {
            values.push(MetaPropertyInput::new(
                "Type",
                MetaPropertyValue::Type(
                    MetadataType::new(vec![MetadataTypeVariant::Boolean]).unwrap(),
                ),
            ));
        }
        MetaPropertyChanges::convert(MetadataKind::Constant, values).unwrap()
    }

    const READONLY_TYPES: &[&str] = &[
        "<v8:TypeId>cc442f88-d708-4a83-af58-60c85a5d28a8</v8:TypeId>",
        "<v8:TypeSet>cfg:Characteristic.Properties</v8:TypeSet>",
        "<v8:Type>cfg:CatalogObject.Items</v8:Type>",
        "<v8:Type>cfg:InformationRegisterRecordSet.Facts</v8:Type>",
    ];

    #[test]
    fn object_and_record_set_replacement_refuses_before_any_property_is_written() {
        for body in &READONLY_TYPES[2..] {
            let before = descriptor(body);
            let mut after = before.clone();
            let error = apply_typed_properties(&mut after, &changes(true), "ru").unwrap_err();
            assert_eq!(error.field.as_deref(), Some("values.Type"));
            assert_eq!(before, after);
        }
    }

    #[test]
    fn independent_property_keeps_readonly_type_bytes() {
        for body in READONLY_TYPES {
            let before = descriptor(body);
            let mut after = before.clone();
            apply_typed_properties(&mut after, &changes(false), "ru").unwrap();
            assert_eq!(
                after,
                before.replace("<Comment>before</Comment>", "<Comment>after</Comment>")
            );
        }
    }

    #[test]
    fn legacy_readonly_types_can_be_explicitly_replaced() {
        for body in &READONLY_TYPES[..2] {
            let mut after = descriptor(body);
            apply_typed_properties(&mut after, &changes(true), "ru").unwrap();
            assert!(after.contains("xs:boolean"));
            assert!(after.contains("<Comment>after</Comment>"));
            assert!(!after.contains(body));
        }
    }

    #[test]
    fn editable_reference_type_can_still_be_replaced() {
        let before = descriptor("<v8:Type>cfg:CatalogRef.Items</v8:Type>");
        let mut after = before;
        apply_typed_properties(&mut after, &changes(true), "ru").unwrap();
        assert!(after.contains("xs:boolean"));
        assert!(after.contains("<Comment>after</Comment>"));
        assert!(!after.contains("cfg:CatalogRef.Items"));
    }
}

#[cfg(test)]
mod prefixed_property_writer_tests {
    use super::apply_typed_properties;
    use unica_metadata::{
        MetaPropertyChanges, MetaPropertyInput, MetaPropertyValue, MetaPropertyValueKind,
        MetadataKind, MetadataType, MetadataTypeVariant, METADATA_PROPERTY_SPECS,
    };

    const MD: &str = "http://v8.1c.ru/8.3/MDClasses";

    /// The same descriptor with every MDClasses element under the `md:`
    /// prefix and no default namespace.
    fn prefixed(source: &str) -> String {
        let doc = roxmltree::Document::parse(source.trim_start_matches('\u{feff}')).unwrap();
        let offset = source.len() - source.trim_start_matches('\u{feff}').len();
        let mut inserts = Vec::new();
        for node in doc
            .descendants()
            .filter(|node| node.is_element() && node.tag_name().namespace() == Some(MD))
        {
            let range = node.range();
            inserts.push(offset + range.start + 1);
            if let Some(close) = source[offset + range.start..offset + range.end].rfind("</") {
                inserts.push(offset + range.start + close + 2);
            }
        }
        inserts.sort_unstable_by(|a, b| b.cmp(a));
        let mut text = source.to_string();
        for at in inserts {
            text.insert_str(at, "md:");
        }
        text.replacen(&format!("xmlns=\"{MD}\""), &format!("xmlns:md=\"{MD}\""), 1)
    }

    fn unprefixed(source: &str) -> String {
        source.replace("<md:", "<").replace("</md:", "</").replacen(
            &format!("xmlns:md=\"{MD}\""),
            &format!("xmlns=\"{MD}\""),
            1,
        )
    }

    /// A value different from the current one, accepted by the registry.
    fn changed_value(
        kind: MetadataKind,
        spec: &unica_metadata::MetadataPropertySpec,
        current: &str,
    ) -> Option<MetaPropertyChanges> {
        let candidates: Vec<MetaPropertyValue> = match spec.value_kind {
            MetaPropertyValueKind::Type => vec![MetaPropertyValue::Type(
                MetadataType::new(vec![MetadataTypeVariant::Boolean]).unwrap(),
            )],
            MetaPropertyValueKind::Boolean => {
                vec![MetaPropertyValue::Boolean(current.trim() != "true")]
            }
            MetaPropertyValueKind::UnsignedInteger => {
                let value = current.trim().parse::<u32>().unwrap_or(0);
                vec![MetaPropertyValue::UnsignedInteger(value + 1)]
            }
            MetaPropertyValueKind::String if !spec.enum_values.is_empty() => spec
                .enum_values
                .iter()
                .filter(|value| **value != current.trim())
                .map(|value| MetaPropertyValue::String((*value).to_string()))
                .collect(),
            MetaPropertyValueKind::String => [
                "Changed",
                "9",
                "A9",
                "Constant.Probe",
                "CommonModule.Probe.Handle",
            ]
            .into_iter()
            .filter(|value| *value != current.trim())
            .map(|value| MetaPropertyValue::String(value.to_string()))
            .collect(),
        };
        candidates.into_iter().find_map(|value| {
            MetaPropertyChanges::convert(
                kind,
                vec![MetaPropertyInput::new(spec.public_name, value)],
            )
            .ok()
        })
    }

    fn current_text(source: &str, tag: &str) -> Option<String> {
        let doc = roxmltree::Document::parse(source.trim_start_matches('\u{feff}')).ok()?;
        let properties = doc
            .root_element()
            .children()
            .find(|node| node.is_element())?
            .children()
            .find(|node| node.is_element() && node.tag_name().name() == "Properties")?;
        let property = properties
            .children()
            .find(|node| node.is_element() && node.tag_name().name() == tag)?;
        Some(property.text().unwrap_or("").to_string())
    }

    fn elements(source: &str) -> Vec<(Option<String>, String)> {
        let doc = roxmltree::Document::parse(source.trim_start_matches('\u{feff}')).unwrap();
        doc.descendants()
            .filter(|node| node.is_element())
            .map(|node| {
                (
                    node.tag_name().namespace().map(str::to_string),
                    node.tag_name().name().to_string(),
                )
            })
            .collect()
    }

    #[test]
    fn scalar_shell_keeps_the_qualified_name_and_only_namespace_declarations() {
        use super::scalar_element_shell;
        assert_eq!(
            scalar_element_shell(
                r#"<md:Comment xmlns:note="urn:a>b/c" note:x='1>2'>v</md:Comment>"#
            ),
            (
                r#"<md:Comment xmlns:note="urn:a>b/c""#.to_string(),
                "md:Comment"
            )
        );
        assert_eq!(
            scalar_element_shell("<md:Comment />"),
            ("<md:Comment".to_string(), "md:Comment")
        );
        assert_eq!(
            scalar_element_shell(r#"<Comment xmlns = "http://v8.1c.ru/8.3/MDClasses">v</Comment>"#),
            (
                r#"<Comment xmlns="http://v8.1c.ru/8.3/MDClasses""#.to_string(),
                "Comment"
            )
        );
        assert_eq!(
            scalar_element_shell("<Comment>v</Comment>"),
            ("<Comment".to_string(), "Comment")
        );
    }

    /// rule: INV.SOURCE.LOCALIZED-STRING-NSTR
    #[test]
    fn member_synonym_keeps_inherited_namespaces_and_carriage_return() {
        let namespaces = r#" xmlns:md="http://v8.1c.ru/8.3/MDClasses" xmlns:other="http://v8.1c.ru/8.3/MDClasses" xmlns:core="http://v8.1c.ru/8.1/data/core""#;
        let original = "<md:Properties><other:Synonym><core:item><core:lang>en</core:lang><core:content>Same</core:content></core:item></other:Synonym></md:Properties>";
        let items = unica_metadata::parse_nstr("en = 'New\rline'").unwrap();
        let mut edited = original.to_string();
        super::meta_edit_set_mltext_values(&mut edited, "Synonym", "\t", &items, namespaces)
            .unwrap();
        assert_eq!(edited, original.replace("Same", "New&#13;line"));
        let saved = edited.clone();
        super::meta_edit_set_mltext_values(&mut edited, "Synonym", "\t", &items, namespaces)
            .unwrap();
        assert_eq!(edited, saved);
    }

    /// rule: INV.SOURCE.OBSERVED-BYTES
    #[test]
    fn balance_restores_record_type_with_bound_namespaces_and_local_layout() {
        use crate::validation_context::READABLE_NS;
        let kind = MetadataKind::AccumulationRegister;
        let (source, _) =
            crate::template_catalog::minimal_metadata_xml_for_tests(kind, "Probe").unwrap();
        let changes = |mode: &str| {
            MetaPropertyChanges::convert(
                kind,
                vec![MetaPropertyInput::new(
                    "RegisterType",
                    MetaPropertyValue::String(mode.into()),
                )],
            )
            .unwrap()
        };
        let mut xml = prefixed(&source);
        apply_typed_properties(&mut xml, &changes("Turnovers"), "ru").unwrap();
        xml = xml
            .replace("xmlns:xr=", "xmlns:r=")
            .replace("<xr:", "<r:")
            .replace("</xr:", "</r:")
            .replace("xmlns:xsi=", "xmlns:schema=")
            .replace("xsi:nil=", "schema:nil=");
        let lf = xml.replace("\r\n", "\n");
        let inline = lf.replacen(
            "<md:StandardAttributes>\n\t\t\t\t",
            "<md:StandardAttributes>",
            1,
        );
        assert_ne!(inline, lf);
        for (mode, turnovers) in [
            ("inline", inline),
            ("CRLF", lf.replace('\n', "\r\n")),
            ("CR", lf.replace('\n', "\r")),
        ] {
            let mut xml = turnovers.clone();

            apply_typed_properties(&mut xml, &changes("Balance"), "ru").unwrap();
            if mode != "inline" {
                assert!(!xml.replace("\r\n", "").contains('\n'), "{mode}");
            }
            let document = roxmltree::Document::parse(xml.trim_start_matches('\u{feff}')).unwrap();
            let record_type = document
                .descendants()
                .find(|node| {
                    node.has_tag_name((READABLE_NS, "StandardAttribute"))
                        && node.attribute("name") == Some("RecordType")
                })
                .unwrap();
            let fill_value = record_type
                .children()
                .find(|node| node.has_tag_name((READABLE_NS, "FillValue")))
                .unwrap();
            assert_eq!(
                fill_value.attribute(("http://www.w3.org/2001/XMLSchema-instance", "nil")),
                Some("true")
            );

            apply_typed_properties(&mut xml, &changes("Turnovers"), "ru").unwrap();
            assert!(
                xml == turnovers,
                "round trip changed bytes in {mode} layout"
            );
        }
    }

    /// Every typed property writes the same change into a prefixed descriptor
    /// as into its default-namespace form: the element keeps the owner's
    /// prefix and stays in MDClasses, and a repeat is a no-op.
    #[test]
    fn every_typed_property_keeps_the_owner_prefix_and_namespace() {
        let mut missing = Vec::new();
        let mut failures = Vec::new();
        for spec in METADATA_PROPERTY_SPECS {
            let mut covered = false;
            for kind in spec.allowed_kinds {
                let Ok((plain, _)) =
                    crate::template_catalog::minimal_metadata_xml_for_tests(*kind, "Probe")
                else {
                    continue;
                };
                let Some(current) = current_text(&plain, spec.xml_name) else {
                    continue;
                };
                let Some(changes) = changed_value(*kind, spec, &current) else {
                    continue;
                };
                let mut plain_after = plain.clone();
                if apply_typed_properties(&mut plain_after, &changes, "ru").is_err()
                    || plain_after == plain
                {
                    continue;
                }
                covered = true;
                let source = prefixed(&plain);
                let mut after = source.clone();
                if let Err(error) = apply_typed_properties(&mut after, &changes, "ru") {
                    failures.push(format!(
                        "{} of {}: {error:?}",
                        spec.public_name,
                        kind.as_str()
                    ));
                    break;
                }
                let label = format!("{} of {}", spec.public_name, kind.as_str());
                if unprefixed(&after) != plain_after {
                    failures.push(format!(
                        "{label}: prefixed result differs from the default-namespace result"
                    ));
                } else if elements(&after) != elements(&plain_after) {
                    failures.push(format!("{label}: element namespaces changed"));
                } else {
                    let mut repeat = after.clone();
                    apply_typed_properties(&mut repeat, &changes, "ru").unwrap();
                    if repeat != after {
                        failures.push(format!("{label}: repeat changed the prefixed descriptor"));
                    }
                }
                break;
            }
            if !covered {
                missing.push(spec.public_name);
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
        assert!(
            missing.is_empty(),
            "no owner template exercises {missing:?}"
        );
    }
}

#[cfg(test)]
mod export_format_tests {
    use unica_metadata::{MetaCollection, MetaElementDefinition, MetadataKind};

    const MD: &str = "http://v8.1c.ru/8.3/MDClasses";

    fn document(xml: &str) -> roxmltree::Document<'_> {
        roxmltree::Document::parse(xml.trim_start_matches('\u{feff}')).unwrap()
    }

    /// The property names of every enumeration value, in document order.
    fn enum_value_properties(xml: &str) -> Vec<Vec<String>> {
        document(xml)
            .descendants()
            .filter(|node| node.has_tag_name((MD, "EnumValue")))
            .map(|value| {
                let properties = value
                    .children()
                    .find(|node| node.has_tag_name((MD, "Properties")))
                    .unwrap();
                properties
                    .children()
                    .filter(|node| node.is_element())
                    .map(|node| node.tag_name().name().to_owned())
                    .collect()
            })
            .collect()
    }

    fn add_enum_value(enum_xml: &str) -> String {
        let mut xml = enum_xml.trim_start_matches('\u{feff}').to_owned();
        let element = MetaElementDefinition {
            name: "Новое".into(),
            synonym: None,
            comment: None,
            r#type: None,
            required: None,
            fill_value: None,
            attributes: vec![],
            position: None,
            template_type: None,
            indexing: None,
            master: None,
            main_filter: None,
            deny_incomplete_values: None,
        };
        let mut next_uuid = || "00000000-0000-4000-8000-000000000001".to_owned();
        super::add_typed_element(
            &mut xml,
            "Enum",
            "СпособыУстановкиКурсаВалюты",
            MetaCollection::EnumValues,
            None,
            &element,
            "ru",
            &mut next_uuid,
        )
        .unwrap();
        xml
    }

    /// rule: INV.SOURCE.WRITABLE-PROFILE
    #[test]
    fn a_new_enumeration_value_has_the_properties_of_its_set_format() {
        for corpus in [
            include_str!("../../../tests/fixtures/formats/platform_xml/2.20/all_kinds/src/Enums/СпособыУстановкиКурсаВалюты.xml"),
            include_str!("../../../tests/fixtures/formats/platform_xml/2.21/all_kinds/src/Enums/СпособыУстановкиКурсаВалюты.xml"),
            include_str!("../../../tests/fixtures/formats/platform_xml/2.22/all_kinds/src/Enums/СпособыУстановкиКурсаВалюты.xml"),
        ] {
            let values = enum_value_properties(&add_enum_value(corpus));
            let (new, existing) = values.split_last().unwrap();
            assert_eq!(new, &existing[0], "{values:?}");
        }
        let written = add_enum_value(include_str!("../../../tests/fixtures/formats/platform_xml/2.21/all_kinds/src/Enums/СпособыУстановкиКурсаВалюты.xml"));
        assert!(written.contains(
            "\t\t\t\t\t<Comment/>\r\n\t\t\t\t\t<Color>auto</Color>\r\n\t\t\t\t</Properties>"
        ));
    }

    /// rule: INV.SOURCE.WRITABLE-PROFILE
    #[test]
    fn a_new_object_declares_the_namespaces_of_its_set_format() {
        for (version, corpus) in [
            ("2.20", include_str!("../../../tests/fixtures/formats/platform_xml/2.20/all_kinds/src/Catalogs/Валюты.xml")),
            ("2.21", include_str!("../../../tests/fixtures/formats/platform_xml/2.21/all_kinds/src/Catalogs/Валюты.xml")),
            ("2.22", include_str!("../../../tests/fixtures/formats/platform_xml/2.22/all_kinds/src/Catalogs/Валюты.xml")),
        ] {
            let context = crate::template_catalog::MinimalTemplateContext::<()> {
                chart_of_accounts: None,
                chart_of_calculation_types: None,
                task: None,
                registered_documents: Vec::new(),
                method_name: None,
                event_source: None,
                event_handler: None,
                event: Some("BeforeWrite"),
                dependencies: Vec::new(),
                language: "ru".to_owned(),
                new_language_code: None,
            };
            let (catalog, _) = crate::template_catalog::minimal_metadata_xml(
                unica_metadata::CreatableKind::Typed(MetadataKind::Catalog),
                "New",
                version,
                &context,
                || "00000000-0000-4000-8000-000000000002".to_owned(),
            )
            .unwrap();
            assert_eq!(
                root_start_tag(&catalog),
                root_start_tag(corpus),
                "{version}"
            );
            let wrapped =
                String::from_utf8(super::wrap_standalone_descriptor("<Template/>", version))
                    .unwrap();
            assert_eq!(
                root_start_tag(&wrapped),
                root_start_tag(corpus),
                "{version}"
            );
        }
    }

    /// rule: INV.SOURCE.WRITABLE-PROFILE
    #[test]
    fn a_new_report_has_the_properties_of_its_set_format() {
        // all_kinds 2.22 (Reports/АнализВерсийОбъектов.xml) writes the
        // analytics schema right after the data composition schema.
        // all_kinds 2.21 adds the auxiliary variant form right after the
        // default variant form.
        for (version, analytics, variant) in [
            ("2.20", false, false),
            ("2.21", false, true),
            ("2.22", true, true),
        ] {
            let context = crate::template_catalog::MinimalTemplateContext::<()> {
                chart_of_accounts: None,
                chart_of_calculation_types: None,
                task: None,
                registered_documents: Vec::new(),
                method_name: None,
                event_source: None,
                event_handler: None,
                event: Some("BeforeWrite"),
                dependencies: Vec::new(),
                language: "ru".to_owned(),
                new_language_code: None,
            };
            let (report, _) = crate::template_catalog::minimal_metadata_xml(
                unica_metadata::CreatableKind::Typed(MetadataKind::Report),
                "New",
                version,
                &context,
                || "00000000-0000-4000-8000-000000000005".to_owned(),
            )
            .unwrap();
            assert_eq!(
                report.contains(
                    "<MainDataCompositionSchema/>\r\n\t\t\t<MainAnalyticsSystemSchema/>\r\n"
                ),
                analytics,
                "{version}: {report}"
            );
            assert_eq!(
                report.matches("MainAnalyticsSystemSchema").count(),
                usize::from(analytics)
            );
            assert_eq!(
                report.contains("<DefaultVariantForm/>\r\n\t\t\t<AuxiliaryVariantForm/>\r\n"),
                variant,
                "{version}: {report}"
            );
            assert_eq!(
                report.matches("AuxiliaryVariantForm").count(),
                usize::from(variant)
            );
        }
    }

    /// The start tag of the root as written, declarations in their order.
    fn root_start_tag(xml: &str) -> &str {
        let start = xml.find("<MetaDataObject").unwrap();
        &xml[start..start + xml[start..].find('>').unwrap()]
    }

    /// rule: INV.SOURCE.WRITABLE-PROFILE
    #[test]
    fn a_form_added_to_an_object_has_the_properties_of_its_set_format() {
        for (corpus, mode) in [
            (include_str!("../../../tests/fixtures/formats/platform_xml/2.20/all_kinds/src/Catalogs/Валюты.xml"), None),
            (include_str!("../../../tests/fixtures/formats/platform_xml/2.21/all_kinds/src/Catalogs/Валюты.xml"), Some("Any")),
            (include_str!("../../../tests/fixtures/formats/platform_xml/2.22/all_kinds/src/Catalogs/Валюты.xml"), Some("Any")),
        ] {
            let mut xml = corpus.trim_start_matches('\u{feff}').to_owned();
            let element = MetaElementDefinition {
                name: "НоваяФорма".into(),
                synonym: None,
                comment: None,
                r#type: None,
                required: None,
                fill_value: None,
                attributes: vec![],
                position: None,
                template_type: None,
                indexing: None,
                master: None,
                main_filter: None,
                deny_incomplete_values: None,
            };
            let mut next_uuid = || "00000000-0000-4000-8000-000000000004".to_owned();
            super::add_typed_element(
                &mut xml,
                "Catalog",
                "Валюты",
                MetaCollection::Forms,
                None,
                &element,
                "ru",
                &mut next_uuid,
            )
            .unwrap();
            let document = document(&xml);
            let form = document
                .descendants()
                .find(|node| {
                    node.has_tag_name((MD, "Form"))
                        && node.descendants().any(|name| {
                            name.has_tag_name((MD, "Name")) && name.text() == Some("НоваяФорма")
                        })
                })
                .unwrap();
            let properties: Vec<_> = form
                .descendants()
                .find(|node| node.has_tag_name((MD, "Properties")))
                .unwrap()
                .children()
                .filter(|node| node.is_element())
                .collect();
            let last = properties.last().unwrap();
            match mode {
                Some(mode) => {
                    assert_eq!(last.tag_name().name(), "UseInInterfaceCompatibilityMode");
                    assert_eq!(last.text(), Some(mode));
                    let before = properties[properties.len() - 2].tag_name().name();
                    assert_eq!(before, "UsePurposes");
                }
                None => assert_eq!(last.tag_name().name(), "UsePurposes"),
            }
        }
    }
}

#[cfg(test)]
mod external_member_identity {
    #[test]
    fn rename_writes_only_the_named_sections_generated_types() {
        let input = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" xmlns:xr="http://v8.1c.ru/8.3/xcf/readable" xmlns:n="urn:note"><ExternalReport><ChildObjects>
<n:TabularSection><Properties><Name>Rows</Name></Properties><InternalInfo><xr:GeneratedType name="Shadow.Rows" category="TabularSection"/></InternalInfo></n:TabularSection>
<TabularSection><InternalInfo><n:GeneratedType name="Extra.Original" category="TabularSection"/><xr:GeneratedType name="ReportTabularSection.Sales.Original" category="TabularSection"/></InternalInfo><Properties><Name>Rows</Name></Properties></TabularSection>
</ChildObjects></ExternalReport></MetaDataObject>"#;
        let mut xml = input.to_owned();
        super::rename_tabular_section_generated_types(&mut xml, "Rows").unwrap();
        assert_eq!(
            xml,
            input.replace(
                "ReportTabularSection.Sales.Original",
                "ReportTabularSection.Sales.Rows"
            )
        );
    }
    #[test]
    fn malformed_siblings_cannot_hide_a_second_member_with_the_requested_name() {
        for tag in ["Attribute", "TabularSection"] {
            let good = format!("<{tag}><Properties><Name>Rows</Name></Properties></{tag}>");
            for malformed in [
                "<Properties><Name>Other</Name><Name>Rows</Name></Properties>",
                "<Properties><Name>Other</Name></Properties><Properties><Name>Rows</Name></Properties>",
            ] {
                let bad = format!("<{tag}>{malformed}</{tag}>");
                for members in [format!("{bad}{good}"), format!("{good}{bad}")] {
                    let xml = format!("<ChildObjects>{members}</ChildObjects>");
                    let doc = roxmltree::Document::parse(&xml).unwrap();
                    assert!(super::find_unique_member(doc.root_element(), tag, "Rows", "ambiguous").is_err());
                }
            }
        }
    }
}
