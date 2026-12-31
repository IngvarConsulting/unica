//! Bounded metadata reference/subsystem removal planning over issued read observations.
mod owned_references;
pub mod reference_query;
use memchr::memmem;
pub use owned_references::OwnedRemovalReferences;
use roxmltree::{Document, Node};
use std::borrow::Cow;
use std::collections::{BTreeSet, HashSet};
use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use unica_address::address::NodeKind;
use unica_source_contract::discovery::{DiscoveryMetadata, FollowMode, ProjectDiscoveryRead};
use unica_source_designer::read::{file_stem_string, read_utf8_sig_snapshot, relative_display};

use unica_source_contract::proposal::DirectoryTopologyEntryKind;

pub struct MetaRemoveSubsystemReplacement {
    pub path: PathBuf,
    pub original: Vec<u8>,
    pub replacement: Vec<u8>,
}

pub struct MetaRemoveTextRead {
    pub path: PathBuf,
    pub raw: Vec<u8>,
}

// #1119: the reference scan visits the whole source root, however many
// entries the configuration holds; depth still guards against cycles.
// resource-limit: metadata.remove-traversal-depth
// class: format
// unit: depth
// scope: traversal
// value: 256
// resource: Глубина обхода корня исходников при поиске ссылок на удаляемый объект.
// status: unproven
// origin: коммит 17ad07915 (enforce 8.3.27 export profile)
// problem: неизвестно
// on-reach: отказ плана удаления «traversal exceeded the maximum depth of 256»
const META_REMOVE_MAX_TRAVERSAL_DEPTH: usize = 256;
// resource-limit-excluded: usize::MAX: предел числа записей снят в #1119, константа задаёт отсутствие предела обходу ссылок
const META_REMOVE_MAX_TRAVERSAL_ENTRIES: usize = usize::MAX;

#[derive(Clone, Copy)]
pub struct MetaRemoveTraversalLimits {
    pub max_depth: usize,
    pub max_entries: usize,
}

fn meta_remove_preserved_utf8_image(original: &[u8], updated: String) -> Vec<u8> {
    let mut image = Vec::with_capacity(original.len());
    if original.starts_with(b"\xef\xbb\xbf") {
        image.extend_from_slice(b"\xef\xbb\xbf");
    }
    image.extend_from_slice(updated.as_bytes());
    image
}

