//! Copies XML identities and references owned by a Designer document or catalog.
//! File admission and publication belong to the source-set planner.
use crate::configuration::{CF_MD_NS as MD, CF_V8_NS as V8, CF_XR_NS as XR};
use roxmltree::{Document, Node};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use unica_address::kinds::NodeKind;
use unica_metadata::identifier::is_1c_identifier;
use unica_metadata::validation_subject::{MetadataChildProfile, MetadataTemplateType};
use unica_source_designer::format_profile::is_writable_root_version;
use unica_source_designer::registration::{cf_edit_child_name_key, seeded_uuid};
use unica_source_designer::roots::root_version_literal;
use uuid::Uuid;

mod ordinary;

const CFG: &str = "http://v8.1c.ru/8.1/data/enterprise/current-config";
const FORM: &str = "http://v8.1c.ru/8.3/xcf/logform";
const XSI: &str = "http://www.w3.org/2001/XMLSchema-instance";
type Edits = Vec<(Range<usize>, String)>;

enum XmlRole<'a> {
    Metadata { kind: &'static str, name: &'a str },
    ManagedForm,
}

// A template's payload, including XML, is authored content. Only standalone
// metadata descriptors and managed form definitions participate in remapping.
fn xml_role<'a>(
    path: &'a Path,
    source_name: &'a str,
    owner_kind: &'static str,
    directory: &'static str,
) -> Result<Option<XmlRole<'a>>, String> {
    let parts = path
        .components()
        .map(|part| match part {
            Component::Normal(part) => part.to_str().ok_or("non-UTF-8 object path"),
            _ => Err("expected a source-set-relative object path"),
        })
        .collect::<Result<Vec<_>, _>>()?;
    let outside = || {
        format!(
            "file is outside {owner_kind}.{source_name}: {}",
            path.display()
        )
    };
    let (kind, name) = match parts.strip_prefix(&[directory]).ok_or_else(outside)? {
        [file] if file.strip_suffix(".xml") == Some(source_name) => (owner_kind, source_name),
        [owner, "Forms", file] if *owner == source_name && file.ends_with(".xml") => {
            ("Form", file.trim_end_matches(".xml"))
        }
        [owner, "Templates", file] if *owner == source_name && file.ends_with(".xml") => {
            ("Template", file.trim_end_matches(".xml"))
        }
        [owner, "Forms", _, "Ext", "Form.xml"] if *owner == source_name => {
            return Ok(Some(XmlRole::ManagedForm));
        }
        [owner, tail @ ..]
            if *owner == source_name
                && tail.last().is_some_and(|file| file.ends_with(".xml"))
                && !tail.contains(&"Ext") =>
        {
            return Err(format!(
                "unsupported object child descriptor {}",
                path.display()
            ));
        }
        [owner, _, ..] if *owner == source_name => return Ok(None),
        _ => return Err(outside()),
    };
    Ok(Some(XmlRole::Metadata { kind, name }))
}

#[derive(Default)]
struct Symbols {
    ids: BTreeMap<Uuid, String>,
    type_ids: BTreeSet<Uuid>,
    generated_names: BTreeMap<String, String>,
}

impl Symbols {
    fn declare(
        &mut self,
        value: &str,
        seed: &str,
        destination: &str,
    ) -> Result<(Uuid, String), String> {
        let id = Uuid::parse_str(value).map_err(|_| format!("invalid owned UUID {value}"))?;
        if id.is_nil() {
            return Err("nil owned UUID".into());
        }
        let new = seeded_uuid(&format!("document-copy\0{seed}\0{destination}\0{id}"));
        if self.ids.insert(id, new.clone()).is_some() {
            return Err(format!("duplicate owned UUID {id}"));
        }
        Ok((id, new))
    }
}

fn child<'a, 'i>(node: Node<'a, 'i>, ns: &str, name: &str) -> Result<Node<'a, 'i>, String> {
    let mut items = node.children().filter(|item| item.has_tag_name((ns, name)));
    let item = items
        .next()
        .ok_or_else(|| format!("missing {name} in {}", node.tag_name().name()))?;
    if items.next().is_some() {
        return Err(format!("ambiguous {name} in {}", node.tag_name().name()));
    }
    Ok(item)
}

