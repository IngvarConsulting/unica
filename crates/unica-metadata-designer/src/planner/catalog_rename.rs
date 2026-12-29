//! Guarded, identity-preserving rename of a Catalog in Designer source.
use super::*;
use crate::configuration::{CF_MD_NS as MD, CF_V8_NS as V8, CF_XR_NS as XR};
use crate::remove::{meta_remove_references, meta_remove_searches, MetaRemoveSearch};
use roxmltree::{Document, Node};
use std::{collections::BTreeSet, ops::Range};
use unica_address::address::QualifiedAddress;
use unica_source_designer::registration::{
    cf_edit_child_name_key, require_untouched_staged_state, root_child_objects,
};
use unica_xml_format::{read::direct_text, text::split_utf8_bom_prefix};

const CFG: &str = "http://v8.1c.ru/8.1/data/enterprise/current-config";
// resource-limit: metadata.catalog-rename-file-bytes
// class: step
// unit: bytes
// scope: file
// value: 33554432
// resource: Входной или выходной образ файла при предпросмотре переименования.
// status: unproven
// origin: PR #3480
// problem: Разбор XML удерживает байты файла и дерево разобранных узлов.
// on-reach: Предпросмотр отклоняется без записи исходников.
const MAX_RENAME_FILE_BYTES: usize = 32 * 1024 * 1024;

// resource-limit: metadata.catalog-rename-change-bytes
// class: retention
// unit: bytes
// scope: operation
// value: 134217728
// resource: Суммарный размер исходных и новых образов файлов плана переименования.
// status: unproven
// origin: PR #3480
// problem: Сохранённый план удерживает содержимое файлов до и после изменения.
// on-reach: Предпросмотр отклоняется без выдачи токена исполнения.
const MAX_RENAME_CHANGE_BYTES: usize = 128 * 1024 * 1024;
struct Edits {
    replacements: Vec<(Range<usize>, String)>,
    replacement_bytes: usize,
    output_bytes: usize,
    limit: usize,
}

