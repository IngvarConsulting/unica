//! Guarded, identity-preserving rename of a Catalog in Designer source.
use super::*;
use crate::configuration::{CF_MD_NS as MD, CF_V8_NS as V8, CF_XR_NS as XR};
use crate::remove::{meta_remove_references, meta_remove_searches};
use roxmltree::{Document, Node};
use std::{collections::BTreeSet, ops::Range};
use unica_address::address::QualifiedAddress;
use unica_source_designer::registration::{
    cf_edit_child_name_key, require_untouched_staged_state, root_child_objects,
};
use unica_xml_format::text::split_utf8_bom_prefix;

const CFG: &str = "http://v8.1c.ru/8.1/data/enterprise/current-config";
type Edits = Vec<(Range<usize>, String)>;

pub(super) fn stage(
    reader: &impl MetadataPlanningRead,
    staged: &mut ApplyProposal<'_>,
    authority: &dyn ApplySourceAuthority,
    old: &str,
    new: &str,
    op_index: usize,
) -> Result<Option<ProvisionalApplyEffect>, ApplyPlanError> {
    let at = format!("ops[{op_index}].args.at");
    let to = format!("ops[{op_index}].args.values.newName");
    let invalid = |message: String| {
        ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message).at_path(&at)
    };
    let staging = |error| ApplyPlanError::staging(error, &at);
    let unsupported = |message: String| {
        ApplyPlanError::new(ApplyPlanErrorKind::InvalidState, message).at_path(&at)
    };
    require_untouched_staged_state(staged, "object.rename", &at)?;
    if authority.source_kind() != SourceSetKind::Configuration
        || authority.source_profile()
            != unica_source_contract::format_identity::INITIAL_DESIGNER_PROFILE
    {
        return Err(unsupported(
            "object.rename requires an ordinary Designer XML 2.20 configuration".into(),
        ));
    }

    let configuration = Path::new("Configuration.xml");
    let config_bytes = staged
        .read(configuration)
        .map_err(staging)?
        .ok_or_else(|| invalid("configuration descriptor is missing".into()))?;
    let owner = unica_source_designer::owner::prove_already_read_source_set_owner(
        configuration,
        &config_bytes,
        SourceSetKind::Configuration,
    )
    .map_err(|error| invalid(error.message))?;
    if owner.is_configuration_extension() {
        return Err(unsupported(
            "object.rename requires an ordinary configuration".into(),
        ));
    }
    if !owner.registers("Catalog", old) {
        return Err(ApplyPlanError::new(
            ApplyPlanErrorKind::NotFound,
            format!("Catalog.{old} is not registered"),
        )
        .at_path(&at));
    }
    let collection = Path::new("Catalogs");
    let source_dir = collection.join(old);
    let source_descriptor = source_dir.with_extension("xml");
    let old_bytes = staged
        .read(&source_descriptor)
        .map_err(staging)?
        .ok_or_else(|| invalid("catalog descriptor is missing".into()))?;
    reader.check_copy_xml_profile(&source_descriptor, &old_bytes, &at)?;
    staged
        .require_exact_path_spelling(&source_descriptor)
        .map_err(staging)?;
    let source_owner = unica_source_designer::owner::prove_already_read_metadata_owner(
        &source_descriptor,
        &old_bytes,
    )
    .map_err(|error| invalid(error.message))?;
    if source_owner.artifact_kind() != "Catalog" || source_owner.artifact_name() != Some(old) {
        return Err(invalid(
            "catalog descriptor does not identify the registered catalog".into(),
        ));
    }
    if old == new {
        return Ok(None);
    }
    let new_key = cf_edit_child_name_key(new);
    if new_key == cf_edit_child_name_key(old) {
        return Err(ApplyPlanError::new(
            ApplyPlanErrorKind::BadValue,
            "object.rename does not support changing only letter case",
        )
        .at_path(&to));
    }
    let new_xml_key = format!("{new_key}.xml");
    let physical_names = staged.child_names(collection).map_err(staging)?;
    if owner
        .registrations()
        .any(|(kind, name)| kind == "Catalog" && cf_edit_child_name_key(name) == new_key)
        || physical_names
            .iter()
            .filter_map(|name| name.to_str())
            .any(|name| {
                let key = cf_edit_child_name_key(name);
                key == new_key || key == new_xml_key
            })
    {
        return Err(ApplyPlanError::new(
            ApplyPlanErrorKind::InvalidState,
            format!("the name or path for Catalog.{new} is already occupied"),
        )
        .at_path(&to));
    }

    let source_root = Path::new("");
    if staged
        .child_names(source_root)
        .map_err(staging)?
        .iter()
        .any(|name| {
            name.to_str()
                .is_some_and(|part| part.eq_ignore_ascii_case("ConfigDumpInfo.xml"))
        })
    {
        return Err(unsupported(
            "object.rename cannot preserve the platform dump versions in ConfigDumpInfo.xml".into(),
        ));
    }
    let files = staged.enumerate_tree(source_root).map_err(staging)?;
    let new_dir = collection.join(new);
    let new_descriptor = new_dir.with_extension("xml");
    let mut owned = Vec::new();
    let mut references = Vec::new();
    let mut targets = BTreeSet::from(["Configuration".to_owned()]);
    let (xml_search, bsl_search) =
        meta_remove_searches("Catalog", old, "Catalogs", &old_bytes).map_err(invalid)?;
    let bsl_qualified = regex::RegexBuilder::new(&format!(
        r#"\b(?:Catalogs|Справочники)\s*(?:\.\s*{name}\b|\[\s*"{name}"\s*\])"#,
        name = regex::escape(old),
    ))
    .case_insensitive(true)
    .build()
    .expect("escaped catalog identifier");
    let bsl_name = regex::RegexBuilder::new(&format!(r"\b{}\b", regex::escape(old)))
        .case_insensitive(true)
        .build()
        .expect("escaped catalog identifier");
    let config_edit = edit_xml(&config_bytes, |text, doc, edits| {
        let entries = root_child_objects(doc)?;
        let node = unique(
            entries.children().filter(|n| {
                n.has_tag_name((MD, "Catalog")) && n.text().is_some_and(|name| name.trim() == old)
            }),
            "catalog registration",
        )?;
        replace_literal(text, node, new, edits)
    })
    .map_err(invalid)?;
    // These editable fields are part of the catalog's own identity and
    // standard configuration, independent of external type references.
    let new_catalog = edit_catalog_descriptor(&old_bytes, old, new).map_err(invalid)?;
    ensure_no_opaque_owned_paths(staged, &source_dir, &files).map_err(staging)?;
    for relative in &files {
        let moved = relative.strip_prefix(&source_dir).ok();
        let known_edit = if relative == configuration {
            Some(&config_edit)
        } else if *relative == source_descriptor {
            Some(&new_catalog)
        } else {
            None
        };
        let ext = relative
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("");
        let xml = ext.eq_ignore_ascii_case("xml");
        let bsl = ext.eq_ignore_ascii_case("bsl");
        if !xml && !bsl && moved.is_none() {
            continue;
        }
        let bytes = staged
            .read_guarded_bounded(relative, usize::MAX)
            .map_err(staging)?
            .ok_or_else(|| invalid(format!("could not retain {}", relative.portable())))?;
        let modified = if let Some(modified) = known_edit {
            Some(modified.to_vec())
        } else if let Some(document_name) =
            xml.then(|| document_descriptor_name(relative)).flatten()
        {
            let mut document_targets = BTreeSet::new();
            let edited =
                edit_document_types(&bytes, document_name, old, new, &mut document_targets)
                    .map_err(invalid)?;
            if !document_targets.is_empty() {
                if !owner.registers("Document", document_name) {
                    return Err(unsupported(format!(
                        "cannot prove the registration for Document.{document_name}"
                    )));
                }
                reader.check_copy_xml_profile(relative, &bytes, &at)?;
            }
            targets.extend(document_targets);
            (edited != bytes).then_some(edited)
        } else {
            if xml {
                // An unreadable XML file cannot prove absence of dependencies.
                unica_xml_format::read::parse_metadata_image(&bytes).map_err(|error| {
                    invalid(format!("cannot check {}: {error}", relative.portable()))
                })?;
            }
            None
        };
        let postimage = modified.as_deref().unwrap_or(&bytes);
        if xml || bsl {
            let text = std::str::from_utf8(postimage)
                .map_err(|_| invalid(format!("cannot read {} as UTF-8", relative.portable())))?;
            let search = if bsl { &bsl_search } else { &xml_search };
            if !meta_remove_references(authority.source_set_name(), relative, text, search)
                .is_empty()
                || (bsl && bsl_name.is_match(text) && bsl_spaced_reference(text, &bsl_qualified))
            {
                return Err(unsupported(format!(
                    "an unsupported reference to Catalog.{old} remains in {}",
                    relative.portable()
                )));
            }
        }
        if let Some(tail) = moved {
            if relative.file_name().is_some_and(|name| name == "Form.bin") {
                return Err(unsupported(
                    "object.rename cannot prove references inside an ordinary form".into(),
                ));
            }
            owned.push((relative.clone(), new_dir.join(tail), bytes, modified));
        } else if *relative != source_descriptor {
            if let Some(modified) = modified {
                references.push((relative.clone(), bytes, modified));
            }
        }
    }
    let target_address = |logical: &str| {
        QualifiedAddress::parse(&format!("{}:{logical}", authority.source_set_name()))
            .map_err(|err| invalid(err.to_string()))
    };
    let mut warnings = Vec::new();
    warnings.extend(reader.check_rename_support(
        staged,
        &target_address(&format!("Catalog.{old}"))?,
        true,
    )?);
    for target in targets {
        warnings.extend(reader.check_rename_support(staged, &target_address(&target)?, false)?);
    }

    let mut paths = vec![source_descriptor.clone(), new_descriptor.clone()];
    staged
        .create(new_descriptor, new_catalog)
        .map_err(staging)?;
    staged
        .remove(&source_descriptor, &old_bytes)
        .map_err(staging)?;
    for (from, to, bytes, edit) in owned {
        staged
            .create(&to, edit.unwrap_or_else(|| bytes.clone()))
            .map_err(staging)?;
        staged.remove(&from, &bytes).map_err(staging)?;
        paths.extend([from, to]);
    }
    for (path, before, after) in references {
        staged.replace(&path, before, after).map_err(staging)?;
        paths.push(path);
    }
    staged
        .remove_owned_directories(&source_dir, &source_descriptor, collection)
        .map_err(staging)?;
    let mut effect = ProvisionalApplyEffect::spanning(
        paths,
        DomainEvent::new(DomainEventKind::MetadataChanged, format!("Catalog.{new}")),
        op_index,
    );
    for warning in warnings {
        effect = effect.with_warning(warning);
    }
    Ok(Some(effect))
}