fn property_name<'a, 'i>(object: Node<'a, 'i>) -> Result<Node<'a, 'i>, String> {
    child(child(object, MD, "Properties")?, MD, "Name")
}

#[derive(Default)]
struct Children {
    registered_descriptors: BTreeSet<PathBuf>,
    observed_descriptors: BTreeSet<PathBuf>,
    forms: BTreeSet<PathBuf>,
    ordinary_forms: BTreeSet<PathBuf>,
    templates: BTreeMap<PathBuf, String>,
    commands: BTreeSet<PathBuf>,
}

impl Children {
    fn observe(
        &mut self,
        path: &Path,
        kind: &str,
        owner_kind: NodeKind,
        object: Node<'_, '_>,
    ) -> Result<(), String> {
        if kind != owner_kind.as_str() {
            self.observed_descriptors.insert(path.to_owned());
            if kind == "Form" {
                match crate::validation::form_profile(child(object, MD, "Properties")?)? {
                    MetadataChildProfile::Form => {
                        self.forms.insert(path.with_extension(""));
                    }
                    MetadataChildProfile::OrdinaryForm if owner_kind == NodeKind::Document => {
                        self.ordinary_forms.insert(path.with_extension(""));
                    }
                    MetadataChildProfile::OrdinaryForm => {
                        return Err("unsupported ordinary catalog Form.bin".into())
                    }
                    _ => return Err("expected a form profile".into()),
                }
            } else if kind == "Template" {
                let properties = child(object, MD, "Properties")?;
                let template_type = scalar(child(properties, MD, "TemplateType")?)?;
                self.templates
                    .insert(path.with_extension(""), template_type);
            }
            return Ok(());
        }
        let root = path.with_extension("");
        let mut names = BTreeSet::new();
        for list in object
            .children()
            .filter(|n| n.has_tag_name((MD, "ChildObjects")))
        {
            for entry in list.children().filter(Node::is_element) {
                let (directory, name, standalone) = match entry.tag_name().name() {
                    "Form" => ("Forms", scalar(entry)?, true),
                    "Template" => ("Templates", scalar(entry)?, true),
                    "Command" => ("Commands", scalar(property_name(entry)?)?, false),
                    _ => continue,
                };
                if entry.tag_name().namespace() != Some(MD)
                    || !is_1c_identifier(&name)
                    || !names.insert((directory, name.to_lowercase()))
                {
                    return Err(format!("ambiguous object child {directory}/{name}"));
                }
                let owner = root.join(directory).join(name);
                if standalone {
                    self.registered_descriptors
                        .insert(owner.with_extension("xml"));
                } else {
                    self.commands.insert(owner);
                }
            }
        }
        Ok(())
    }

