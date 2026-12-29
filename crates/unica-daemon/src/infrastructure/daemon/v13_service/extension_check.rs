use super::{error_result, ActorBoundExecution};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use unica_address::address::{NodeKind, QualifiedAddress};
use unica_address::source_target::MetadataAddress;
use unica_execution_contract::invocation::DomainResult;
use unica_metadata::configuration::extension_mode_is_above_base;
use unica_refusal::RefusalCode;
use unica_source_contract::read::{FileStamp, SourceDirectory};
use unica_source_contract::SourceSetKind;
use unica_source_designer::format_profile::require_supported_root_version;
use unica_source_designer::inventory::EDT_SOURCE_MARKERS;
use unica_source_designer::layout::metadata_descriptor_relative;
use unica_source_designer::owner::{
    parse_platform_xml_document, registered_child_name, validate_source_set_owner, MD_CLASSES_NS,
};
use unica_work_control::cancellation::CancellationToken;
use unica_work_control::provider_deadline::ProviderDeadline;
use unica_workspace::paths::{normalize_path_identity, path_starts_with_host_root};
use unica_workspace::read::open_source_directory;
use unica_workspace::selection_evidence::SourceSelectionEvidenceErrorKind;
use uuid::Uuid;

#[derive(Clone, Copy)]
struct Finding {
    status: &'static str,
    field: &'static str,
    message: &'static str,
}

const BAD_INPUT: Finding = Finding {
    status: "invalid_input",
    field: "input",
    message: "Select a readable local Designer export directory.",
};
const MISSING_INPUT: Finding = Finding {
    status: "sources_missing",
    field: "input",
    message: "Select an extension directory with all registered descriptors and Configuration.xml.",
};
const INVALID_SOURCES: Finding = Finding {
    status: "invalid_sources",
    field: "input",
    message: "Repair or export the extension sources and select the directory again.",
};
const BASE_UNAVAILABLE: Finding = Finding {
    status: "base_unavailable",
    field: "base",
    message: "Select a readable main configuration with complete Designer sources.",
};

pub(super) fn execute(
    invocation: &ActorBoundExecution,
    cancellation: &CancellationToken,
) -> DomainResult {
    let arguments = invocation.arguments();
    let Some(args) = arguments.get("args").and_then(serde_json::Value::as_object) else {
        return invalid_call();
    };
    if arguments.len() != 2 || args.len() != 2 {
        return invalid_call();
    }
    let (Some(input), Some(base)) = (
        args.get("input").and_then(serde_json::Value::as_str),
        args.get("base").and_then(serde_json::Value::as_str),
    ) else {
        return invalid_call();
    };
    let Ok(base) = QualifiedAddress::parse(base) else {
        return verdict(Err(BASE_UNAVAILABLE));
    };
    if !matches!(base.segments(), [node] if node.kind() == NodeKind::Configuration && node.name().is_none())
        || base.line_range().is_some()
    {
        return verdict(Err(BASE_UNAVAILABLE));
    }
    let Ok(sources) = invocation.layout_sources() else {
        return verdict(Err(BASE_UNAVAILABLE));
    };
    let Some(base) = sources.iter().find(|source| {
        source.name() == base.source_set() && source.kind() == SourceSetKind::Configuration
    }) else {
        return verdict(Err(BASE_UNAVAILABLE));
    };
    let read = ReadControl {
        deadline: base.deadline(),
        cancellation,
    };
    let evidence = invocation.source_selection_evidence();
    let observed = (|| {
        let path = input_directory(evidence.workspace_path(), input)?;
        let protected = evidence
            .source_set_paths()
            .map(|root| evidence.workspace_path().join(root));
        let overlaps = |left: &Path, right: &Path| {
            path_starts_with_host_root(left, right) || path_starts_with_host_root(right, left)
        };
        for root in protected {
            if overlaps(&path, &root) {
                return Err(source_overlap());
            }
        }
        let directory = open_source_directory(&path).map_err(input_read_failure)?;
        let identity = normalize_path_identity(&path).map_err(|_| BAD_INPUT)?;
        for root in evidence.source_set_paths() {
            let root = normalize_path_identity(&evidence.workspace_path().join(root))
                .map_err(|_| BAD_INPUT)?;
            if overlaps(&identity, &root) {
                return Err(source_overlap());
            }
        }
        if identity.components().any(is_git_directory) {
            return Err(BAD_INPUT);
        }
        require_designer_directory(&directory).map_err(input_read_failure)?;
        let mut extension = ObservedDirectory::new(&directory, &read);
        let mut configuration = ObservedDirectory::new(base.root(), &read);
        let result = compare(&mut extension, &mut configuration);
        extension.verify().map_err(input_read_failure)?;
        require_designer_directory(&directory).map_err(input_read_failure)?;
        configuration.verify().map_err(|_| BASE_UNAVAILABLE)?;
        result
    })();
    if let Err(error) = evidence.validate(read.deadline, cancellation) {
        return error_result(
            None,
            match error.kind() {
                SourceSelectionEvidenceErrorKind::Cancelled => RefusalCode::Cancelled,
                SourceSelectionEvidenceErrorKind::Deadline => RefusalCode::DeadlineExceeded,
                SourceSelectionEvidenceErrorKind::Changed => RefusalCode::SourceSelectionChanged,
                SourceSelectionEvidenceErrorKind::Provider => RefusalCode::InvalidState,
            },
            "The source selection could not be confirmed for this check.",
        );
    }
    verdict(observed)
}

