//! A reference to one of these roots blocks deletion instead of rewriting its owner.
use super::{ApplyPlanError, ApplyPlanErrorKind, ApplyProposal, MetadataPlanningRead};
use crate::remove::{meta_remove_referrer, reference_query::ReferenceQuery, MetaRemoveReference};
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use unica_source_contract::read::RetainedSourceRead;
use unica_source_designer::layout::MetadataLayout;

/// Keep topology reads on the very same proposal (including the Git index
/// when present) as all other inputs of this removal.
struct TopologyRead<'a, 'b>(&'a mut ApplyProposal<'b>);

impl RetainedSourceRead for TopologyRead<'_, '_> {
    fn read_regular_file(
        &mut self,
        relative: &Path,
        checkpoint: &mut dyn FnMut() -> io::Result<()>,
    ) -> io::Result<Vec<u8>> {
        checkpoint()?;
        self.0
            .read_guarded_bounded(relative, usize::MAX)
            .map_err(|e| io::Error::other(e.to_string()))?
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }

    fn complete(self: Box<Self>, checkpoint: &mut dyn FnMut() -> io::Result<()>) -> io::Result<()> {
        checkpoint()
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn blocking_references(
    reader: &impl MetadataPlanningRead,
    staged: &mut ApplyProposal<'_>,
    source: &str,
    layout: &MetadataLayout,
    name: &str,
    descriptor: &[u8],
    files: &[PathBuf],
    at: &str,
) -> Result<Vec<String>, ApplyPlanError> {
    let invalid = |message: String| {
        ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message).at_path(at)
    };
    let kind = layout.tag;
    let payload = Path::new(layout.directory).join(name);
    let selected = payload.with_extension("xml");
    let query =
        ReferenceQuery::for_unreferenced_removal(layout, name, descriptor).map_err(invalid)?;
    if kind == "Subsystem" {
        if let Some(property) = crate::subsystem_topology::removal_blocker(descriptor, name)
            .map_err(|e| invalid(e.to_string()))?
        {
            return Err(ApplyPlanError::new(
                ApplyPlanErrorKind::InvalidState,
                format!("Subsystem.{name} has nonempty {property}; empty it before removal"),
            )
            .at_path(at));
        }
        let nested = payload.join("Subsystems");
        if files.iter().any(|path| path.starts_with(&nested)) {
            return Err(invalid(format!(
                "cannot verify unregistered files under Subsystem.{name}.Subsystem"
            )));
        }
    }
    let topology = crate::subsystem_topology::read_registered_subsystem_topology(
        Box::new(TopologyRead(staged)),
        || Ok(()),
    )
    .map_err(|e| invalid(e.to_string()))?;
    let mut blocking = BTreeSet::new();
    let mut inspect = |staged: &mut ApplyProposal<'_>,
                       path: &Path,
                       bytes: &[u8]|
     -> Result<(), ApplyPlanError> {
        let rows = query
            .removal_references(source, path, bytes, |relative| {
                staged
                    .read_guarded_bounded(relative, usize::MAX)
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| "reference owner disappeared".to_string())
            })
            .map_err(|error| {
                let (owner, _) = meta_remove_referrer(path);
                invalid(format!(
                    "cannot verify references in {source}:{owner}: {error}"
                ))
            })?;
        for row in rows {
            blocking.insert(match row {
                MetaRemoveReference::Metadata { at, property } => format!("`{at}` → {property}"),
                MetaRemoveReference::Code { at, line } => format!("`{at}` line {line}"),
            });
        }
        Ok(())
    };
    for doc in topology.dependency_documents() {
        if doc.path != selected {
            inspect(staged, &doc.path, &doc.bytes)?;
        }
    }
    let configuration = &topology.dependency_documents()[0].bytes;
    let (_, doc) = unica_xml_format::read::parse_metadata_image(configuration).map_err(invalid)?;
    let registrations =
        unica_source_designer::registration::root_child_objects(&doc).map_err(invalid)?;
    let mut selected_count = 0;
    let available = files.iter().collect::<BTreeSet<_>>();
    for entry in registrations.children().filter(|n| n.is_element()) {
        let tag = entry.tag_name().name();
        let object = entry.text().unwrap_or_default().trim();
        if entry.tag_name().namespace() != registrations.tag_name().namespace()
            || entry.attributes().len() != 0
            || entry.children().any(|node| node.is_element())
            || entry.children().filter(|node| node.is_text()).count() != 1
            || !unica_metadata::identifier::is_1c_identifier(object)
        {
            return Err(invalid(format!("invalid {tag} registration")));
        }
        let registered = unica_source_designer::layout::metadata_kind(tag)
            .ok_or_else(|| invalid(format!("cannot verify {tag} registration")))?;
        let root = Path::new(registered.directory).join(object);
        if !available.contains(&root.with_extension("xml")) {
            return Err(invalid(format!(
                "missing descriptor for {source}:{tag}.{object}"
            )));
        }
        if tag == kind && unica_metadata::metadata_name_eq(name, object) {
            selected_count += 1;
        }
        if kind == "XDTOPackage"
            && tag == "XDTOPackage"
            && !available.contains(&root.join("Ext/Package.bin"))
        {
            return Err(invalid(format!("missing body for {source}:{tag}.{object}")));
        }
    }
    if selected_count != 1 {
        return Err(invalid(format!(
            "expected one registration of {kind}.{name}"
        )));
    }
    let mut inputs = Vec::new();
    for path in reader.removal_candidates().unwrap_or(files) {
        let body = kind == "XDTOPackage"
            && path
                .iter()
                .next()
                .is_some_and(|dir| dir.eq_ignore_ascii_case("XDTOPackages"))
            && path
                .file_name()
                .is_some_and(|file| file.eq_ignore_ascii_case("Package.bin"));
        if !body
            && (path == &selected
                || path.starts_with(&payload)
                || path == Path::new("Configuration.xml")
                || path == Path::new("ConfigDumpInfo.xml")
                || crate::remove::subsystem_parent_descriptors(path).is_some()
                || !path.extension().is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("xml") || ext.eq_ignore_ascii_case("bsl")
                }))
        {
            continue;
        }
        inputs.push(path);
    }
    let total = inputs.len();
    let step = total.div_ceil(100).max(1);
    for (i, path) in inputs.into_iter().enumerate() {
        let bytes = staged
            .read_guarded_bounded(path, usize::MAX)
            .map_err(|e| ApplyPlanError::staging(e, at))?
            .ok_or_else(|| invalid("reference input disappeared".into()))?;
        inspect(staged, path, &bytes)?;
        if i + 1 == total || (i + 1).is_multiple_of(step) {
            reader.report_removal_scan(i + 1, total);
        }
    }
    Ok(blocking.into_iter().collect())
}