    fn check(
        &self,
        root: &Path,
        owner_kind: NodeKind,
        files: &BTreeMap<PathBuf, Vec<u8>>,
    ) -> Result<(), String> {
        let owner = owner_kind.as_str().to_ascii_lowercase();
        if let Some(path) = self
            .registered_descriptors
            .difference(&self.observed_descriptors)
            .next()
        {
            return Err(format!(
                "missing registered {owner} child descriptor {}",
                path.display()
            ));
        }
        if let Some(path) = self
            .observed_descriptors
            .difference(&self.registered_descriptors)
            .next()
        {
            return Err(format!(
                "unregistered {owner} child descriptor {}",
                path.display()
            ));
        }
        let mut admitted = self.registered_descriptors.clone();
        admitted.insert(root.with_extension("xml"));
        admitted.insert(root.join("Ext/ObjectModule.bsl"));
        admitted.insert(root.join("Ext/ManagerModule.bsl"));
        if owner_kind == NodeKind::Catalog {
            let predefined = root.join("Ext/Predefined.xml");
            if let Some(bytes) = files.get(&predefined) {
                crate::predefined::validate_predefined_image(
                    unica_metadata::MetadataKind::Catalog,
                    bytes,
                )
                .map_err(|error| format!("{}: {error}", predefined.display()))?;
                admitted.insert(predefined);
            }
        }
        let mut assets = BTreeSet::new();
        for owner in std::iter::once(root).chain(
            self.forms
                .iter()
                .chain(&self.ordinary_forms)
                .map(PathBuf::as_path),
        ) {
            let help = owner.join("Ext/Help.xml");
            if let Some(bytes) = files.get(&help) {
                for page in crate::validation::html_template_page_names(bytes)? {
                    let path = owner.join("Ext/Help").join(format!("{page}.html"));
                    if !files.contains_key(&path) {
                        return Err(format!("missing registered help page {}", path.display()));
                    }
                    admitted.insert(path);
                }
                admitted.insert(help);
                assets.insert(owner.join("Ext/Help/_files"));
            }
        }
        for form in &self.forms {
            let body = form.join(crate::edit::TYPED_FORM_CONTENT_PATH);
            if !files.contains_key(&body) {
                return Err(format!("missing managed form body {}", body.display()));
            }
            admitted.insert(body);
            admitted.insert(form.join(crate::edit::TYPED_FORM_MODULE_PATH));
            assets.insert(form.join("Ext/Form/Items"));
        }
        for form in &self.ordinary_forms {
            let body = form.join(crate::edit::TYPED_ORDINARY_FORM_CONTENT_PATH);
            if !files.contains_key(&body) {
                return Err(format!("missing ordinary Form.bin at {}", body.display()));
            }
            admitted.insert(body);
        }
        for command in &self.commands {
            admitted.insert(command.join(crate::edit::TYPED_COMMAND_MODULE_PATH));
        }
        for (template, kind) in &self.templates {
            let primary = template.join(
                crate::validation::template_removal_primary_path(kind).ok_or_else(|| {
                    format!("unsupported template type {kind} in {}", template.display())
                })?,
            );
            let Some(bytes) = files.get(&primary) else {
                if kind == "BinaryData" {
                    continue;
                }
                return Err(format!(
                    "missing template primary resource {}",
                    primary.display()
                ));
            };
            if MetadataTemplateType::from_descriptor_value(kind)
                == Some(MetadataTemplateType::HtmlDocument)
            {
                for page in crate::validation::html_template_page_names(bytes)? {
                    let path = template.join(crate::edit::typed_template_page_path(&page));
                    if !files.contains_key(&path) {
                        return Err(format!(
                            "missing registered template page {}",
                            path.display()
                        ));
                    }
                    admitted.insert(path);
                }
                assets.insert(template.join("Ext/Template/_files"));
            } else {
                crate::validation::validate_template_removal_primary_image(kind, bytes)?;
            }
            admitted.insert(primary);
        }
        for path in files.keys() {
            if !admitted.contains(path) && !path.ancestors().skip(1).any(|dir| assets.contains(dir))
            {
                return Err(format!("unsupported {owner} resource {}", path.display()));
            }
        }
        Ok(())
    }
}

fn scalar(node: Node<'_, '_>) -> Result<String, String> {
    if node.children().any(|child| child.is_element()) {
        return Err(format!("expected scalar {}", node.tag_name().name()));
    }
    Ok(node
        .children()
        .filter(|n| n.is_text())
        .filter_map(|n| n.text())
        .collect::<String>()
        .trim()
        .to_string())
}

// Edit only a literal leaf. A composite lexical representation is refused
// before publication, so comments, CDATA and adjacent text cannot be lost.
fn replace_scalar(
    xml: &str,
    node: Node<'_, '_>,
    value: String,
    edits: &mut Edits,
) -> Result<(), String> {
    let mut children = node.children();
    let error = || {
        format!(
            "unsupported lexical representation of {}",
            node.tag_name().name()
        )
    };
    let text = children.next().filter(Node::is_text).ok_or_else(error)?;
    if children.next().is_some() {
        return Err(error());
    }
    let range = text.range();
    let raw = &xml[range.clone()];
    if Some(raw) != text.text() || !xml[range.end..node.range().end].starts_with("</") {
        return Err(error());
    }
    let start = range.start + raw.len() - raw.trim_start().len();
    edits.push((start..start + raw.trim().len(), value));
    Ok(())
}