fn input_directory(workspace: &Path, input: &str) -> Result<PathBuf, Finding> {
    let input = input.replace('\\', "/");
    let path = Path::new(&input);
    if input.trim().is_empty()
        || input.contains('\0')
        || unica_workspace::paths::is_foreign_absolute_path(&input)
        || path
            .components()
            .any(|part| part == Component::ParentDir || is_git_directory(part))
        || (!path.is_absolute()
            && matches!(
                path.components().next(),
                Some(Component::Prefix(_) | Component::RootDir)
            ))
    {
        return Err(BAD_INPUT);
    }
    Ok(workspace.join(path))
}

fn require_designer_directory(directory: &SourceDirectory) -> io::Result<()> {
    for marker in EDT_SOURCE_MARKERS {
        match directory.relative_file_stamp(Path::new(marker)) {
            Ok(None) => {}
            Err(error) if error.kind() == io::ErrorKind::NotADirectory => {}
            Ok(Some(_)) => return Err(invalid_xml()),
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn is_git_directory(component: Component<'_>) -> bool {
    matches!(component, Component::Normal(name) if name.eq_ignore_ascii_case(".git"))
}

fn source_overlap() -> Finding {
    Finding {
        status: "input_overlaps_source",
        field: "input",
        message: "Select a directory outside the source sets already in the project.",
    }
}

fn invalid_call() -> DomainResult {
    error_result(
        None,
        RefusalCode::BadValue,
        "extension.check requires args.input and args.base and takes no dryRun or infobase.",
    )
}

fn verdict(result: Result<(), Finding>) -> DomainResult {
    let mut result_data = DomainResult::success("Extension compatibility check completed.");
    result_data.data = Some(match result {
        Ok(()) => json!({"op":"extension.check","status":"compatible"}),
        Err(finding) => json!({
            "op":"extension.check", "status":finding.status,
            "field":finding.field, "message":finding.message
        }),
    });
    result_data
}

fn input_read_failure(error: io::Error) -> Finding {
    match error.kind() {
        io::ErrorKind::NotFound => MISSING_INPUT,
        _ => INVALID_SOURCES,
    }
}

struct ReadControl<'a> {
    deadline: ProviderDeadline,
    cancellation: &'a CancellationToken,
}

impl ReadControl<'_> {
    fn checkpoint(&self) -> io::Result<()> {
        if self.cancellation.is_cancelled() || self.deadline.is_elapsed() {
            return Err(io::Error::other("extension check stopped"));
        }
        Ok(())
    }
}

struct ObservedDirectory<'a> {
    directory: &'a SourceDirectory,
    read: &'a ReadControl<'a>,
    files: BTreeMap<PathBuf, FileStamp>,
}

impl<'a> ObservedDirectory<'a> {
    fn new(directory: &'a SourceDirectory, read: &'a ReadControl<'a>) -> Self {
        Self {
            directory,
            read,
            files: BTreeMap::new(),
        }
    }