fn ensure_no_opaque_owned_paths(
    staged: &mut ApplyProposal<'_>,
    root: &Path,
    files: &[PathBuf],
) -> Result<(), unica_source_contract::proposal::ApplyStagingError> {
    // File proposals can reproduce all parents of files. An empty directory
    // needs a different destination primitive, so do not silently drop it.
    use unica_source_contract::proposal::{ApplyStagingError, ApplyStagingErrorKind};
    let mut represented = BTreeSet::new();
    let mut directories = BTreeSet::from([root]);
    for path in files.iter().filter(|path| path.starts_with(root)) {
        represented.extend(path.ancestors().take_while(|path| *path != root));
        directories.extend(path.ancestors().skip(1).take_while(|path| *path != root));
    }
    for directory in directories {
        for child in staged.child_names(directory)? {
            if !represented.contains(directory.join(child).as_path()) {
                return Err(ApplyStagingError::new(
                    ApplyStagingErrorKind::UnsupportedProvider,
                    "object.rename cannot reproduce an empty directory in a catalog payload",
                ));
            }
        }
    }
    if represented.is_empty() && !staged.enumerate_tree_with_root_absence(root)?.1 {
        return Err(ApplyStagingError::new(
            ApplyStagingErrorKind::UnsupportedProvider,
            "object.rename cannot reproduce an empty catalog payload directory",
        ));
    }
    Ok(())
}