struct CopyIdentity<'a> {
    kind: NodeKind,
    source: &'a str,
    name: &'a str,
    seed: &'a str,
}

fn materialize_standard_attributes(
    xml: &str,
    properties: Node<'_, '_>,
    edits: &mut Edits,
) -> Result<(), String> {
    let existing =
        crate::validation::exact_mdclasses_children(properties, "StandardAttributes", "Document")?;
    match existing.as_slice() {
        [_] => return Ok(()),
        [] => {}
        _ => return Err("duplicate Document.StandardAttributes".into()),
    }
    // A full dump places the block after Autonumbering. In an abbreviated
    // descriptor use the nearest preceding property in the same platform order.
    let anchor = [
        "Autonumbering",
        "CheckUnique",
        "NumberPeriodicity",
        "NumberAllowedLength",
        "NumberLength",
        "NumberType",
        "Numerator",
        "UseStandardCommands",
        "Comment",
        "Synonym",
        "Name",
    ]
    .iter()
    .find_map(|name| properties.children().find(|n| n.has_tag_name((MD, *name))))
    .ok_or("missing Document property preceding StandardAttributes")?;
    let space = anchor
        .prev_sibling()
        .filter(Node::is_text)
        .map(|n| &xml[n.range()])
        .filter(|s| s.chars().all(char::is_whitespace))
        .unwrap_or("");
    let breaks = space.trim_end_matches([' ', '\t']);
    let eol = ["\r\n", "\n", "\r"]
        .into_iter()
        .find(|end| breaks.ends_with(*end))
        .unwrap_or("");
    let indent = &space[breaks.len()..];
    let mut start = format!("{indent}<StandardAttributes");
    for (prefix, qualifier, namespace) in [
        (None, "xmlns", MD),
        (Some("xr"), "xmlns:xr", XR),
        (Some("xsi"), "xmlns:xsi", XSI),
    ] {
        if properties.lookup_namespace_uri(prefix) != Some(namespace) {
            start.push_str(&format!(" {qualifier}=\"{namespace}\""));
        }
    }
    start.push('>');
    let mut lines = vec![start];
    let member_indent = format!("{indent}\t");
    for name in crate::template_catalog::metadata_standard_attribute_names("Document") {
        // Copying in Designer materializes Date with required input.
        let checking = if *name == "Date" {
            "ShowError"
        } else {
            "DontCheck"
        };
        crate::template_catalog::emit_meta_standard_attribute_with_checking(
            &mut lines,
            &member_indent,
            "Document",
            name,
            checking,
        );
    }
    lines.push(format!("{indent}</StandardAttributes>"));
    let block = if eol.is_empty() {
        lines
            .iter()
            .map(|line| line.trim_start())
            .collect::<String>()
    } else {
        format!("{eol}{}", lines.join(eol))
    };
    let pos = anchor.range().end;
    edits.push((pos..pos, block));
    Ok(())
}