    fn read(&mut self, path: &Path) -> io::Result<Vec<u8>> {
        self.read.checkpoint()?;
        let mut file = self.directory.open_relative_regular_nofollow(path)?;
        let stamp = file.stamp()?;
        if file.hard_link_count()? != 1 {
            return Err(io::Error::other("descriptor has more than one link"));
        }
        let mut bytes = Vec::new();
        let mut buffer = [0; 8192];
        loop {
            self.read.checkpoint()?;
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            bytes.extend_from_slice(&buffer[..count]);
        }
        if file.stamp()? != stamp {
            return Err(io::Error::other("descriptor changed during the check"));
        }
        self.files.insert(path.to_owned(), stamp);
        Ok(bytes)
    }

    fn verify(&self) -> io::Result<()> {
        self.directory.validate_named_identity()?;
        for (path, stamp) in &self.files {
            self.read.checkpoint()?;
            if self.directory.relative_file_stamp(path)?.as_ref() != Some(stamp) {
                return Err(io::Error::other("descriptor changed during the check"));
            }
        }
        Ok(())
    }
}

struct Configuration {
    extension: bool,
    mode: Option<String>,
    id_mapping_confirmed: bool,
    objects: BTreeSet<(String, String)>,
}

impl Configuration {
    fn read(directory: &mut ObservedDirectory<'_>) -> io::Result<Self> {
        let path = Path::new("Configuration.xml");
        let bytes = directory.read(path)?;
        let (_, document) = parse_platform_xml_document(path, &bytes).map_err(|_| invalid_xml())?;
        let root = document.root_element();
        validate_source_set_owner(root, SourceSetKind::Configuration, path)
            .map_err(|_| invalid_xml())?;
        let owner = root
            .children()
            .find(roxmltree::Node::is_element)
            .ok_or_else(invalid_xml)?;
        require_supported_root_version(root.attribute("version")).map_err(|_| invalid_xml())?;
        let properties = unique_child(owner, "Properties")?.ok_or_else(invalid_xml)?;
        property(properties, "Name")?.ok_or_else(invalid_xml)?;
        let extension = match property(properties, "ConfigurationExtensionPurpose")?.as_deref() {
            Some("Patch" | "Customization" | "AddOn") => true,
            None => false,
            Some(_) => return Err(invalid_xml()),
        };
        let mode = property(
            properties,
            if extension {
                "ConfigurationExtensionCompatibilityMode"
            } else {
                "CompatibilityMode"
            },
        )?;
        let id_mapping_confirmed = match property(
            properties,
            "KeepMappingToExtendedConfigurationObjectsByIDs",
        )?
        .as_deref()
        {
            Some("true" | "1") => true,
            None | Some("false" | "0") => false,
            Some(_) => return Err(invalid_xml()),
        };
        let children = unique_child(owner, "ChildObjects")?.ok_or_else(invalid_xml)?;
        let mut objects = BTreeSet::new();
        for child in children.children().filter(roxmltree::Node::is_element) {
            let kind = child.tag_name();
            let name = registered_child_name(child).ok_or_else(invalid_xml)?;
            if kind.namespace() != Some(MD_CLASSES_NS)
                || !objects.insert((kind.name().to_owned(), name))
            {
                return Err(invalid_xml());
            }
        }
        Ok(Self {
            extension,
            mode,
            id_mapping_confirmed,
            objects,
        })
    }
}

fn invalid_xml() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid Designer descriptor")
}

fn unique_child<'a, 'input>(
    owner: roxmltree::Node<'a, 'input>,
    name: &str,
) -> io::Result<Option<roxmltree::Node<'a, 'input>>> {
    let mut children = owner
        .children()
        .filter(|child| child.has_tag_name((MD_CLASSES_NS, name)));
    let child = children.next();
    if children.next().is_some() {
        return Err(invalid_xml());
    }
    Ok(child)
}