/// How a composition entry names the object it lists.
#[derive(Clone, Copy)]
pub enum CompositionKey {
    /// The entry's own text: `<Item>Catalog.X</Item>`.
    Text,
    /// An attribute of the entry: `<Command name="Catalog.X.StandardCommand.OpenList">`.
    Attribute(&'static str),
    /// The text of a child element: `<object><name>Catalog.X</name>…</object>`.
    Child(&'static str),
    CommonAttributeObject,
    FormStandardCommand,
}

/// One kind of entry a composition lists, optionally only directly under
/// a parent element of the given local name.
#[derive(Clone, Copy)]
pub struct CompositionRule {
    pub entry: &'static str,
    pub parent: Option<&'static str>,
    pub key: CompositionKey,
}

pub(crate) const SUBSYSTEM_CONTENT: &[CompositionRule] = &[CompositionRule {
    entry: "Item",
    parent: Some("Content"),
    key: CompositionKey::Text,
}];

/// The layout of a subsystem descriptor also identifies the descriptors of its parents.
pub fn subsystem_parent_descriptors(relative: &Path) -> Option<Vec<PathBuf>> {
    if !relative
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("xml"))
    {
        return None;
    }
    let mut parts = relative.iter();
    let mut parent = PathBuf::new();
    let mut descriptors = Vec::new();
    loop {
        if parts.next()? != "Subsystems" {
            return None;
        }
        let name = parts.next()?;
        parent.push("Subsystems");
        parent.push(name);
        if parts.clone().next().is_none() {
            return Some(descriptors);
        }
        descriptors.push(parent.with_extension("xml"));
    }
}

/// The compositions that list other objects and are cleaned with the
/// removed object, as the configurator cleans them, and the property each
/// one is reported as. Subsystem descriptors are walked separately by
/// [`plan_meta_remove_subsystem_replacements`].
pub fn meta_remove_composition(
    relative: &Path,
) -> Option<(&'static [CompositionRule], &'static str)> {
    const RIGHTS: &[CompositionRule] = &[CompositionRule {
        entry: "object",
        parent: None,
        key: CompositionKey::Child("name"),
    }];
    const COMMAND_INTERFACE: &[CompositionRule] = &[
        CompositionRule {
            entry: "Command",
            parent: None,
            key: CompositionKey::Attribute("name"),
        },
        CompositionRule {
            entry: "Subsystem",
            parent: None,
            key: CompositionKey::Text,
        },
        CompositionRule {
            entry: "Value",
            parent: None,
            key: CompositionKey::Attribute("name"),
        },
        // A command group: its place in the order of groups, and the
        // placement and order of the commands put into it. The commands
        // return to their default groups.
        CompositionRule {
            entry: "Group",
            parent: Some("GroupsOrder"),
            key: CompositionKey::Text,
        },
        CompositionRule {
            entry: "Command",
            parent: None,
            key: CompositionKey::Child("CommandGroup"),
        },
    ];
    const HOME_PAGE: &[CompositionRule] = &[CompositionRule {
        entry: "Item",
        parent: None,
        key: CompositionKey::Child("Form"),
    }];
    const EXCHANGE_CONTENT: &[CompositionRule] = &[CompositionRule {
        entry: "Item",
        parent: None,
        key: CompositionKey::Child("Metadata"),
    }];
    const FUNCTIONAL_OPTION_CONTENT: &[CompositionRule] = &[CompositionRule {
        entry: "Object",
        parent: Some("Content"),
        key: CompositionKey::Text,
    }];
    const COMMON_ATTRIBUTE_CONTENT: &[CompositionRule] = &[CompositionRule {
        entry: "Item",
        parent: Some("Content"),
        key: CompositionKey::CommonAttributeObject,
    }];
    const FORM_STANDARD_COMMAND: &[CompositionRule] = &[CompositionRule {
        entry: "Item",
        parent: None,
        key: CompositionKey::FormStandardCommand,
    }];
    let parts = relative
        .components()
        .filter_map(|component| component.as_os_str().to_str())
        .collect::<Vec<_>>();
    match parts.as_slice() {
        ["Roles", _, "Ext", "Rights.xml"] => Some((RIGHTS, "Rights")),
        [.., "Ext", "CommandInterface.xml"] => Some((COMMAND_INTERFACE, "CommandInterface")),
        ["Ext", "MainSectionCommandInterface.xml"] => {
            Some((COMMAND_INTERFACE, "MainSectionCommandInterface"))
        }
        ["Ext", "HomePageWorkArea.xml"] => Some((HOME_PAGE, "HomePageWorkArea")),
        ["ExchangePlans", _, "Ext", "Content.xml"] => Some((EXCHANGE_CONTENT, "Content")),
        ["FunctionalOptions", descriptor] if descriptor.ends_with(".xml") => {
            Some((FUNCTIONAL_OPTION_CONTENT, "Content"))
        }
        ["CommonAttributes", descriptor] if descriptor.ends_with(".xml") => {
            Some((COMMON_ATTRIBUTE_CONTENT, "Content"))
        }
        _ if meta_remove_is_form(relative) => Some((FORM_STANDARD_COMMAND, "CommandInterface")),
        _ => None,
    }
}

/// Removes every entry the rules recognise that names `qualified_object_name`
/// or one of its children (`Catalog.X.Attribute.Y`), with the line it stood
/// on; the rest of the text is kept byte for byte. The text has no BOM.
pub fn remove_composition_entries(
    xml_text: &str,
    rules: &[CompositionRule],
    qualified_object_name: &str,
    owned: &OwnedRemovalReferences,
) -> Result<(String, usize), String> {
    let document =
        Document::parse(xml_text).map_err(|error| format!("XML parse error: {error}"))?;
    if !owned.is_empty()
        && document
            .descendants()
            .any(|node| owned.duplicate_owner(node))
    {
        return Err(format!(
            "a metadata UUID of {qualified_object_name} is also declared by another object"
        ));
    }
    let child_prefix = format!("{qualified_object_name}.");
    let names_object = |value: &str| {
        let value = value.trim();
        value == qualified_object_name || value.starts_with(&child_prefix)
    };
    let ranges = document
        .descendants()
        .filter(|node| node.is_element())
        .filter(|node| {
            rules.iter().any(|rule| {
                node.tag_name().name() == rule.entry
                    && rule.parent.is_none_or(|parent| {
                        node.parent_element()
                            .is_some_and(|element| element.tag_name().name() == parent)
                    })
                    && match rule.key {
                        CompositionKey::CommonAttributeObject
                        | CompositionKey::FormStandardCommand => {
                            return exact_object_setting(*node, rule.key, qualified_object_name);
                        }
                        CompositionKey::Text => scalar_text(*node),
                        CompositionKey::Attribute(name) => node.attribute(name).map(Cow::Borrowed),
                        CompositionKey::Child(name) => node
                            .children()
                            .find(|child| child.is_element() && child.tag_name().name() == name)
                            .and_then(scalar_text),
                    }
                    .is_some_and(|key| owned.lists(*node, &key, names_object(&key)))
            })
        })
        .map(|node| node.range())
        .collect::<Vec<_>>();
    Ok(remove_entry_ranges(xml_text, ranges))
}

fn exact_object_setting(node: Node<'_, '_>, key: CompositionKey, target: &str) -> bool {
    use crate::configuration::{CF_MD_NS, CF_XR_NS};
    const FORM_NS: &str = "http://v8.1c.ru/8.3/xcf/logform";
    let parent = node.parent_element();
    let root = node.document().root_element();
    let (ns, child_name) = match key {
        CompositionKey::CommonAttributeObject
            if node.has_tag_name((CF_XR_NS, "Item"))
                && root.has_tag_name((CF_MD_NS, "MetaDataObject"))
                && parent.is_some_and(|content| {
                    content.has_tag_name((CF_MD_NS, "Content"))
                        && content.parent_element().is_some_and(|properties| {
                            properties.has_tag_name((CF_MD_NS, "Properties"))
                                && properties.parent_element().is_some_and(|owner| {
                                    owner.has_tag_name((CF_MD_NS, "CommonAttribute"))
                                        && owner.parent_element() == Some(root)
                                })
                        })
                }) =>
        {
            (CF_XR_NS, "Metadata")
        }
        CompositionKey::FormStandardCommand
            if node.has_tag_name((FORM_NS, "Item"))
                && root.has_tag_name((FORM_NS, "Form"))
                && parent.is_some_and(|panel| {
                    panel.tag_name().namespace() == Some(FORM_NS)
                        && matches!(panel.tag_name().name(), "CommandBar" | "NavigationPanel")
                        && panel.parent_element().is_some_and(|interface| {
                            interface.has_tag_name((FORM_NS, "CommandInterface"))
                                && interface.parent_element() == Some(root)
                        })
                }) =>
        {
            (FORM_NS, "Command")
        }
        _ => return false,
    };
    let mut values = node
        .children()
        .filter(|child| child.has_tag_name((ns, child_name)));
    let Some(value) = values.next().and_then(scalar_text) else {
        return false;
    };
    if values.next().is_some() {
        return false;
    }
    let value = value.trim();
    match key {
        CompositionKey::CommonAttributeObject => unica_metadata::metadata_name_eq(value, target),
        CompositionKey::FormStandardCommand => {
            value.rsplit_once('.').is_some_and(|(owner, command)| {
                owner.rsplit_once('.').is_some_and(|(owner, class)| {
                    unica_metadata::metadata_name_eq(owner, target)
                        && unica_metadata::metadata_name_eq(class, "StandardCommand")
                        && unica_metadata::identifier::is_1c_identifier(command)
                })
            })
        }
        _ => false,
    }
}

/// The XML simple value can span text, CDATA, comments and instructions.
fn scalar_text<'a>(node: Node<'a, '_>) -> Option<Cow<'a, str>> {
    if node.children().any(|n| n.is_element()) {
        return None;
    }
    let mut parts = node
        .children()
        .filter(Node::is_text)
        .filter_map(|n| n.text());
    let mut value = Cow::Borrowed(parts.next()?);
    for part in parts {
        value.to_mut().push_str(part);
    }
    Some(value)
}

fn remove_entry_ranges(xml_text: &str, mut ranges: Vec<std::ops::Range<usize>>) -> (String, usize) {
    ranges.sort_by_key(|range| range.start);
    // An entry inside another removed entry goes with it.
    let mut outer: Vec<std::ops::Range<usize>> = Vec::new();
    for range in ranges {
        if outer.last().is_none_or(|last| range.start >= last.end) {
            outer.push(range);
        }
    }
    let removed = outer.len();
    let mut updated = xml_text.to_string();
    for range in outer.into_iter().rev() {
        let line_start = updated[..range.start]
            .rfind('\n')
            .map_or(0, |index| index + 1);
        let leading_is_indent = updated[line_start..range.start]
            .chars()
            .all(|character| matches!(character, ' ' | '\t' | '\r'));
        let removal = if leading_is_indent && updated[range.end..].starts_with("\r\n") {
            line_start..range.end + 2
        } else if leading_is_indent && updated[range.end..].starts_with('\n') {
            line_start..range.end + 1
        } else {
            range
        };
        updated.replace_range(removal, "");
    }
    (updated, removed)
}

/// Remove only the exact owned form from platform home-page columns. Foreign
/// namespace elements and similarly named forms are not composition entries.
pub fn remove_home_page_form_entries(
    xml_text: &str,
    qualified_form: &str,
) -> Result<(String, usize), String> {
    remove_home_page_assignments(xml_text, qualified_form, None)
}

/// Home-page forms and visibility roles may use a qualified name or a UUID.
/// Removing a role keeps the item and the settings of all other roles.
pub(crate) fn remove_home_page_assignments(
    xml_text: &str,
    qualified: &str,
    uuid: Option<&str>,
) -> Result<(String, usize), String> {
    use crate::configuration::{CF_HP_NS, CF_XR_NS};
    let document =
        Document::parse(xml_text).map_err(|error| format!("XML parse error: {error}"))?;
    let root = document.root_element();
    if !root.has_tag_name((CF_HP_NS, "HomePageWorkArea")) {
        return Err("HomePageWorkArea.xml has a wrong root element".to_string());
    }
    let folded = qualified.to_lowercase();
    let matches = |raw: &str| {
        let value = raw.trim();
        value == qualified
            || uuid
                .is_some_and(|id| value.eq_ignore_ascii_case(id) || value.to_lowercase() == folded)
    };
    let items = root
        .children()
        .filter(|column| {
            column.has_tag_name((CF_HP_NS, "Column"))
                || column.has_tag_name((CF_HP_NS, "LeftColumn"))
                || column.has_tag_name((CF_HP_NS, "RightColumn"))
        })
        .flat_map(|column| column.children())
        .filter(|item| item.has_tag_name((CF_HP_NS, "Item")));
    let mut ranges = Vec::new();
    for item in items {
        if qualified.starts_with("Role.") {
            ranges.extend(
                item.children()
                    .filter(|visibility| visibility.has_tag_name((CF_HP_NS, "Visibility")))
                    .flat_map(|visibility| visibility.children())
                    .filter(|value| {
                        value.has_tag_name((CF_XR_NS, "Value"))
                            && value.attribute("name").is_some_and(matches)
                    })
                    .map(|value| value.range()),
            );
        } else if item
            .children()
            .any(|form| form.has_tag_name((CF_HP_NS, "Form")) && form.text().is_some_and(matches))
        {
            ranges.push(item.range());
        }
    }
    Ok(remove_entry_ranges(xml_text, ranges))
}

/// Whether `relative` is a form whose command interface may place commands
/// into a command group: `<Kind>/<Object>/Forms/<Form>/Ext/Form.xml` or
/// `CommonForms/<Form>/Ext/Form.xml`.
pub fn meta_remove_is_form(relative: &Path) -> bool {
    let parts = relative
        .components()
        .filter_map(|component| component.as_os_str().to_str())
        .collect::<Vec<_>>();
    matches!(
        parts.as_slice(),
        [_, _, "Forms", _, "Ext", "Form.xml"] | ["CommonForms", _, "Ext", "Form.xml"]
    )
}

/// Takes the command group `qualified_group` out of the command interface of
/// a form. An item keeps its other settings — visibility, order — and loses
/// only `<CommandGroup>`, so its command returns to the default group. An
/// item left with nothing but `<Command>` and `<Type>` carries no setting and
/// goes whole. The platform accepts such an item and keeps it on dump; dropping
/// it is a normalisation, not a load requirement.
pub fn remove_form_command_group_entries(
    xml_text: &str,
    qualified_group: &str,
) -> Result<(String, usize), String> {
    let document =
        Document::parse(xml_text).map_err(|error| format!("XML parse error: {error}"))?;
    let root = document.root_element();
    let mut ranges = Vec::new();
    let panels = root
        .children()
        .filter(|node| node.is_element() && node.tag_name().name() == "CommandInterface")
        .flat_map(|interface| interface.children().filter(Node::is_element));
    for item in panels
        .flat_map(|panel| panel.children())
        .filter(|node| node.is_element() && node.tag_name().name() == "Item")
    {
        let Some(group) = item.children().find(|child| {
            child.is_element()
                && child.tag_name().name() == "CommandGroup"
                && child
                    .text()
                    .is_some_and(|text| text.trim() == qualified_group)
        }) else {
            continue;
        };
        let bare = item
            .children()
            .filter(Node::is_element)
            .all(|child| matches!(child.tag_name().name(), "Command" | "Type" | "CommandGroup"));
        ranges.push(if bare { item.range() } else { group.range() });
    }
    Ok(remove_entry_ranges(xml_text, ranges))
}

/// The image of a cleaned composition, keeping the BOM of the original.
pub fn meta_remove_composition_image(original: &[u8], updated: String) -> Vec<u8> {
    meta_remove_preserved_utf8_image(original, updated)
}

fn meta_remove_path_is_link_or_reparse_point(
    path: &Path,
    metadata: &DiscoveryMetadata,
    hooks: RemoveObservationHooks,
) -> bool {
    metadata.is_link_or_reparse() || (hooks.additional_reparse_observation)(path)
}

/// Additional observations used by the existing deterministic source-race tests.
/// Product bindings use `NONE`; the actual no-follow metadata rejection always applies.
#[derive(Clone, Copy)]
pub struct RemoveObservationHooks {
    pub before_child_inspection: fn(&Path),
    pub additional_reparse_observation: fn(&Path) -> bool,
}
impl RemoveObservationHooks {
    pub const NONE: Self = Self {
        before_child_inspection: |_| {},
        additional_reparse_observation: |_| false,
    };
}

fn require_meta_remove_real_path(
    hooks: RemoveObservationHooks,
    path: &Path,
    metadata: &DiscoveryMetadata,
    role: &str,
) -> Result<(), String> {
    if meta_remove_path_is_link_or_reparse_point(path, metadata, hooks) {
        Err(format!(
            "{role} must not be a symbolic link or reparse point: {}",
            path.display()
        ))
    } else {
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct MetaRemoveDirectoryWalkPolicy {
    limits: MetaRemoveTraversalLimits,
    label: &'static str,
    allow_absent_root: bool,
}

type InspectedMetaRemoveDirectoryEntry = (PathBuf, OsString, DirectoryTopologyEntryKind);

fn inspect_meta_remove_directory(
    reader: &dyn ProjectDiscoveryRead,
    hooks: RemoveObservationHooks,
    dir: &Path,
    depth: usize,
    policy: MetaRemoveDirectoryWalkPolicy,
    visited_directories: &mut HashSet<PathBuf>,
    visited_entries: &mut usize,
) -> Result<Option<Vec<InspectedMetaRemoveDirectoryEntry>>, String> {
    let limits = policy.limits;

    if depth > limits.max_depth {
        return Err(format!(
            "{} traversal exceeded the maximum depth of {}: {}",
            policy.label,
            limits.max_depth,
            dir.display()
        ));
    }
    let metadata = match reader.inspect_input(dir, FollowMode::NoFollow) {
        Ok(metadata) => metadata,
        Err(error)
            if policy.allow_absent_root && depth == 0 && error.kind() == ErrorKind::NotFound =>
        {
            return Ok(None);
        }
        Err(error) => {
            return Err(format!(
                "failed to inspect {} directory {}: {error}",
                policy.label,
                dir.display()
            ));
        }
    };
    require_meta_remove_real_path(
        hooks,
        dir,
        &metadata,
        &format!("{} directory", policy.label),
    )?;
    if !metadata.is_dir() {
        return Err(format!(
            "{} path is not a directory: {}",
            policy.label,
            dir.display()
        ));
    }
    let directory_identity = reader.canonicalize(dir).map_err(|error| {
        format!(
            "failed to resolve {} directory identity {}: {error}",
            policy.label,
            dir.display()
        )
    })?;
    if !visited_directories.insert(directory_identity) {
        return Err(format!(
            "{} traversal directory cycle or duplicate identity detected before traversal: {}",
            policy.label,
            dir.display()
        ));
    }

    let directory_entries = reader.read_entries(dir).map_err(|error| {
        format!(
            "failed to read {} directory {}: {error}",
            policy.label,
            dir.display()
        )
    })?;
    let mut entries = Vec::new();
    for entry in directory_entries {
        let entry = entry.map_err(|error| {
            format!(
                "failed to read an entry in {} directory {}: {error}",
                policy.label,
                dir.display()
            )
        })?;
        if *visited_entries >= limits.max_entries {
            return Err(format!(
                "{} traversal exceeded the maximum of {} entries: {}",
                policy.label,
                limits.max_entries,
                dir.display()
            ));
        }
        *visited_entries += 1;
        entries.push(entry);
    }
    entries.sort_by_key(|entry| entry.file_name());

    entries
        .into_iter()
        .map(|entry| {
            let path = entry.path();
            let metadata = reader
                .inspect_input(&path, FollowMode::NoFollow)
                .map_err(|error| {
                    format!(
                        "failed to inspect {} entry {}: {error}",
                        policy.label,
                        path.display()
                    )
                })?;
            require_meta_remove_real_path(
                hooks,
                &path,
                &metadata,
                &format!("{} entry", policy.label),
            )?;
            let kind = if metadata.is_dir() {
                DirectoryTopologyEntryKind::Directory
            } else if metadata.is_file() {
                DirectoryTopologyEntryKind::File
            } else {
                return Err(format!(
                    "{} entry has an unsupported filesystem type: {}",
                    policy.label,
                    path.display()
                ));
            };
            Ok((path, entry.file_name(), kind))
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}

pub fn plan_meta_remove_subsystem_replacements(
    reader: &dyn ProjectDiscoveryRead,
    hooks: RemoveObservationHooks,
    dir: &Path,
    qualified_object_name: &str,
    owned: &OwnedRemovalReferences,
    replacements: &mut Vec<MetaRemoveSubsystemReplacement>,
    descriptor_reads: &mut Vec<MetaRemoveTextRead>,
) -> Result<(), String> {
    let mut visited_directories = HashSet::new();
    let mut visited_entries = 0usize;
    plan_meta_remove_subsystem_replacements_bounded(
        reader,
        hooks,
        dir,
        qualified_object_name,
        owned,
        replacements,
        descriptor_reads,
        0,
        MetaRemoveTraversalLimits {
            max_depth: META_REMOVE_MAX_TRAVERSAL_DEPTH,
            max_entries: META_REMOVE_MAX_TRAVERSAL_ENTRIES,
        },
        &mut visited_directories,
        &mut visited_entries,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn plan_meta_remove_subsystem_replacements_bounded(
    reader: &dyn ProjectDiscoveryRead,
    hooks: RemoveObservationHooks,
    dir: &Path,
    qualified_object_name: &str,
    owned: &OwnedRemovalReferences,
    replacements: &mut Vec<MetaRemoveSubsystemReplacement>,
    descriptor_reads: &mut Vec<MetaRemoveTextRead>,
    depth: usize,
    limits: MetaRemoveTraversalLimits,
    visited_directories: &mut HashSet<PathBuf>,
    visited_entries: &mut usize,
) -> Result<(), String> {
    let Some(entries) = inspect_meta_remove_directory(
        reader,
        hooks,
        dir,
        depth,
        MetaRemoveDirectoryWalkPolicy {
            limits,
            label: "subsystem",
            allow_absent_root: false,
        },
        visited_directories,
        visited_entries,
    )?
    else {
        return Err(format!(
            "subsystem directory disappeared before traversal: {}",
            dir.display()
        ));
    };
    let descriptors = entries
        .into_iter()
        .filter_map(|(path, _, kind)| {
            let is_xml = path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("xml"));
            (is_xml && kind == DirectoryTopologyEntryKind::File).then_some(path)
        })
        .collect::<Vec<_>>();

    for path in descriptors {
        let snapshot = read_utf8_sig_snapshot(reader, &path)?;
        let (updated, removed_references) = remove_composition_entries(
            &snapshot.text,
            SUBSYSTEM_CONTENT,
            qualified_object_name,
            owned,
        )?;
        descriptor_reads.push(MetaRemoveTextRead {
            path: path.clone(),
            raw: snapshot.raw.clone(),
        });

        let child_dir = path
            .parent()
            .unwrap_or(dir)
            .join(file_stem_string(&path))
            .join("Subsystems");
        if removed_references > 0 {
            let replacement = meta_remove_preserved_utf8_image(&snapshot.raw, updated);
            replacements.push(MetaRemoveSubsystemReplacement {
                path: path.clone(),
                original: snapshot.raw,
                replacement,
            });
        }

        (hooks.before_child_inspection)(&child_dir);
        match reader.inspect_input(&child_dir, FollowMode::NoFollow) {
            Ok(metadata) => {
                require_meta_remove_real_path(hooks, &child_dir, &metadata, "subsystem directory")?;
                if metadata.is_dir() {
                    if depth >= limits.max_depth {
                        return Err(format!(
                            "subsystem traversal exceeded the maximum depth of {}: {}",
                            limits.max_depth,
                            child_dir.display()
                        ));
                    }
                    plan_meta_remove_subsystem_replacements_bounded(
                        reader,
                        hooks,
                        &child_dir,
                        qualified_object_name,
                        owned,
                        replacements,
                        descriptor_reads,
                        depth + 1,
                        limits,
                        visited_directories,
                        visited_entries,
                    )?;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(format!("failed to inspect {}: {err}", child_dir.display()));
            }
        }
    }

    Ok(())
}

pub fn meta_remove_should_skip_file(
    file: &Path,
    config_dir: &Path,
    obj_xml: &Path,
    obj_dir: &Path,
    has_xml: bool,
    has_dir: bool,
) -> bool {
    if has_xml && file == obj_xml {
        return true;
    }
    if has_dir && (file == obj_dir || file.starts_with(obj_dir)) {
        return true;
    }
    let relative = file.strip_prefix(config_dir).ok();
    let rel = relative_display(file, config_dir);
    // Subsystem descriptors are walked separately. The command interface of
    // a subsystem is a composition: what its rules leave is a reference.
    rel == "Configuration.xml"
        || rel == "ConfigDumpInfo.xml"
        || relative.is_some_and(|path| {
            path.components().next()
                == Some(std::path::Component::Normal(std::ffi::OsStr::new(
                    "Subsystems",
                )))
                && !path.ends_with("Ext/CommandInterface.xml")
        })
}

pub fn meta_remove_search_patterns(
    obj_type: &str,
    obj_name: &str,
    type_plural: &str,
) -> Vec<String> {
    let mut patterns = meta_remove_derived_type_names(obj_type)
        .into_iter()
        .map(|name| format!("{name}.{obj_name}"))
        .collect::<Vec<_>>();
    if let Some(manager) = meta_remove_ru_manager(obj_type) {
        patterns.push(format!("{manager}.{obj_name}"));
    }
    patterns.push(format!("{type_plural}.{obj_name}"));
    if obj_type == "CommonModule" {
        // Module code calls a common module by its bare name; metadata names
        // it `CommonModule.X`, which the caller adds for XML.
        patterns.push(format!("{obj_name}."));
    }
    if obj_type == "CommonTemplate" {
        // No manager names a common template; `Метаданные.ОбщиеМакеты.X` does.
        patterns.push(format!("ОбщиеМакеты.{obj_name}"));
    }
    patterns
}

pub(crate) fn meta_remove_searches(
    kind: &str,
    name: &str,
    directory: &str,
    descriptor: &[u8],
) -> Result<(MetaRemoveSearch, MetaRemoveSearch), String> {
    let mut code_patterns = meta_remove_search_patterns(kind, name, directory);
    let nested_types = nested_removal_type_names(kind, name, descriptor)?;
    code_patterns.extend(nested_types.xml);

    // The bare `X.` of a common module is a call in code; in XML it would
    // match a synonym such as «X.Печать» rather than the module.
    let bare = format!("{name}.");
    let mut metadata_patterns = code_patterns
        .iter()
        .filter(|pattern| **pattern != bare)
        .cloned()
        .collect::<Vec<_>>();
    metadata_patterns.push(format!("{kind}.{name}"));

    // A query names a table by the kind in either language: `Catalog.X`,
    // `Справочник.X`.
    let spellings =
        unica_address::source_target::metadata_address_kind_spellings(kind).unwrap_or_default();
    let mut query_patterns = metadata_patterns.clone();
    query_patterns.extend(
        spellings
            .iter()
            .map(|spelling| format!("{spelling}.{name}")),
    );

    code_patterns.extend(query_patterns.iter().cloned());
    if NodeKind::parse(kind).is_ok_and(unica_metadata::applicability::tracks_removal_reference_ids)
    {
        code_patterns.extend(
            unica_address::source_target::metadata_collection_names(kind)
                .unwrap_or_default()
                .iter()
                .map(|collection| format!("{collection}.{name}")),
        );
    }
    if kind == "CommonTemplate" {
        // Code takes a common template by its name in a string; in XML the
        // same text is not a reference.
        code_patterns.push(format!("ПолучитьОбщийМакет(\"{name}\")"));
        code_patterns.push(format!("GetCommonTemplate(\"{name}\")"));
    }
    for derived in meta_remove_derived_type_names(kind) {
        code_patterns.extend(
            meta_remove_ru_derived_type_names(
                kind,
                &derived,
                spellings.get(1..).unwrap_or_default(),
            )
            .into_iter()
            .map(|spelling| format!("{spelling}.{name}")),
        );
    }
    code_patterns.extend(nested_types.russian_bsl);
    code_patterns.sort();
    code_patterns.dedup();
    let mut code_search = MetaRemoveSearch::new(name, &code_patterns, &query_patterns);
    code_search
        .bsl_patterns
        .add_short_type_names(&nested_types.short_bsl);
    Ok((
        MetaRemoveSearch::new(name, &metadata_patterns, &query_patterns),
        code_search,
    ))
}

#[derive(Default)]
struct NestedRemovalTypeNames {
    xml: Vec<String>,
    russian_bsl: Vec<String>,
    short_bsl: Vec<String>,
}

/// Designer qualifies these generated types with both the owner and the child
/// name. The Syntax Assistant also documents short BSL names. Since two
/// owners can declare the same child name, the short name is only a warning.
fn nested_removal_type_names(
    kind: &str,
    name: &str,
    descriptor: &[u8],
) -> Result<NestedRemovalTypeNames, String> {
    use crate::xml_model::MD_CLASSES_NS;

    let (child_kind, english, russian) = match kind {
        "CalculationRegister" => (
            "Recalculation",
            "RecalculationRecordSet",
            "ПерерасчетНаборЗаписей",
        ),
        "IntegrationService" => (
            "IntegrationServiceChannel",
            "IntegrationServiceChannelManager",
            "КаналСервисаИнтеграцииМенеджер",
        ),
        _ => return Ok(NestedRemovalTypeNames::default()),
    };

    let (_, document) = unica_xml_format::read::parse_metadata_image(descriptor)?;
    let owner = document
        .root_element()
        .children()
        .find(|node| node.has_tag_name((MD_CLASSES_NS, kind)))
        .filter(|node| declared_name(*node).as_deref() == Some(name))
        .ok_or_else(|| format!("the descriptor does not identify {kind}.{name}"))?;
    let children = owner
        .children()
        .find(|node| node.has_tag_name((MD_CLASSES_NS, "ChildObjects")));
    let names = children
        .into_iter()
        .flat_map(|children| children.children())
        .filter(|child| child.has_tag_name((MD_CLASSES_NS, child_kind)))
        .filter_map(|child| {
            if child_kind == "Recalculation" {
                // Recalculations have their own files; the parent lists their names.
                child.text().map(|text| text.trim().to_owned())
            } else {
                // An integration service declares the whole channel inline.
                declared_name(child)
            }
        })
        .filter(|child| unica_metadata::identifier::is_1c_identifier(child));
    let mut types = NestedRemovalTypeNames::default();
    for child in names {
        types.xml.push(format!("{english}.{name}.{child}"));
        types.russian_bsl.push(format!("{russian}.{name}.{child}"));
        types.short_bsl.push(format!("{english}.{child}"));
        types.short_bsl.push(format!("{russian}.{child}"));
    }
    Ok(types)
}

/// The types the platform derives from an object of the kind, as its own
/// descriptor declares them in `xr:GeneratedType`: `CatalogRef`,
/// `InformationRegisterRecordSet`, `Characteristic` and the others, and the
/// tabular section types `<Kind>TabularSection` and `<Kind>TabularSectionRow`
/// of a kind with tabular sections.
pub fn meta_remove_derived_type_names(obj_type: &str) -> Vec<String> {
    let mut names = crate::template_catalog::metadata_generated_types_8_3_27(obj_type)
        .unwrap_or_default()
        .iter()
        .map(|(name, _)| (*name).to_string())
        .collect::<Vec<_>>();
    let tabular = unica_metadata::MetadataKind::parse(obj_type).is_ok_and(|kind| {
        unica_metadata::metadata_kind_collections(kind)
            .contains(&unica_metadata::MetaCollection::TabularSections)
    });
    if tabular {
        names.push(format!("{obj_type}TabularSection"));
        names.push(format!("{obj_type}TabularSectionRow"));
    }
    names
}

/// The Russian spelling of a derived type name in module code, from the
/// Russian spellings of the kind: `CatalogRef` is `СправочникСсылка`,
/// `InformationRegisterRecordSet` is `РегистрСведенийНаборЗаписей`. Types
/// whose Russian name does not follow the kind — `Characteristic` is
/// `Характеристика`, `BusinessProcessRoutePointRef` is
/// `ТочкаМаршрутаБизнесПроцессаСсылка` — are spelled whole; the rest, whose
/// Russian names are not known here, have only their English name.
pub fn meta_remove_ru_derived_type_names(
    obj_type: &str,
    derived: &str,
    ru_kind_spellings: &[&str],
) -> Vec<String> {
    match derived {
        "QueueMessage" => return vec!["ОчередьСообщение".into()],
        "Characteristic" => return vec!["Характеристика".to_string()],
        "BusinessProcessRoutePointRef" => {
            return vec!["ТочкаМаршрутаБизнесПроцессаСсылка".to_string()]
        }
        "AccountingRegisterExtDimensions" => return vec!["РегистрБухгалтерииСубконто".into()],
        "ChartOfAccountsExtDimensionTypes" => return vec!["ПланСчетовВидыСубконто".into()],
        "ChartOfAccountsExtDimensionTypesRow" => return vec!["ПланСчетовВидыСубконтоСтрока".into()],
        "DisplacingCalculationTypes" => return vec!["ВытесняющиеВидыРасчета".into()],
        "DisplacingCalculationTypesRow" => return vec!["ВытесняющиеВидыРасчетаСтрока".into()],
        "BaseCalculationTypes" => return vec!["БазовыеВидыРасчета".into()],
        "BaseCalculationTypesRow" => return vec!["БазовыеВидыРасчетаСтрока".into()],
        "LeadingCalculationTypes" => return vec!["ВедущиеВидыРасчета".into()],
        "LeadingCalculationTypesRow" => return vec!["ВедущиеВидыРасчетаСтрока".into()],
        _ => {}
    }
    let suffix = match derived.strip_prefix(obj_type) {
        Some("Ref") => "Ссылка",
        Some("Object") => "Объект",
        Some("Selection") => "Выборка",
        Some("List") => "Список",
        Some("Manager") => "Менеджер",
        Some("Record") => "Запись",
        Some("RecordSet") => "НаборЗаписей",
        Some("RecordKey") => "КлючЗаписи",
        Some("RecordManager") => "МенеджерЗаписи",
        Some("ValueManager") => "МенеджерЗначения",
        Some("ValueKey") => "КлючЗначения",
        Some("TabularSection") => "ТабличнаяЧасть",
        Some("TabularSectionRow") => "ТабличнаяЧастьСтрока",
        _ => return Vec::new(),
    };
    ru_kind_spellings
        .iter()
        .map(|spelling| format!("{spelling}{suffix}"))
        .collect()
}

pub fn meta_remove_ru_manager(obj_type: &str) -> Option<&'static str> {
    match obj_type {
        "Catalog" => Some("Справочники"),
        "Document" => Some("Документы"),
        "Enum" => Some("Перечисления"),
        "Constant" => Some("Константы"),
        "InformationRegister" => Some("РегистрыСведений"),
        "AccumulationRegister" => Some("РегистрыНакопления"),
        "AccountingRegister" => Some("РегистрыБухгалтерии"),
        "CalculationRegister" => Some("РегистрыРасчета"),
        "ChartOfAccounts" => Some("ПланыСчетов"),
        "ChartOfCharacteristicTypes" => Some("ПланыВидовХарактеристик"),
        "ChartOfCalculationTypes" => Some("ПланыВидовРасчета"),
        "BusinessProcess" => Some("БизнесПроцессы"),
        "Task" => Some("Задачи"),
        "ExchangePlan" => Some("ПланыОбмена"),
        "Report" => Some("Отчеты"),
        "DataProcessor" => Some("Обработки"),
        "DocumentJournal" => Some("ЖурналыДокументов"),
        "SessionParameter" => Some("ПараметрыСеанса"),
        "WSReference" => Some("WSСсылки"),
        _ => None,
    }
}

pub(crate) fn role_restrictions_use_session_parameter(
    text: &str,
    name: &str,
) -> Result<bool, roxmltree::Error> {
    let document = Document::parse(text)?;
    let name = name.to_lowercase();
    let referenced = document
        .descendants()
        .filter(|node| node.has_tag_name("condition"))
        .any(|node| {
            let condition: String = node
                .children()
                .filter(Node::is_text)
                .filter_map(|child| child.text())
                .collect();
            condition.split('&').skip(1).any(|parameter| {
                parameter
                    .chars()
                    .take_while(|ch| ch.is_alphanumeric() || *ch == '_')
                    .flat_map(char::to_lowercase)
                    .eq(name.chars())
            })
        });
    Ok(referenced)
}

/// One place outside the removed object that names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetaRemoveReference {
    /// Another metadata object names it in a property of its XML source.
    Metadata { at: String, property: String },
    /// Module code names it on a line.
    Code { at: String, line: usize },
}

/// The references to the removed object found in one source file, addressed
/// logically: XML is metadata and refuses the removal, BSL is module code.
/// The text of a query held in XML — a dynamic list's `QueryText`, a data
/// composition `query` — is code too: it is searched with `query_patterns`
/// and reported by the line inside the query. A design-time value of data
/// composition settings is metadata searched with `query_patterns` too: the
/// dump writes it in the configuration's language.
pub fn meta_remove_references(
    source_set: &str,
    relative: &Path,
    text: &str,
    search: &MetaRemoveSearch,
) -> Vec<MetaRemoveReference> {
    meta_references(source_set, relative, text, search, None)
}

fn meta_references(
    source_set: &str,
    relative: &Path,
    text: &str,
    search: &MetaRemoveSearch,
    own_declarations: Option<&BTreeSet<uuid::Uuid>>,
) -> Vec<MetaRemoveReference> {
    let is_bsl = relative
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("bsl"));
    let mut found = Vec::new();
    let may_mention = if is_bsl {
        search.bsl_patterns.mentioned_in(text)
    } else {
        search.may_mention_xml(text)
    };
    if !may_mention {
        return found;
    }
    let (patterns, query_patterns) = (&search.patterns, &search.query_patterns);
    let (owner, descriptor) = meta_remove_referrer(relative);
    if is_bsl {
        let module = unica_source_designer::module_layout::platform_xml_module_identity(relative)
            .ok()
            .and_then(|identity| {
                unica_source_designer::module_layout::logical_module_from_metadata(
                    identity.address.as_str(),
                )
            })
            .unwrap_or(owner);
        for (index, line) in text.lines().enumerate() {
            if search.bsl_patterns.mentioned_in(line) {
                found.push(MetaRemoveReference::Code {
                    at: format!("{source_set}:{module}"),
                    line: index + 1,
                });
            }
        }
        return found;
    }
    let property_of_file = file_stem_string(relative);
    let Ok(document) = Document::parse(text.trim_start_matches('\u{feff}')) else {
        if patterns.mentioned_in(text) || search.owned_references.may_mention_uuid(text) {
            found.push(MetaRemoveReference::Metadata {
                at: format!("{source_set}:{owner}"),
                property: property_of_file,
            });
        }
        return found;
    };
    // A reference is a text or an attribute value: `<v8:Type>cfg:CatalogRef.X</v8:Type>`,
    // `<xr:Value name="Role.X">` or `<Command name="Catalog.X.StandardCommand.OpenList">`.
    let file_name = relative.file_name().and_then(|name| name.to_str());
    for node in document.descendants() {
        let holds_query = node.is_text()
            && node
                .parent_element()
                .is_some_and(|parent| query_text_element(file_name, parent));
        if holds_query {
            let at = query_text_address(source_set, &owner, node);
            for (index, line) in node.text().unwrap_or_default().lines().enumerate() {
                let reference = MetaRemoveReference::Code {
                    at: at.clone(),
                    line: index + 1,
                };
                if query_patterns.mentioned_in(line) && !found.contains(&reference) {
                    found.push(reference);
                }
            }
            continue;
        }
        // A design-time value — the value of a filter, a parameter or a
        // choice parameter in data composition settings — names a predefined
        // item or an enum value the way the dump is written, `Справочник.X.Y`
        // in a Russian configuration, so it is searched in both languages.
        if let Some(value) = node
            .parent_element()
            .filter(|parent| node.is_text() && design_time_value(*parent))
        {
            let text = node.text().unwrap_or_default();
            let reference = MetaRemoveReference::Metadata {
                at: query_text_address(source_set, &owner, node),
                property: design_time_property(value),
            };
            if query_patterns.mentioned_in(text) && !found.contains(&reference) {
                found.push(reference);
            }
            continue;
        }
        if descriptor
            && search.owned_references.duplicate_owner(node)
            && !own_declarations.is_some_and(|ids| {
                node.attribute("uuid")
                    .and_then(owned_references::parse_uuid)
                    .is_some_and(|id| ids.contains(&id))
            })
        {
            found.push(MetaRemoveReference::Metadata {
                at: nested_referrer(source_set, &owner, node),
                property: "metadata UUID is also declared by this object".to_string(),
            });
            continue;
        }
        let named = if node.is_text() {
            node.text()
                .is_some_and(|value| patterns.mentioned_in(value))
        } else {
            node.attributes()
                .any(|attribute| patterns.mentioned_in(attribute.value()))
        };
        if !named && !search.owned_references.blocks(node) {
            continue;
        }
        let reference = if descriptor {
            MetaRemoveReference::Metadata {
                at: nested_referrer(source_set, &owner, node),
                property: descriptor_property(node),
            }
        } else {
            MetaRemoveReference::Metadata {
                at: format!("{source_set}:{owner}"),
                property: property_of_file.clone(),
            }
        };
        if !found.contains(&reference) {
            found.push(reference);
        }
    }
    found
}

/// The namespaces of data composition, `…/data-composition-system/schema`,
/// `…/settings`, `…/common`, `…/area-template` and the others.
const DATA_COMPOSITION_NAMESPACE: &str = "http://v8.1c.ru/8.1/data-composition-system/";

/// The namespace of a data composition schema.
const DATA_COMPOSITION_SCHEMA_NAMESPACE: &str =
    "http://v8.1c.ru/8.1/data-composition-system/schema";

/// Whether an element of an XML source holds query-language text, which is
/// searched like code: a dynamic list's `QueryText` and a data composition
/// `query` anywhere, every expression of data composition — an element of a
/// data composition namespace named `expression` or `…Expression`, in a
/// template or in a dynamic list of a form — and the access restriction
/// `condition` of role rights.
fn query_text_element(file_name: Option<&str>, element: roxmltree::Node<'_, '_>) -> bool {
    let name = element.tag_name().name();
    match name {
        "QueryText" | "query" => true,
        "condition" => file_name == Some("Rights.xml"),
        _ => {
            matches!(file_name, Some("Template.xml" | "Form.xml"))
                && (name == "expression" || name.ends_with("Expression"))
                && element
                    .tag_name()
                    .namespace()
                    .is_some_and(|namespace| namespace.starts_with(DATA_COMPOSITION_NAMESPACE))
        }
    }
}

/// Whether an element holds a data composition design-time value,
/// `xsi:type="dcscor:DesignTimeValue"`.
fn design_time_value(element: roxmltree::Node<'_, '_>) -> bool {
    element
        .attribute(("http://www.w3.org/2001/XMLSchema-instance", "type"))
        .and_then(|value| value.split_once(':'))
        .is_some_and(|(prefix, name)| {
            name == "DesignTimeValue"
                && element.lookup_namespace_uri(Some(prefix))
                    == Some("http://v8.1c.ru/8.1/data-composition-system/core")
        })
}

/// The property holding a design-time value: the outermost settings section
/// around it — `Filter`, `ConditionalAppearance` of a list or of the whole
/// form, `DataParameters`, the `InputParameters` or `AvailableValue` of a
/// field or parameter — or the element itself, `Value` of a schema parameter.
fn design_time_property(value: roxmltree::Node<'_, '_>) -> String {
    let section = value
        .ancestors()
        .filter(|ancestor| {
            matches!(
                ancestor.tag_name().name(),
                "filter"
                    | "conditionalAppearance"
                    | "ConditionalAppearance"
                    | "dataParameters"
                    | "inputParameters"
                    | "availableValue"
                    | "userFields"
            )
        })
        .last()
        .unwrap_or(value);
    let name = section.tag_name().name();
    let mut chars = name.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// The address of the query text holding a reference: the form attribute of
/// a dynamic list, the data set, field, calculated field, total, parameter or
/// settings variant of a data composition schema, the right entry of a role, as far as the
/// address grammar names it; otherwise the form, template or role that owns
/// the file. The grammar has no node for a nested schema or an output
/// template of the schema, so whatever lies inside one is addressed by the
/// template.
fn query_text_address(source_set: &str, owner: &str, node: roxmltree::Node<'_, '_>) -> String {
    let child_text = |element: roxmltree::Node<'_, '_>, name: &str| {
        element
            .children()
            .find(|child| child.is_element() && child.tag_name().name() == name)
            .and_then(|child| child.text())
            .map(|text| text.trim().to_string())
    };
    let mut segments = Vec::new();
    for ancestor in node.ancestors().filter(|ancestor| ancestor.is_element()) {
        // A nested schema and an output template of the schema have no node
        // in the address grammar; their parameters are not the schema's.
        if ancestor.tag_name().namespace() == Some(DATA_COMPOSITION_SCHEMA_NAMESPACE)
            && matches!(ancestor.tag_name().name(), "nestedSchema" | "template")
        {
            segments.clear();
            continue;
        }
        let member = |kind: &str, name: Option<String>| {
            name.map(|name| unica_address::address::member_address(&format!(".{kind}"), &name))
        };
        let segment = match ancestor.tag_name().name() {
            "Attribute" => member("Attribute", ancestor.attribute("name").map(str::to_string)),
            "dataSet" => member("DataSet", child_text(ancestor, "name")),
            "settingsVariant" => member("Setting", child_text(ancestor, "name")),
            "field" => member("Field", child_text(ancestor, "dataPath")),
            "calculatedField" => member("CalculatedField", child_text(ancestor, "dataPath")),
            "totalField" => member("Total", child_text(ancestor, "dataPath")),
            "parameter" => member("Parameter", child_text(ancestor, "name")),
            // A role's right entry is addressed `Right.<Kind>_<Name…>`, as
            // `right.set` addresses it.
            "object" => member(
                "Right",
                child_text(ancestor, "name").map(|object| object.replacen('.', "_", 1)),
            ),
            _ => None,
        };
        segments.extend(segment);
    }
    segments.reverse();
    while !segments.is_empty() {
        let candidate = format!("{source_set}:{owner}{}", segments.concat());
        if unica_address::address::QualifiedAddress::parse(&candidate).is_ok() {
            return candidate;
        }
        segments.pop();
    }
    format!("{source_set}:{owner}")
}

/// The metadata object a source file belongs to and whether the file is its
/// own descriptor: `Catalogs/X.xml` and `Catalogs/X/Forms/F.xml` are
/// descriptors, `Catalogs/X/Forms/F/Ext/Form.xml` belongs to `Catalog.X.Form.F`.
/// Files outside a metadata collection belong to the configuration.
pub fn meta_remove_referrer(relative: &Path) -> (String, bool) {
    let parts = relative
        .components()
        .filter_map(|component| component.as_os_str().to_str())
        .collect::<Vec<_>>();
    let layout = parts
        .first()
        .and_then(|directory| unica_source_designer::layout::metadata_kind_by_directory(directory));
    let (Some(layout), Some(owner)) = (layout, parts.get(1)) else {
        return ("Configuration".to_string(), false);
    };
    let strip = |part: &str| part.strip_suffix(".xml").unwrap_or(part).to_string();
    let mut address = format!("{}.{}", layout.tag, strip(owner));
    let mut rest = &parts[2..];
    while let [directory, child, tail @ ..] = rest {
        let kind = match *directory {
            "Forms" => "Form",
            "Templates" => "Template",
            "Commands" => "Command",
            "Recalculations" => "Recalculation",
            "Subsystems" => "Subsystem",
            _ => break,
        };
        address.push_str(&format!(".{kind}.{}", strip(child)));
        rest = tail;
    }
    (address, rest.is_empty())
}

/// The descriptor node holding the reference: the owner, or the attribute,
/// tabular section, dimension and so on it is declared in, as long as the
/// address grammar names that node.
fn nested_referrer(source_set: &str, owner: &str, node: roxmltree::Node<'_, '_>) -> String {
    let mut chain = declared_chain(node);
    while !chain.is_empty() {
        let candidate = format!("{source_set}:{owner}{}", chain.concat());
        if unica_address::address::QualifiedAddress::parse(&candidate).is_ok() {
            return candidate;
        }
        chain.pop();
    }
    format!("{source_set}:{owner}")
}

/// The name a descriptor node declares in its `<Properties><Name>`.
pub fn declared_name(node: roxmltree::Node<'_, '_>) -> Option<String> {
    node.children()
        .find(|child| child.has_tag_name("Properties"))?
        .children()
        .find(|child| child.has_tag_name("Name"))?
        .text()
        .map(|name| name.trim().to_string())
}

/// The `.Kind.Name` segments of the declared descriptor nodes from below the
/// described object down to `node` itself: an attribute of a tabular section
/// is `[".TabularSection.T", ".Attribute.A"]`, the object itself is `[]`.
pub fn declared_chain(node: roxmltree::Node<'_, '_>) -> Vec<String> {
    let mut chain = node
        .ancestors()
        .filter(|ancestor| ancestor.is_element())
        .filter_map(|ancestor| {
            declared_name(ancestor).map(|name| format!(".{}.{name}", ancestor.tag_name().name()))
        })
        .collect::<Vec<_>>();
    // The outermost declared node is the described object itself.
    chain.pop();
    chain.reverse();
    chain
}

/// The property of the descriptor node that holds the reference: the element
/// right under `<Properties>`, or the enclosing element when there is none.
fn descriptor_property(node: roxmltree::Node<'_, '_>) -> String {
    let holder = if node.is_element() {
        Some(node)
    } else {
        node.parent_element()
    };
    holder
        .into_iter()
        .flat_map(|holder| holder.ancestors())
        .filter(|ancestor| ancestor.is_element())
        .find(|ancestor| {
            ancestor
                .parent_element()
                .is_some_and(|parent| parent.has_tag_name("Properties"))
        })
        .or(holder)
        .map(|element| element.tag_name().name().to_string())
        .unwrap_or_default()
}

/// The patterns that name the removed object in one kind of source file,
/// with the patterns of query-language text held in it. Each pattern has its
/// searcher built once for the whole scan, not once per searched line.
pub struct MetaRemoveSearch {
    /// The object's name, when every pattern contains it and a text without
    /// it therefore names the object by none of them.
    name: Option<memmem::Finder<'static>>,
    patterns: MetaRemovePatterns,
    bsl_patterns: MetaRemovePatterns,
    query_patterns: MetaRemovePatterns,
    pub(crate) owned_references: OwnedRemovalReferences,
}

impl MetaRemoveSearch {
    pub fn new(name: &str, patterns: &[String], query_patterns: &[String]) -> Self {
        // XML is searched after parsing. A name of letters, digits and
        // underscores is not spelled by the five predefined entities, which
        // decode to `<>&"'`, nor by normalized line ends and attribute
        // whitespace; a DTD, which could declare an entity, fails the parse,
        // and the raw text is searched then. Character references and CDATA
        // sections, which may spell or join the name, are left to `may_mention_xml`.
        let identifier =
            !name.is_empty() && name.chars().all(|ch| ch.is_alphanumeric() || ch == '_');
        let in_every = patterns
            .iter()
            .chain(query_patterns)
            .all(|pattern| pattern.contains(name));
        Self {
            name: (identifier && in_every)
                .then(|| memmem::Finder::new(name.as_bytes()).into_owned()),
            patterns: MetaRemovePatterns::new(patterns),
            bsl_patterns: MetaRemovePatterns::for_bsl(patterns),
            query_patterns: MetaRemovePatterns::new(query_patterns),
            owned_references: OwnedRemovalReferences::default(),
        }
    }

    /// Whether some pattern may name the object in `text`; false means the
    /// name is absent from the text as searched. An XML text with a character
    /// reference, which may spell the name once decoded, or with a CDATA
    /// section, which the parser joins with the text around it, is always
    /// searched.
    fn may_mention_xml(&self, text: &str) -> bool {
        let Some(name) = &self.name else {
            return true;
        };
        let bytes = text.as_bytes();
        name.find(bytes).is_some()
            || self.owned_references.may_mention_uuid(text)
            || (!self.owned_references.is_empty()
                && (memmem::find(bytes, b"<!--").is_some()
                    || memmem::find(bytes.strip_prefix(b"<?xml ").unwrap_or(bytes), b"<?")
                        .is_some()))
            || memmem::find(bytes, b"&#").is_some()
            || memmem::find(bytes, b"<![CDATA[").is_some()
    }

    pub(crate) fn mentions_xml_value(&self, value: &str) -> bool {
        self.patterns.mentioned_in(value) || self.query_patterns.mentioned_in(value)
    }
}

/// Patterns naming the removed object, each with its searcher built once.
struct MetaRemovePatterns(Vec<MetaRemovePattern>);

struct MetaRemovePattern {
    finder: MetaRemoveFinder,
    /// The pattern ends with a dot: `Catalogs.X.` or the bare `X.` of a
    /// common module; whatever follows it is a member.
    open_end: bool,
    /// The bare common-module pattern `X.` must not follow a dot, where it
    /// names a member of another object.
    bare: bool,
    /// A documented short type name must not match the beginning of a
    /// qualified name for a different owner with the same name as the child.
    terminal: bool,
}

enum MetaRemoveFinder {
    Exact(Box<memmem::Finder<'static>>),
    Bsl(regex::Regex),
}

impl MetaRemovePatterns {
    fn new(patterns: &[String]) -> Self {
        Self::with_finder(patterns, |pattern| {
            MetaRemoveFinder::Exact(Box::new(
                memmem::Finder::new(pattern.as_bytes()).into_owned(),
            ))
        })
    }

    fn for_bsl(patterns: &[String]) -> Self {
        Self::with_finder(patterns, |pattern| {
            let literal = regex::escape(pattern);
            let expression = regex::RegexBuilder::new(&literal)
                .case_insensitive(true)
                .size_limit(usize::MAX)
                .build()
                .expect("an escaped metadata reference is a valid regex");
            MetaRemoveFinder::Bsl(expression)
        })
    }

    fn add_short_type_names(&mut self, names: &[String]) {
        self.0
            .extend(Self::for_bsl(names).0.into_iter().map(|mut pattern| {
                pattern.terminal = true;
                pattern
            }));
    }

    fn with_finder(patterns: &[String], finder: impl Fn(&str) -> MetaRemoveFinder) -> Self {
        Self(
            patterns
                .iter()
                .map(|pattern| MetaRemovePattern {
                    finder: finder(pattern),
                    open_end: pattern.ends_with('.'),
                    bare: pattern.ends_with('.') && !pattern[..pattern.len() - 1].contains('.'),
                    terminal: false,
                })
                .collect(),
        )
    }

    fn mentioned_in(&self, text: &str) -> bool {
        self.0.iter().any(|pattern| pattern.mentioned_in(text))
    }
}

impl MetaRemovePattern {
    /// Whether `text` names the object by the pattern as a whole name:
    /// `Catalog.X` does not match `Catalog.XY` or `MyCatalog.X`. The
    /// original text determines the identifier boundaries for either matcher.
    fn mentioned_in(&self, text: &str) -> bool {
        let identifier = |ch: char| ch.is_alphanumeric() || ch == '_';
        let whole_name = |start, end| {
            let before = text[..start].chars().next_back();
            let after = text[end..].chars().next();
            !before.is_some_and(|ch| identifier(ch) || (self.bare && ch == '.'))
                && (!self.terminal || after != Some('.'))
                && (self.open_end || !after.is_some_and(identifier))
        };
        match &self.finder {
            MetaRemoveFinder::Exact(finder) => finder
                .find_iter(text.as_bytes())
                .any(|start| whole_name(start, start + finder.needle().len())),
            MetaRemoveFinder::Bsl(finder) => finder
                .find_iter(text)
                .any(|found| whole_name(found.start(), found.end())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(found: &[MetaRemoveReference]) -> Vec<usize> {
        found
            .iter()
            .filter_map(|reference| match reference {
                MetaRemoveReference::Code { line, .. } => Some(*line),
                MetaRemoveReference::Metadata { .. } => None,
            })
            .collect()
    }

    fn catalog_code_search(name: &str) -> MetaRemoveSearch {
        let patterns = meta_remove_search_patterns("Catalog", name, "Catalogs");
        MetaRemoveSearch::new(name, &patterns, &[])
    }

    #[test]
    fn ws_reference_manager_matches_its_whole_type_name() {
        let (metadata, code) = meta_remove_searches("WSReference", "Payment", "WSReferences", b"")
            .expect("WS references have no nested types");
        let descriptor = Path::new("Documents/Invoice.xml");
        let text = "<Document><Properties><Type>cfg:WSReferenceManager.Payment</Type></Properties></Document>";
        assert_eq!(
            meta_remove_references("main", descriptor, text, &metadata).len(),
            1
        );

        let module = Path::new("CommonModules/Calls/Ext/Module.bsl");
        let text = "Тип(\"WSReferenceManager.Payment\");\n\
                    Тип(\"WSСсылкаМенеджер.Payment\");\n\
                    Тип(\"WSReferenceManager.PaymentArchive\");";
        assert_eq!(
            lines(&meta_remove_references("main", module, text, &code)),
            vec![1, 2]
        );
    }

    #[test]
    fn integration_channel_manager_matches_the_declared_channel_of_the_removed_service() {
        let service = br#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses">
          <IntegrationService><Properties><Name>Bus</Name></Properties><ChildObjects>
            <IntegrationServiceChannel><Properties><Name>Inbox</Name></Properties></IntegrationServiceChannel>
          </ChildObjects></IntegrationService>
        </MetaDataObject>"#;
        let (metadata, code) =
            meta_remove_searches("IntegrationService", "Bus", "IntegrationServices", service)
                .expect("the service declares Inbox inline");
        let descriptor = Path::new("Documents/Invoice.xml");
        for (type_name, expected) in [
            ("IntegrationServiceChannelManager.Bus.Inbox", 1),
            ("IntegrationServiceChannelManager.Bus.InboxArchive", 0),
            ("IntegrationServiceChannelManager.BusArchive.Inbox", 0),
            ("IntegrationServiceChannelManager.Bus.Outbox", 0),
            ("IntegrationServiceChannelManager.Inbox", 0),
        ] {
            let text = format!(
                "<Document><Properties><Type>cfg:{type_name}</Type></Properties></Document>"
            );
            assert_eq!(
                meta_remove_references("main", descriptor, &text, &metadata).len(),
                expected,
                "{type_name}"
            );
        }
        let module = Path::new("CommonModules/Calls/Ext/Module.bsl");
        let text = "Тип(\"КаналСервисаИнтеграцииМенеджер.Bus.Inbox\");\n\
                    Тип(\"КаналСервисаИнтеграцииМенеджер.BusArchive.Inbox\");\n\
                    Тип(\"КаналСервисаИнтеграцииМенеджер.Inbox\");\n\
                    Type(\"IntegrationServiceChannelManager.Inbox\");\n\
                    Type(\"IntegrationServiceChannelManager.Inbox.Channel\");";
        assert_eq!(
            lines(&meta_remove_references("main", module, text, &code)),
            vec![1, 3, 4]
        );
    }

    #[test]
    fn russian_irregular_derived_names_match_in_code() {
        for (kind, directory, aliases) in [
            (
                "AccountingRegister",
                "AccountingRegisters",
                &["РегистрБухгалтерииСубконто"][..],
            ),
            (
                "ChartOfAccounts",
                "ChartsOfAccounts",
                &["ПланСчетовВидыСубконто", "ПланСчетовВидыСубконтоСтрока"][..],
            ),
            (
                "ChartOfCalculationTypes",
                "ChartsOfCalculationTypes",
                &[
                    "ВытесняющиеВидыРасчета",
                    "ВытесняющиеВидыРасчетаСтрока",
                    "БазовыеВидыРасчета",
                    "БазовыеВидыРасчетаСтрока",
                    "ВедущиеВидыРасчета",
                    "ВедущиеВидыРасчетаСтрока",
                ][..],
            ),
        ] {
            let (_, code) = meta_remove_searches(kind, "Payroll", directory, b"").unwrap();
            let module = Path::new("CommonModules/Calls/Ext/Module.bsl");
            for alias in aliases {
                let text = format!("Тип(\"{alias}.PayrollArchive\");\nТип(\"{alias}.Payroll\");");
                assert_eq!(
                    lines(&meta_remove_references("main", module, &text, &code)),
                    vec![2],
                    "{alias}"
                );
            }
        }
    }

    #[test]
    fn code_reference_matches_the_whole_name_without_case() {
        let module = Path::new("CommonModules/Calls/Ext/Module.bsl");
        let text = "Справочники.Единицы.СоздатьЭлемент();\n\
                    Ссылка = Catalogs.Единицы.EmptyRef();\n\
                    Справочники.ЕдиницыИзмерения.СоздатьЭлемент();\n\
                    МоиСправочники.Единицы.Создать();\n\
                    справочники.единицы.СоздатьЭлемент();\n\
                    Тип(\"CatalogRef.Единицы\");\n";
        let found = meta_remove_references("main", module, text, &catalog_code_search("Единицы"));
        assert_eq!(lines(&found), vec![1, 2, 5, 6]);
    }

    #[test]
    fn code_prefilter_admits_references_with_different_case() {
        let module = Path::new("CommonModules/Calls/Ext/Module.bsl");
        let text = "справочники.единицы.СоздатьЭлемент();\nCATALOGS.ЕДИНИЦЫ.EmptyRef();\n";
        let search = catalog_code_search("Единицы");
        assert_eq!(
            lines(&meta_remove_references("main", module, text, &search)),
            vec![1, 2]
        );
    }

    #[test]
    fn bare_common_module_call_does_not_follow_a_dot() {
        let module = Path::new("CommonModules/Calls/Ext/Module.bsl");
        let patterns = meta_remove_search_patterns("CommonModule", "Печать", "CommonModules");
        let search = MetaRemoveSearch::new("Печать", &patterns, &[]);
        let text = "Печать.Выполнить();\nДругой.Печать.Выполнить();\nПечатьФорм.Выполнить();\n";
        assert_eq!(
            lines(&meta_remove_references("main", module, text, &search)),
            vec![1]
        );
    }

    #[test]
    fn xml_spelling_the_name_by_character_reference_is_searched() {
        let descriptor = Path::new("Documents/Order.xml");
        let patterns = vec!["CatalogRef.Units".to_string()];
        let search = MetaRemoveSearch::new("Units", &patterns, &[]);
        let text = "<MetaDataObject><Document><Properties><Type>\
                    <v8:Type xmlns:v8=\"v8\">cfg:CatalogRef.&#85;nits</v8:Type>\
                    </Type></Properties></Document></MetaDataObject>";
        assert!(!text.contains("Units"));
        assert_eq!(
            meta_remove_references("main", descriptor, text, &search).len(),
            1
        );
    }

    #[test]
    fn xml_joining_the_name_across_cdata_is_searched() {
        let descriptor = Path::new("Documents/Order.xml");
        let patterns = vec!["CatalogRef.Units".to_string()];
        let search = MetaRemoveSearch::new("Units", &patterns, &[]);
        let text = "<MetaDataObject><Document><Properties><Type>\
                    <v8:Type xmlns:v8=\"v8\">cfg:CatalogRef.Un<![CDATA[its]]></v8:Type>\
                    </Type></Properties></Document></MetaDataObject>";
        assert!(!text.contains("Units"));
        assert_eq!(
            meta_remove_references("main", descriptor, text, &search).len(),
            1
        );
    }

    #[test]
    fn name_beyond_an_identifier_turns_the_name_filter_off() {
        // A name that is not an identifier may be spelled by an entity.
        let descriptor = Path::new("Documents/Order.xml");
        let patterns = vec!["CatalogRef.Un&its".to_string()];
        let search = MetaRemoveSearch::new("Un&its", &patterns, &[]);
        let text = "<MetaDataObject><Document><Properties><Type>\
                    <v8:Type xmlns:v8=\"v8\">cfg:CatalogRef.Un&amp;its</v8:Type>\
                    </Type></Properties></Document></MetaDataObject>";
        assert!(!text.contains("Un&its"));
        assert_eq!(
            meta_remove_references("main", descriptor, text, &search).len(),
            1
        );
    }

    #[test]
    fn pattern_without_the_name_turns_the_name_filter_off() {
        let module = Path::new("CommonModules/Calls/Ext/Module.bsl");
        let patterns = vec!["Units.".to_string(), "Other.Kind".to_string()];
        let search = MetaRemoveSearch::new("Units", &patterns, &[]);
        assert!(search.may_mention_xml("Other.Kind();"));
        assert_eq!(
            lines(&meta_remove_references(
                "main",
                module,
                "Other.Kind();\n",
                &search
            )),
            vec![1]
        );
    }
    #[test]
    fn form_homepage_removal_preserves_foreign_namespaces_and_exact_neighbours() {
        let page = r#"<HomePageWorkArea xmlns="http://v8.1c.ru/8.3/xcf/extrnprops" xmlns:x="urn:vendor">
<WorkingAreaTemplate>TwoColumnsEqualWidth</WorkingAreaTemplate>
<Column>
  <Item><Form>Document.Order.Form.Main</Form><Height>7</Height></Item>
  <Item><x:Form>Document.Order.Form.Main</x:Form><Form>Document.Order.Form.MainExtra</Form><Height>15</Height></Item>
  <x:Item><Form>Document.Order.Form.Main</Form></x:Item>
  <Item><Form>Document.Other.Form.Main</Form></Item>
  <Item><Form>Document.Order.Form.Main.Child</Form></Item>
</Column>
<Column><Item><Form>Document.Order.Form.Main</Form></Item></Column>
<x:Column><Item><Form>Document.Order.Form.Main</Form></Item></x:Column>
<Item><Form>Document.Order.Form.Main</Form></Item>
</HomePageWorkArea>"#;
        let expected = page
            .replace(
                "  <Item><Form>Document.Order.Form.Main</Form><Height>7</Height></Item>\n",
                "",
            )
            .replace(
                "<Column><Item><Form>Document.Order.Form.Main</Form></Item></Column>",
                "<Column></Column>",
            );
        let (updated, removed) =
            remove_home_page_form_entries(page, "Document.Order.Form.Main").unwrap();
        assert_eq!(updated, expected);
        assert_eq!(removed, 2);
        assert_eq!(
            meta_remove_composition_image(b"\xef\xbb\xbf", updated.clone()),
            format!("\u{feff}{updated}").into_bytes()
        );
    }

    /// rule: INV.SOURCE.COMMAND-GROUP-REMOVAL
    #[test]
    fn command_group_leaves_subsystem_and_main_section_interfaces_with_its_commands() {
        let text = "<CommandInterface>\r\n\
                    \t<CommandsPlacement>\r\n\
                    \t\t<Command name=\"CommonCommand.Б\">\r\n\
                    \t\t\t<CommandGroup>CommandGroup.Группа</CommandGroup>\r\n\
                    \t\t\t<Placement>Auto</Placement>\r\n\
                    \t\t</Command>\r\n\
                    \t\t<Command name=\"CommonCommand.В\">\r\n\
                    \t\t\t<CommandGroup>CommandGroup.ГруппаДругая</CommandGroup>\r\n\
                    \t\t\t<Placement>Auto</Placement>\r\n\
                    \t\t</Command>\r\n\
                    \t</CommandsPlacement>\r\n\
                    \t<CommandsOrder>\r\n\
                    \t\t<Command name=\"Catalog.Т.StandardCommand.Create\">\r\n\
                    \t\t\t<CommandGroup>CommandGroup.Группа</CommandGroup>\r\n\
                    \t\t</Command>\r\n\
                    \t\t<Command name=\"Catalog.Т.StandardCommand.OpenList\">\r\n\
                    \t\t\t<CommandGroup>NavigationPanelOrdinary</CommandGroup>\r\n\
                    \t\t</Command>\r\n\
                    \t</CommandsOrder>\r\n\
                    \t<GroupsOrder>\r\n\
                    \t\t<Group>ActionsPanelCreate</Group>\r\n\
                    \t\t<Group>CommandGroup.Группа</Group>\r\n\
                    \t\t<Group>CommandGroup.ГруппаДругая</Group>\r\n\
                    \t</GroupsOrder>\r\n\
                    </CommandInterface>\r\n";
        for path in [
            "Subsystems/П/Ext/CommandInterface.xml",
            "Ext/MainSectionCommandInterface.xml",
        ] {
            let (rules, _) = meta_remove_composition(Path::new(path)).unwrap();
            let (updated, removed) =
                remove_composition_entries(text, rules, "CommandGroup.Группа", &Default::default())
                    .unwrap();
            assert_eq!(removed, 3, "{path}");
            assert_eq!(
                updated,
                "<CommandInterface>\r\n\
                 \t<CommandsPlacement>\r\n\
                 \t\t<Command name=\"CommonCommand.В\">\r\n\
                 \t\t\t<CommandGroup>CommandGroup.ГруппаДругая</CommandGroup>\r\n\
                 \t\t\t<Placement>Auto</Placement>\r\n\
                 \t\t</Command>\r\n\
                 \t</CommandsPlacement>\r\n\
                 \t<CommandsOrder>\r\n\
                 \t\t<Command name=\"Catalog.Т.StandardCommand.OpenList\">\r\n\
                 \t\t\t<CommandGroup>NavigationPanelOrdinary</CommandGroup>\r\n\
                 \t\t</Command>\r\n\
                 \t</CommandsOrder>\r\n\
                 \t<GroupsOrder>\r\n\
                 \t\t<Group>ActionsPanelCreate</Group>\r\n\
                 \t\t<Group>CommandGroup.ГруппаДругая</Group>\r\n\
                 \t</GroupsOrder>\r\n\
                 </CommandInterface>\r\n",
                "{path}"
            );
        }
    }

    /// rule: INV.SOURCE.COMMAND-GROUP-REMOVAL
    #[test]
    fn command_group_leaves_a_form_interface_keeping_the_other_settings() {
        let text = "<Form>\n\
                    \t<CommandInterface>\n\
                    \t\t<NavigationPanel>\n\
                    \t\t\t<Item>\n\
                    \t\t\t\t<Command>CommonCommand.Б</Command>\n\
                    \t\t\t\t<Type>Auto</Type>\n\
                    \t\t\t\t<CommandGroup>CommandGroup.Группа</CommandGroup>\n\
                    \t\t\t</Item>\n\
                    \t\t</NavigationPanel>\n\
                    \t\t<CommandBar>\n\
                    \t\t\t<Item>\n\
                    \t\t\t\t<Command>Catalog.Т.StandardCommand.Copy</Command>\n\
                    \t\t\t\t<Type>Auto</Type>\n\
                    \t\t\t\t<CommandGroup>CommandGroup.Группа</CommandGroup>\n\
                    \t\t\t\t<DefaultVisible>false</DefaultVisible>\n\
                    \t\t\t</Item>\n\
                    \t\t\t<Item>\n\
                    \t\t\t\t<Command>CommonCommand.В</Command>\n\
                    \t\t\t\t<Type>Auto</Type>\n\
                    \t\t\t\t<CommandGroup>CommandGroup.ГруппаДругая</CommandGroup>\n\
                    \t\t\t</Item>\n\
                    \t\t</CommandBar>\n\
                    \t</CommandInterface>\n\
                    </Form>\n";
        assert!(meta_remove_is_form(Path::new(
            "Catalogs/Т/Forms/ФормаЭлемента/Ext/Form.xml"
        )));
        assert!(meta_remove_is_form(Path::new("CommonForms/Ф/Ext/Form.xml")));
        assert!(!meta_remove_is_form(Path::new("Catalogs/Т/Ext/Form.xml")));
        let (updated, removed) =
            remove_form_command_group_entries(text, "CommandGroup.Группа").unwrap();
        assert_eq!(removed, 2);
        assert_eq!(
            updated,
            "<Form>\n\
             \t<CommandInterface>\n\
             \t\t<NavigationPanel>\n\
             \t\t</NavigationPanel>\n\
             \t\t<CommandBar>\n\
             \t\t\t<Item>\n\
             \t\t\t\t<Command>Catalog.Т.StandardCommand.Copy</Command>\n\
             \t\t\t\t<Type>Auto</Type>\n\
             \t\t\t\t<DefaultVisible>false</DefaultVisible>\n\
             \t\t\t</Item>\n\
             \t\t\t<Item>\n\
             \t\t\t\t<Command>CommonCommand.В</Command>\n\
             \t\t\t\t<Type>Auto</Type>\n\
             \t\t\t\t<CommandGroup>CommandGroup.ГруппаДругая</CommandGroup>\n\
             \t\t\t</Item>\n\
             \t\t</CommandBar>\n\
             \t</CommandInterface>\n\
             </Form>\n"
        );
    }
}