fn declarations(
    xml: &str,
    object: Node<'_, '_>,
    kind: &str,
    expected_name: &str,
    destination: &CopyIdentity<'_>,
    symbols: &mut Symbols,
    edits: &mut Edits,
) -> Result<(), String> {
    if scalar(property_name(object)?)? != expected_name {
        return Err(format!("expected one {kind}.{expected_name} descriptor"));
    }
    if kind == destination.kind.as_str() {
        if destination.kind == NodeKind::Document {
            materialize_standard_attributes(xml, child(object, MD, "Properties")?, edits)?;
        }
        replace_scalar(
            xml,
            property_name(object)?,
            destination.name.to_string(),
            edits,
        )?;
    }
    let mut inline_names = HashSet::new();
    for n in object.descendants().filter(Node::is_element) {
        let parent = n.parent_element();
        let collection = parent.is_some_and(|p| p.has_tag_name((MD, "ChildObjects")));
        let inline = collection
            && matches!(
                n.tag_name().name(),
                "Command" | "Attribute" | "TabularSection"
            )
            && n.tag_name().namespace() == Some(MD);
        if collection
            && !inline
            && !n.has_tag_name((MD, "Form"))
            && !n.has_tag_name((MD, "Template"))
        {
            return Err(format!(
                "unsupported {} child {}",
                kind.to_ascii_lowercase(),
                n.tag_name().name()
            ));
        }
        if inline && kind == "Catalog" {
            let owner = parent
                .and_then(|list| list.parent_element())
                .ok_or("missing owner of inline catalog member")?;
            let child_kind = n.tag_name().name();
            let name = scalar(property_name(n)?)?;
            if !inline_names.insert((owner.id(), child_kind, cf_edit_child_name_key(&name))) {
                return Err(format!("duplicate {child_kind} name {name}"));
            }
        }
        if n == object || inline {
            let attr = n
                .attribute_node("uuid")
                .ok_or_else(|| format!("missing owned UUID on {}", n.tag_name().name()))?;
            let (_, new) = symbols.declare(attr.value(), destination.seed, destination.name)?;
            edits.push((attr.range_value(), new));
        } else if n.attribute("uuid").is_some() {
            return Err(format!(
                "unclassified UUID declaration on {}",
                n.tag_name().name()
            ));
        }
        if n.has_tag_name((MD, "InternalInfo"))
            && n.children()
                .filter(Node::is_element)
                .any(|item| !item.has_tag_name((XR, "GeneratedType")))
        {
            return Err(format!(
                "unsupported element in {} InternalInfo",
                kind.to_ascii_lowercase()
            ));
        }
        if !n.has_tag_name((XR, "GeneratedType")) {
            continue;
        }
        let owner = parent
            .filter(|p| p.has_tag_name((MD, "InternalInfo")))
            .and_then(|p| p.parent_element())
            .ok_or("generated type outside InternalInfo")?;
        let attr = n
            .attribute_node("name")
            .ok_or("generated type without a name")?;
        let (prefix, suffix) = attr
            .value()
            .split_once('.')
            .ok_or("invalid generated type name")?;
        let suffix_out = if owner == object
            && kind == destination.kind.as_str()
            && suffix == expected_name
        {
            let category = n
                .attribute("category")
                .ok_or("generated type without category")?;
            if !destination
                .kind
                .declaration()
                .generated_types
                .is_some_and(|types| types.contains(&(prefix, category)))
            {
                return Err(format!(
                    "unsupported {} generated type {prefix} of category {category}",
                    kind.to_ascii_lowercase()
                ));
            }
            destination.name.to_string()
        } else if owner.has_tag_name((MD, "TabularSection")) && kind == destination.kind.as_str() {
            let section = scalar(property_name(owner)?)?;
            if suffix != format!("{expected_name}.{section}")
                || !matches!(
                    (prefix.strip_prefix(kind), n.attribute("category")),
                    (Some("TabularSection"), Some("TabularSection"))
                        | (Some("TabularSectionRow"), Some("TabularSectionRow"))
                )
            {
                return Err("tabular section generated type belongs to another owner".into());
            }
            format!("{}.{section}", destination.name)
        } else {
            return Err(format!("unclassified generated type {}", attr.value()));
        };
        let new_name = format!("{prefix}.{suffix_out}");
        if symbols
            .generated_names
            .insert(attr.value().to_lowercase(), new_name.clone())
            .is_some()
        {
            return Err(format!("duplicate generated type {}", attr.value()));
        }
        edits.push((attr.range_value(), new_name));
        for tag in ["TypeId", "ValueId"] {
            let slot = child(n, XR, tag)?;
            let (uuid, new) =
                symbols.declare(&scalar(slot)?, destination.seed, destination.name)?;
            if tag == "TypeId" {
                symbols.type_ids.insert(uuid);
            }
            replace_scalar(xml, slot, new, edits)?;
        }
        if n.children().filter(Node::is_element).count() != 2 {
            return Err("unsupported generated type identity".into());
        }
    }
    Ok(())
}