fn property(owner: roxmltree::Node<'_, '_>, name: &str) -> io::Result<Option<String>> {
    let Some(child) = unique_child(owner, name)? else {
        return Ok(None);
    };
    if child.children().any(|node| node.is_element()) {
        return Err(invalid_xml());
    }
    let text = child
        .children()
        .filter(roxmltree::Node::is_text)
        .filter_map(|node| node.text())
        .collect::<String>();
    let text = text.trim();
    if text.is_empty() {
        return Err(invalid_xml());
    }
    Ok(Some(text.to_owned()))
}

fn read_object(
    directory: &mut ObservedDirectory<'_>,
    kind: &str,
    name: &str,
    source_kind: SourceSetKind,
) -> io::Result<(Uuid, Option<Uuid>)> {
    let address =
        MetadataAddress::parse_logical(&format!("{kind}.{name}")).map_err(|_| invalid_xml())?;
    let path = metadata_descriptor_relative(&address, source_kind).map_err(|_| invalid_xml())?;
    let raw = directory.read(&path)?;
    let (_, document) = parse_platform_xml_document(&path, &raw).map_err(|_| invalid_xml())?;
    let root = document.root_element();
    if !root.has_tag_name((MD_CLASSES_NS, "MetaDataObject")) {
        return Err(invalid_xml());
    }
    let mut owners = root.children().filter(roxmltree::Node::is_element);
    let owner = owners.next().ok_or_else(invalid_xml)?;
    let properties = unique_child(owner, "Properties")?.ok_or_else(invalid_xml)?;
    if owners.next().is_some()
        || !owner.has_tag_name((MD_CLASSES_NS, kind))
        || property(properties, "Name")?.as_deref() != Some(name)
    {
        return Err(invalid_xml());
    }
    let id = owner
        .attribute("uuid")
        .and_then(|uuid| Uuid::parse_str(uuid).ok())
        .ok_or_else(invalid_xml)?;
    let parent = property(properties, "ExtendedConfigurationObject")?;
    let parent = match parent {
        Some(parent) => Some(Uuid::parse_str(&parent).map_err(|_| invalid_xml())?),
        None if property(properties, "ObjectBelonging")?.as_deref() == Some("Adopted") => {
            return Err(invalid_xml());
        }
        None => None,
    };
    Ok((id, parent))
}

fn compare(
    extension: &mut ObservedDirectory<'_>,
    base: &mut ObservedDirectory<'_>,
) -> Result<(), Finding> {
    let input = Configuration::read(extension).map_err(input_read_failure)?;
    if !input.extension {
        return Err(Finding {
            status: "not_extension",
            field: "input",
            message: "This directory contains a main configuration. Select an extension.",
        });
    }
    let mut borrowed = BTreeMap::<&str, BTreeSet<Uuid>>::new();
    for (kind, name) in &input.objects {
        let (_, parent) = read_object(extension, kind, name, SourceSetKind::Extension)
            .map_err(input_read_failure)?;
        if let Some(parent) = parent {
            borrowed.entry(kind).or_default().insert(parent);
        }
    }
    let configuration = Configuration::read(base).map_err(|_| BASE_UNAVAILABLE)?;
    if configuration.extension {
        return Err(BASE_UNAVAILABLE);
    }
    const MISMATCH: Finding = Finding {
        status: "incompatible_base",
        field: "base",
        message: "The selected configuration does not satisfy the extension's borrowing or compatibility mode.",
    };
    if matches!((input.mode.as_deref(), configuration.mode.as_deref()), (Some(extension), Some(base)) if extension_mode_is_above_base(extension, base))
    {
        return Err(MISMATCH);
    }
    let mut found = BTreeSet::new();
    for (kind, name) in &configuration.objects {
        let Some(expected) = borrowed.get(kind.as_str()) else {
            continue;
        };
        let (id, _) = read_object(base, kind, name, SourceSetKind::Configuration)
            .map_err(|_| BASE_UNAVAILABLE)?;
        if expected.contains(&id) && !found.insert((kind.as_str(), id)) {
            return Err(BASE_UNAVAILABLE);
        }
    }
    if found.len() != borrowed.values().map(BTreeSet::len).sum::<usize>() {
        return Err(if !input.id_mapping_confirmed {
            Finding {
                status: "unverified",
                field: "input",
                message: "UUID evidence is incomplete for this extension's mapping mode.",
            }
        } else {
            MISMATCH
        });
    }
    Ok(())
}