fn bsl_spaced_reference(text: &str, pattern: &regex::Regex) -> bool {
    if pattern.is_match(text) {
        return true;
    }
    if !text.contains("//") {
        return false;
    }
    let mut without_comments = text.to_owned();
    for token in unica_bsl_parser::parse(text)
        .classified_tokens()
        .into_iter()
        .rev()
    {
        if token.class == unica_bsl_parser::TokenClass::Comment {
            without_comments.replace_range(token.range, " ");
        }
    }
    pattern.is_match(&without_comments)
}

fn document_descriptor_name(relative: &Path) -> Option<&str> {
    if relative.parent()? != Path::new("Documents") || relative.extension()?.to_str()? != "xml" {
        return None;
    }
    relative.file_stem()?.to_str()
}

fn edit_document_types(
    bytes: &[u8],
    name: &str,
    old: &str,
    new: &str,
    targets: &mut BTreeSet<String>,
) -> Result<Vec<u8>, String> {
    edit_xml(bytes, |text, doc, edits| {
        let expected = format!("CatalogRef.{old}");
        for node in doc
            .descendants()
            .filter(|node| node.has_tag_name((V8, "Type")))
        {
            let Some(type_name) = node.text().map(str::trim) else {
                continue;
            };
            let Some((prefix, local)) = type_name.split_once(':') else {
                continue;
            };
            if local != expected || node.lookup_namespace_uri(Some(prefix)) != Some(CFG) {
                continue;
            }
            // Only an actual TypeDescription of a direct document attribute
            // is the supported slot. The detector refuses every other match.
            let parents: Vec<_> = node.ancestors().skip(1).filter(Node::is_element).collect();
            let [ty, props, attr, children, document, root] = parents.as_slice() else {
                continue;
            };
            if !ty.has_tag_name((MD, "Type"))
                || !props.has_tag_name((MD, "Properties"))
                || !attr.has_tag_name((MD, "Attribute"))
                || !children.has_tag_name((MD, "ChildObjects"))
                || !document.has_tag_name((MD, "Document"))
                || !root.has_tag_name((MD, "MetaDataObject"))
                || child(child(*document, MD, "Properties")?, MD, "Name")?.text() != Some(name)
            {
                continue;
            }
            let attribute = child(*props, MD, "Name")?
                .text()
                .ok_or("missing document attribute name")?;
            targets.insert(format!("Document.{name}.Attribute.{attribute}"));
            replace_literal(text, node, &format!("{prefix}:CatalogRef.{new}"), edits)?;
        }
        Ok(())
    })
}