fn qname<'a>(node: Node<'a, '_>, value: &'a str) -> Option<(&'a str, &'a str)> {
    let (prefix, local) = match value.split_once(':') {
        Some((p, l)) => (Some(p), l),
        None => (None, value),
    };
    Some((node.lookup_namespace_uri(prefix)?, local))
}

fn object_reference(value: &str, identity: &CopyIdentity<'_>) -> Option<String> {
    let (kind, rest) = value.split_once('.')?;
    let (owner, suffix) = rest
        .split_once('.')
        .map_or((rest, None), |(name, tail)| (name, Some(tail)));
    if !kind.eq_ignore_ascii_case(identity.kind.as_str())
        || owner.to_lowercase() != identity.source.to_lowercase()
    {
        return None;
    }
    let new = identity.name;
    Some(match suffix {
        Some(tail) => format!("{kind}.{new}.{tail}"),
        None => format!("{kind}.{new}"),
    })
}

fn generated_reference(
    n: Node<'_, '_>,
    value: &str,
    identity: &CopyIdentity<'_>,
    symbols: &Symbols,
) -> Result<Option<String>, String> {
    let Some((CFG, name)) = qname(n, value) else {
        return Ok(None);
    };
    let Some(target) = symbols.generated_names.get(&name.to_lowercase()) else {
        let mut parts = name.split('.');
        let prefix = parts.next().unwrap_or_default();
        let own_type = matches!(
            prefix.strip_prefix(identity.kind.as_str()),
            Some("TabularSection" | "TabularSectionRow")
        ) || identity
            .kind
            .declaration()
            .generated_types
            .is_some_and(|types| types.iter().any(|(known, _)| *known == prefix));
        if own_type
            && parts
                .next()
                .is_some_and(|owner| owner.to_lowercase() == identity.source.to_lowercase())
        {
            return Err(format!(
                "missing declaration of {} type {name}",
                identity.kind.as_str().to_ascii_lowercase()
            ));
        }
        return Ok(None);
    };
    Ok(Some(value.split_once(':').map_or_else(
        || target.clone(),
        |(prefix, _)| format!("{prefix}:{target}"),
    )))
}

fn characteristic_references(
    xml: &str,
    container: Node<'_, '_>,
    identity: &CopyIdentity<'_>,
    edits: &mut Edits,
) -> Result<(), String> {
    crate::info_projection::parse_characteristics(container)
        .map_err(|err| format!("{}: {}", err.field, err.message))?;
    for group in container
        .children()
        .filter(Node::is_element)
        .flat_map(|item| item.children().filter(Node::is_element))
    {
        let attr = group
            .attribute_node("from")
            .ok_or("missing characteristic source")?;
        if let Some(value) = object_reference(attr.value().trim(), identity) {
            let range = attr.range_value();
            let raw = &xml[range.clone()];
            if raw != attr.value() {
                return Err("unsupported lexical representation of characteristic source".into());
            }
            let start = range.start + raw.len() - raw.trim_start().len();
            edits.push((start..start + raw.trim().len(), value));
        }
        // The checked projection contains field paths and a separately typed filter literal.
        for field in group
            .children()
            .filter(Node::is_element)
            .filter(|n| !n.has_tag_name((XR, "TypesFilterValue")))
        {
            if let Some(value) = object_reference(&scalar(field)?, identity) {
                replace_scalar(xml, field, value, edits)?;
            }
        }
    }
    Ok(())
}

fn dynamic_list_table(
    table: Node<'_, '_>,
    identity: &CopyIdentity<'_>,
) -> Result<Option<String>, String> {
    let Some(settings) = table
        .parent_element()
        .filter(|n| n.has_tag_name((FORM, "Settings")))
    else {
        return Ok(None);
    };
    let Some(attribute) = settings
        .parent_element()
        .filter(|n| n.has_tag_name((FORM, "Attribute")))
    else {
        return Ok(None);
    };
    if !attribute.parent_element().is_some_and(|n| {
        n.has_tag_name((FORM, "Attributes"))
            && n.parent_element() == Some(table.document().root_element())
    }) {
        return Ok(None);
    }
    let Some(value) = object_reference(&scalar(table)?, identity) else {
        return Ok(None);
    };
    // Match the form codec's two QName witnesses before changing a table path.
    child(attribute, FORM, "Settings")?;
    child(settings, FORM, "MainTable")?;
    let ty = child(attribute, FORM, "Type")?;
    let scalar_ty = child(ty, V8, "Type")?;
    if table.attributes().len() != 0
        || ty.children().filter(Node::is_element).count() != 1
        || scalar_ty.attributes().len() != 0
        || qname(scalar_ty, &scalar(scalar_ty)?) != Some((CFG, "DynamicList"))
        || settings
            .attribute((XSI, "type"))
            .and_then(|raw| qname(settings, raw))
            != Some((FORM, "DynamicList"))
    {
        return Err("ambiguous form DynamicList MainTable".into());
    }
    Ok(Some(value))
}