impl Edits {
    fn push(&mut self, range: Range<usize>, replacement: String) -> Result<(), String> {
        self.replacement_bytes = self
            .replacement_bytes
            .checked_add(replacement.len())
            .ok_or("invalid XML replacement size")?;
        // Even if later edits shorten the remaining input, every stored
        // replacement contributes its full length to the postimage.
        if self.replacement_bytes > self.limit {
            return Err("XML postimage exceeds the rename preview size limit".into());
        }
        self.output_bytes = self
            .output_bytes
            .checked_sub(range.len())
            .and_then(|remaining| remaining.checked_add(replacement.len()))
            .ok_or("invalid XML postimage size")?;
        self.replacements.push((range, replacement));
        Ok(())
    }
}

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
        .read_bounded(configuration, MAX_RENAME_FILE_BYTES)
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
        .read_bounded(&source_descriptor, MAX_RENAME_FILE_BYTES)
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
    let old_key = cf_edit_child_name_key(old);
    let new_key = cf_edit_child_name_key(new);
    if new_key == old_key {
        return Err(ApplyPlanError::new(
            ApplyPlanErrorKind::BadValue,
            "object.rename does not support changing only letter case",
        )
        .at_path(&to));
    }
    let new_xml_key = format!("{new_key}.xml");
    let old_xml_key = format!("{old_key}.xml");
    let old_xml_name = format!("{old}.xml");
    let physical_names = staged.child_names(collection).map_err(staging)?;
    if physical_names
        .iter()
        .filter_map(|name| name.to_str())
        .any(|name| {
            let key = cf_edit_child_name_key(name);
            (key == old_key && name != old) || (key == old_xml_key && name != old_xml_name)
        })
        || owner.registrations().any(|(kind, name)| {
            kind == "Catalog" && name != old && cf_edit_child_name_key(name) == old_key
        })
    {
        return Err(unsupported("the source catalog shares its name with a path or registration that differs only in letter case".into()));
    }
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
    if files.iter().any(|path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("Form.bin"))
    }) {
        return Err(unsupported(
            "object.rename cannot prove references inside an ordinary form in this source set"
                .into(),
        ));
    }
    let new_dir = collection.join(new);
    let new_descriptor = new_dir.with_extension("xml");
    let mut owned = Vec::new();
    let mut references = Vec::new();
    let mut targets = BTreeSet::from(["Configuration".to_owned()]);
    let (xml_search, bsl_search) =
        meta_remove_searches("Catalog", old, "Catalogs", &old_bytes).map_err(invalid)?;
    let bsl_lookup = CatalogLookupScan::new(old);
    let spaced_table = regex::RegexBuilder::new(&format!(
        r"\b(?:Catalog|Справочник)(?:\s+\.\s*|\s*\.\s+){}\b",
        regex::escape(old)
    ))
    .case_insensitive(true)
    .build()
    .expect("escaped catalog identifier in a table reference");
    let config_edit = edit_xml(&config_bytes, MAX_RENAME_FILE_BYTES, |text, doc, edits| {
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
    let mut change_bytes = old_bytes.len() + new_catalog.len();
    for relative in &files {
        let moved = relative.strip_prefix(&source_dir).ok();
        let known_edit = if relative == configuration {
            Some((&config_bytes, &config_edit))
        } else if *relative == source_descriptor {
            Some((&old_bytes, &new_catalog))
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
        let bytes = if let Some((preimage, _)) = known_edit {
            // Keep each edit tied to exactly the same retained preimage from
            // which it was built. A later read can see a replaced file.
            preimage.clone()
        } else {
            staged
                .read_guarded_bounded(relative, MAX_RENAME_FILE_BYTES)
                .map_err(staging)?
                .ok_or_else(|| invalid(format!("could not retain {}", relative.portable())))?
        };
        let modified = if let Some((_, postimage)) = known_edit {
            Some(postimage.clone())
        } else if let Some(document_name) =
            xml.then(|| document_descriptor_name(relative)).flatten()
        {
            let mut document_targets = BTreeSet::new();
            let available = MAX_RENAME_CHANGE_BYTES
                .saturating_sub(change_bytes)
                .saturating_sub(bytes.len())
                .min(MAX_RENAME_FILE_BYTES);
            let edited = edit_document_types(
                &bytes,
                document_name,
                old,
                new,
                available,
                &mut document_targets,
            )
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
            let unsupported_reference = if bsl {
                bsl_lookup.mentions_catalog(
                    authority.source_set_name(),
                    relative,
                    text,
                    &bsl_search,
                    &spaced_table,
                )
            } else {
                !meta_remove_references(authority.source_set_name(), relative, text, &xml_search)
                    .is_empty()
                    || xml_residual_reference(text, &xml_search, &spaced_table).map_err(invalid)?
            };
            if unsupported_reference {
                return Err(unsupported(format!(
                    "an unsupported reference to Catalog.{old} remains in {}",
                    relative.portable()
                )));
            }
        }
        if (moved.is_some() || modified.is_some()) && *relative != source_descriptor {
            change_bytes += bytes.len() + postimage.len();
            if change_bytes > MAX_RENAME_CHANGE_BYTES {
                return Err(unsupported(
                    "the renamed catalog and dependent files exceed the apply preview size limit"
                        .into(),
                ));
            }
        }
        if let Some(tail) = moved {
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

struct CatalogLookupScan<'a> {
    old: &'a str,
    old_name: regex::Regex,
    manager: regex::Regex,
    qualified: regex::Regex,
    index: regex::Regex,
    metadata_find: regex::Regex,
    literal: regex::Regex,
}

impl<'a> CatalogLookupScan<'a> {
    fn new(old: &'a str) -> Self {
        let identifier = regex::escape(old);
        let compile = |pattern: &str| {
            regex::RegexBuilder::new(pattern)
                .case_insensitive(true)
                .build()
                .expect("catalog reference pattern")
        };
        Self {
            old,
            old_name: compile(&format!(r"\b{identifier}\b")),
            manager: compile(r"\b(?:Catalogs|Справочники)\b"),
            qualified: compile(&format!(
                r"\b(?:Catalogs|Справочники)\s*\.\s*{identifier}\b"
            )),
            index: compile(r"\b(?:Catalogs|Справочники)\s*\["),
            metadata_find: compile(
                r"\b(?:Metadata|Метаданные)\s*\.\s*(?:Catalogs|Справочники)\s*\.\s*(?:Find|Найти)\s*\(",
            ),
            literal: regex::Regex::new(r#"^\s*"((?:""|[^"\r\n])*)"\s*(\+|\]|\))"#)
                .expect("constant index string"),
        }
    }

    fn mentions_catalog(
        &self,
        source_set: &str,
        relative: &Path,
        text: &str,
        search: &MetaRemoveSearch,
        spaced_table: &regex::Regex,
    ) -> bool {
        // String concatenation can synthesize the whole table name, so the
        // literal identifier is not a prerequisite for checking such code.
        let may_join_strings = text.contains('+') && text.contains('"');
        if !may_join_strings && !self.manager.is_match(text) && !self.old_name.is_match(text) {
            return false;
        }
        let mut characters = text.as_bytes().to_vec();
        let mut executable = characters.clone();
        let mut strings = Vec::new();
        for token in unica_bsl_parser::parse(text).classified_tokens() {
            use unica_bsl_parser::TokenClass::{Comment, String};
            match token.class {
                Comment => {
                    characters[token.range.clone()].fill(b' ');
                    executable[token.range].fill(b' ');
                }
                String => {
                    executable[token.range.clone()].fill(b' ');
                    if may_join_strings && text[token.range.clone()].starts_with('"') {
                        strings.push(token.range);
                    }
                }
                _ => {}
            }
        }
        let characters = std::str::from_utf8(&characters).expect("spaces retain UTF-8");
        let executable = std::str::from_utf8(&executable).expect("spaces retain UTF-8");
        !meta_remove_references(source_set, relative, characters, search).is_empty()
            || self.qualified.is_match(executable)
            || self.manager.find_iter(executable).any(|manager| {
                // A bare collection can be passed or aliased and indexed by
                // a key that is outside this expression and cannot be proved.
                !executable[manager.end()..]
                    .trim_start()
                    .starts_with(['.', '['])
            })
            || self.index.find_iter(executable).any(|index| {
                self.constant_key(&characters[index.end()..], "]")
                    .is_none_or(|key| {
                        cf_edit_child_name_key(&key) == cf_edit_child_name_key(self.old)
                    })
            })
            || self.metadata_find.find_iter(executable).any(|lookup| {
                self.constant_key(&characters[lookup.end()..], ")")
                    .is_none_or(|key| {
                        cf_edit_child_name_key(&key) == cf_edit_child_name_key(self.old)
                    })
            })
            || joined_strings_mention_catalog(characters, &strings, search, spaced_table)
    }

    fn constant_key(&self, mut expression: &str, closing: &str) -> Option<String> {
        let mut value = String::new();
        loop {
            let part = self.literal.captures(expression)?;
            value.push_str(&part.get(1)?.as_str().replace("\"\"", "\""));
            let next = part.get(2)?.as_str();
            if next != "+" {
                return (next == closing).then_some(value);
            }
            expression = &expression[part.get(0)?.end()..];
        }
    }
}

fn joined_strings_mention_catalog(
    characters: &str,
    strings: &[Range<usize>],
    search: &MetaRemoveSearch,
    spaced_table: &regex::Regex,
) -> bool {
    let mut tokens = strings.iter().peekable();
    while let Some(first) = tokens.next() {
        if !tokens
            .peek()
            .is_some_and(|next| characters[first.end..next.start].trim() == "+")
        {
            continue;
        }
        let Some(mut joined) = decode_bsl_string(&characters[first.clone()]) else {
            continue;
        };
        let mut end = first.end;
        while let Some(next) = tokens.peek() {
            if characters[end..next.start].trim() != "+" {
                break;
            }
            let Some(piece) = decode_bsl_string(&characters[(*next).clone()]) else {
                break;
            };
            joined.push_str(&piece);
            end = next.end;
            tokens.next();
        }
        if end > first.end && (search.mentions_xml_value(&joined) || spaced_table.is_match(&joined))
        {
            return true;
        }
    }
    false
}

fn decode_bsl_string(token: &str) -> Option<String> {
    Some(
        token
            .strip_prefix('"')?
            .strip_suffix('"')?
            .replace("\"\"", "\""),
    )
}

fn xml_residual_reference(
    text: &str,
    search: &MetaRemoveSearch,
    spaced_table: &regex::Regex,
) -> Result<bool, String> {
    let body = text.trim_start_matches('\u{feff}').trim_start();
    let body = body
        .strip_prefix("<?xml ")
        .and_then(|header| header.split_once("?>"))
        .map_or(body, |(_, body)| body);
    if !body.contains("<!--")
        && !body.contains("<![CDATA[")
        && !body.contains("<?")
        && !body.contains("&#")
        && !spaced_table.is_match(body)
    {
        return Ok(false);
    }
    let (_, document) = unica_xml_format::read::parse_metadata_image(text.as_bytes())?;
    Ok(document.descendants().filter(Node::is_element).any(|node| {
        let mut parts = node.children().filter(Node::is_text);
        let Some(first) = parts.next().and_then(|part| part.text()) else {
            return false;
        };
        if parts.next().is_some() {
            let value = direct_text(node);
            search.mentions_xml_value(&value) || spaced_table.is_match(&value)
        } else {
            spaced_table.is_match(first)
        }
    }))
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
    postimage_limit: usize,
    targets: &mut BTreeSet<String>,
) -> Result<Vec<u8>, String> {
    edit_xml(bytes, postimage_limit, |text, doc, edits| {
        let expected = format!("CatalogRef.{old}");
        for node in doc
            .descendants()
            .filter(|node| node.has_tag_name((V8, "Type")))
        {
            let type_name = direct_text(node);
            let type_name = type_name.trim();
            let (prefix, local) = type_name
                .split_once(':')
                .map_or((None, type_name), |(prefix, local)| (Some(prefix), local));
            if local != expected || node.lookup_namespace_uri(prefix) != Some(CFG) {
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
            let replacement = prefix.map_or_else(
                || format!("CatalogRef.{new}"),
                |prefix| format!("{prefix}:CatalogRef.{new}"),
            );
            replace_literal(text, node, &replacement, edits)?;
        }
        Ok(())
    })
}

fn edit_catalog_descriptor(bytes: &[u8], old: &str, new: &str) -> Result<Vec<u8>, String> {
    edit_xml(bytes, MAX_RENAME_FILE_BYTES, |text, doc, edits| {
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
            edits.push(name.range_value(), replacement)?;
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
                if let Some(name) = field
                    .text()
                    .and_then(|text| text.trim().strip_prefix(&old_field))
                {
                    replace_literal(text, field, &format!("{new_field}{name}"), edits)?;
                }
            }
        }
        Ok(())
    })
}

fn edit_xml(
    bytes: &[u8],
    postimage_limit: usize,
    edit: impl FnOnce(&str, &Document<'_>, &mut Edits) -> Result<(), String>,
) -> Result<Vec<u8>, String> {
    let (bom, body) = split_utf8_bom_prefix(bytes);
    let text = std::str::from_utf8(body).map_err(|err| err.to_string())?;
    let doc = Document::parse(text).map_err(|err| err.to_string())?;
    let mut edits = Edits {
        replacements: Vec::new(),
        replacement_bytes: 0,
        output_bytes: bytes.len(),
        limit: postimage_limit,
    };
    edit(text, &doc, &mut edits)?;
    if edits.replacements.is_empty() {
        return Ok(bytes.to_vec());
    }
    if edits.output_bytes > postimage_limit {
        return Err("XML postimage exceeds the rename preview size limit".into());
    }
    edits
        .replacements
        .sort_unstable_by_key(|(range, _)| range.start);
    let mut out = Vec::with_capacity(edits.output_bytes);
    out.extend_from_slice(bom);
    let mut cursor = 0;
    for (range, replacement) in edits.replacements {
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
    edits.push(start..start + raw.trim().len(), new.to_owned())
}

#[cfg(test)]
mod tests {
    #[test]
    fn catalog_rename_bounds_xml_growth_before_allocating_a_postimage() {
        let input = b"<Root><Name>A</Name><Name>A</Name></Root>";
        let result = super::edit_xml(input, input.len() + 6, |text, xml, edits| {
            for node in xml
                .root_element()
                .children()
                .filter(roxmltree::Node::is_element)
            {
                super::replace_literal(text, node, "ABCDE", edits)?;
            }
            Ok(())
        });
        assert_eq!(
            result.unwrap_err(),
            "XML postimage exceeds the rename preview size limit"
        );
    }

    #[test]
    fn catalog_rename_combines_all_shrinking_edits_before_checking_output_size() {
        let input = b"<Root><Name>ABCDE</Name><Name>ABCDE</Name></Root>";
        let result = super::edit_xml(input, input.len() - 6, |text, xml, edits| {
            for node in xml
                .root_element()
                .children()
                .filter(roxmltree::Node::is_element)
            {
                super::replace_literal(text, node, "A", edits)?;
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(result, b"<Root><Name>A</Name><Name>A</Name></Root>");
    }
}