fn edit_catalog_descriptor(bytes: &[u8], old: &str, new: &str) -> Result<Vec<u8>, String> {
    edit_xml(bytes, |text, doc, edits| {
        let catalog = child(doc.root_element(), MD, "Catalog")?;
        let props = child(catalog, MD, "Properties")?;
        let name = child(props, MD, "Name")?;
        if name.text() != Some(old) {
            return Err("the catalog's Name does not identify the requested object".into());
        }
        replace_literal(text, name, new, edits)?;
        for node in catalog
            .descendants()
            .filter(|node| node.has_tag_name((XR, "GeneratedType")))
        {
            let info = node
                .parent_element()
                .filter(|n| n.has_tag_name((MD, "InternalInfo")))
                .ok_or("generated type outside InternalInfo")?;
            let owner = info
                .parent_element()
                .ok_or("generated type without an owner")?;
            let name = node
                .attribute_node("name")
                .ok_or("generated type has no name")?;
            let (prefix, suffix) = name
                .value()
                .split_once('.')
                .ok_or("invalid generated type name")?;
            let category = node
                .attribute("category")
                .ok_or("generated type has no category")?;
            let replacement = if owner == catalog
                && suffix == old
                && NodeKind::Catalog
                    .declaration()
                    .generated_types
                    .is_some_and(|types| types.contains(&(prefix, category)))
            {
                format!("{prefix}.{new}")
            } else if owner.has_tag_name((MD, "TabularSection"))
                && matches!(
                    (prefix, category),
                    ("CatalogTabularSection", "TabularSection")
                        | ("CatalogTabularSectionRow", "TabularSectionRow")
                )
            {
                let section = child(child(owner, MD, "Properties")?, MD, "Name")?
                    .text()
                    .ok_or("tabular section has no name")?;
                if suffix != format!("{old}.{section}") {
                    return Err("generated tabular section type has a different owner".into());
                }
                format!("{prefix}.{new}.{section}")
            } else {
                return Err(format!("unrecognized catalog type {}", name.value()));
            };
            edits.push((name.range_value(), replacement));
        }
        let old_field = format!("Catalog.{old}.StandardAttribute.");
        let new_field = format!("Catalog.{new}.StandardAttribute.");
        for input in props
            .children()
            .filter(|node| node.has_tag_name((MD, "InputByString")))
        {
            for field in input
                .children()
                .filter(|node| node.has_tag_name((XR, "Field")))
            {
                if let Some(name) = field.text().and_then(|text| text.strip_prefix(&old_field)) {
                    replace_literal(text, field, &format!("{new_field}{name}"), edits)?;
                }
            }
        }
        Ok(())
    })
}