fn references(
    xml: &str,
    root: Node<'_, '_>,
    identity: &CopyIdentity<'_>,
    symbols: &Symbols,
    edits: &mut Edits,
) -> Result<(), String> {
    for n in root.descendants().filter(Node::is_element) {
        if n.has_tag_name((MD, "Characteristics"))
            && n.parent_element().is_some_and(|p| {
                p.has_tag_name((MD, "Properties"))
                    && p.parent_element().is_some_and(|o| {
                        o.has_tag_name((MD, identity.kind.as_str()))
                            && o.parent_element() == Some(root)
                    })
            })
        {
            characteristic_references(xml, n, identity, edits)?;
        }
        if let Some(attr) = n.attribute_node((XSI, "type")) {
            if let Some(target) = generated_reference(n, attr.value(), identity, symbols)? {
                edits.push((attr.range_value(), target));
            }
        }
        let replacement = if n.has_tag_name((V8, "Type")) || n.has_tag_name((V8, "TypeSet")) {
            generated_reference(n, &scalar(n)?, identity, symbols)?
        } else if n.has_tag_name((V8, "TypeId")) {
            let value = scalar(n)?;
            let id = Uuid::parse_str(&value).map_err(|_| format!("invalid type UUID {value}"))?;
            symbols
                .type_ids
                .contains(&id)
                .then(|| symbols.ids[&id].clone())
        } else if root.has_tag_name((FORM, "Form")) && n.has_tag_name((FORM, "MainTable")) {
            dynamic_list_table(n, identity)?
        } else if (root.has_tag_name((FORM, "Form")) && n.has_tag_name((FORM, "CommandName")))
            || n.has_tag_name((XR, "Field"))
            || n.has_tag_name((XR, "ChoiceForm"))
            || (n.tag_name().namespace() == Some(MD)
                && (matches!(
                    n.tag_name().name(),
                    "DefaultObjectForm"
                        | "DefaultListForm"
                        | "DefaultChoiceForm"
                        | "AuxiliaryObjectForm"
                        | "AuxiliaryListForm"
                        | "AuxiliaryChoiceForm"
                        | "ChoiceForm"
                ) || (identity.kind == NodeKind::Catalog
                    && matches!(
                        n.tag_name().name(),
                        "DefaultFolderForm" | "DefaultFolderChoiceForm"
                    ))))
            || matches!(
                n.attribute((XSI, "type")).and_then(|ty| qname(n, ty)),
                Some((XR, "MDObjectRef" | "DesignTimeRef"))
            )
        {
            object_reference(&scalar(n)?, identity)
        } else {
            None
        };
        if let Some(value) = replacement {
            replace_scalar(xml, n, value, edits)?;
        }
    }
    Ok(())
}