fn edit_xml(
    bytes: &[u8],
    edit: impl FnOnce(&str, &Document<'_>, &mut Edits) -> Result<(), String>,
) -> Result<Vec<u8>, String> {
    let (bom, body) = split_utf8_bom_prefix(bytes);
    let text = std::str::from_utf8(body).map_err(|err| err.to_string())?;
    let doc = Document::parse(text).map_err(|err| err.to_string())?;
    let mut edits = Vec::new();
    edit(text, &doc, &mut edits)?;
    edits.sort_unstable_by_key(|(range, _)| range.start);
    let mut out = bom.to_vec();
    let mut cursor = 0;
    for (range, replacement) in edits {
        out.extend_from_slice(
            text.as_bytes()
                .get(cursor..range.start)
                .ok_or("overlapping XML edits")?,
        );
        out.extend_from_slice(replacement.as_bytes());
        cursor = range.end;
    }
    out.extend_from_slice(&text.as_bytes()[cursor..]);
    Ok(out)
}

fn child<'d, 't>(node: Node<'d, 't>, namespace: &str, name: &str) -> Result<Node<'d, 't>, String> {
    unique(
        node.children()
            .filter(|child| child.has_tag_name((namespace, name))),
        name,
    )
}

fn unique<T>(mut nodes: impl Iterator<Item = T>, purpose: &str) -> Result<T, String> {
    let node = nodes.next().ok_or_else(|| format!("missing {purpose}"))?;
    if nodes.next().is_some() {
        return Err(format!("ambiguous {purpose}"));
    }
    Ok(node)
}

fn replace_literal(
    text: &str,
    node: Node<'_, '_>,
    new: &str,
    edits: &mut Edits,
) -> Result<(), String> {
    let token = unique(node.children(), node.tag_name().name())?;
    let range = token.range();
    let raw = &text[range.clone()];
    if !token.is_text()
        || token.text() != Some(raw)
        || !text[range.end..node.range().end].starts_with("</")
    {
        return Err(format!(
            "unsupported XML text in {}",
            node.tag_name().name()
        ));
    }
    let start = range.start + raw.len() - raw.trim_start().len();
    edits.push((start..start + raw.trim().len(), new.to_owned()));
    Ok(())
}