/// Transform the admitted owner descriptor and resources using their source-set-relative paths.
pub fn copy_files(
    kind: NodeKind,
    source_name: &str,
    new_name: &str,
    files: BTreeMap<PathBuf, Vec<u8>>,
    seed: &str,
) -> Result<BTreeMap<PathBuf, Vec<u8>>, String> {
    if !matches!(kind, NodeKind::Catalog | NodeKind::Document) {
        return Err("unsupported copied object kind".into());
    }
    if !is_1c_identifier(source_name)
        || !is_1c_identifier(new_name)
        || source_name.to_lowercase() == new_name.to_lowercase()
    {
        return Err("expected two distinct object names".into());
    }
    let layout = unica_source_designer::layout::metadata_kind(kind.as_str())
        .ok_or("missing copied object layout")?;
    let source_root = Path::new(layout.directory).join(source_name);
    let target_root = Path::new(layout.directory).join(new_name);
    let descriptor = source_root.with_extension("xml");
    if !files.contains_key(&descriptor) {
        return Err(format!(
            "missing {}.{source_name} descriptor",
            kind.as_str()
        ));
    }
    let identity = CopyIdentity {
        kind,
        source: source_name,
        name: new_name,
        seed,
    };
    let mut symbols = Symbols::default();
    let mut children = Children::default();
    let mut changes = BTreeMap::new();
    for (path, bytes) in &files {
        let Some(role) = xml_role(path, source_name, kind.as_str(), layout.directory)? else {
            continue;
        };
        let xml = std::str::from_utf8(bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        let doc = Document::parse(xml).map_err(|e| format!("{}: {e}", path.display()))?;
        let root = doc.root_element();
        if !is_writable_root_version(root_version_literal(xml, root).as_deref()) {
            return Err(format!("unsupported XML version in {}", path.display()));
        }
        let mut edits = Edits::new();
        match role {
            XmlRole::Metadata { kind, name } => {
                if !root.has_tag_name((MD, "MetaDataObject"))
                    || root.children().filter(Node::is_element).count() != 1
                {
                    return Err(format!(
                        "expected a single MDClasses {kind} in {}",
                        path.display()
                    ));
                }
                let object = child(root, MD, kind)?;
                children
                    .observe(path, kind, identity.kind, object)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                declarations(xml, object, kind, name, &identity, &mut symbols, &mut edits)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
            }
            XmlRole::ManagedForm if !root.has_tag_name((FORM, "Form")) => {
                return Err(format!("expected a managed form in {}", path.display()));
            }
            XmlRole::ManagedForm => {}
        }
        changes.insert(path.clone(), edits);
    }
    children.check(&source_root, kind, &files)?;
    let mut fresh = BTreeSet::new();
    for id in symbols.ids.values() {
        let uuid = Uuid::parse_str(id).map_err(|e| e.to_string())?;
        if symbols.ids.contains_key(&uuid) || !fresh.insert(uuid) {
            return Err("copied object UUID collision".into());
        }
    }
    let ordinary_bodies: BTreeSet<_> = children
        .ordinary_forms
        .iter()
        .map(|form| form.join(crate::edit::TYPED_ORDINARY_FORM_CONTENT_PATH))
        .collect();
    let mut output = BTreeMap::new();
    for (path, bytes) in files {
        let copied = if let Some(mut edits) = changes.remove(&path) {
            let xml = String::from_utf8(bytes).map_err(|e| e.to_string())?;
            let doc = Document::parse(&xml).map_err(|e| e.to_string())?;
            references(&xml, doc.root_element(), &identity, &symbols, &mut edits)
                .map_err(|e| format!("{}: {e}", path.display()))?;
            edits.sort_unstable_by_key(|(range, _)| range.start);
            let mut updated = String::with_capacity(xml.len());
            let mut cursor = 0;
            for (range, value) in edits {
                updated.push_str(
                    xml.get(cursor..range.start)
                        .ok_or("overlapping object-copy changes")?,
                );
                updated.push_str(&value);
                cursor = range.end;
            }
            updated.push_str(&xml[cursor..]);
            updated.into_bytes()
        } else if ordinary_bodies.contains(&path) {
            ordinary::copy(
                bytes,
                &symbols,
                seed,
                path.to_str().ok_or("non-UTF-8 form path")?,
            )
            .map_err(|error| format!("{}: {error}", path.display()))?
        } else {
            bytes
        };
        let target = if path == descriptor {
            target_root.with_extension("xml")
        } else {
            target_root.join(path.strip_prefix(&source_root).map_err(|e| e.to_string())?)
        };
        output.insert(target, copied);
    }
    Ok(output)
}

#[cfg(test)]
mod tests;
