//! Search only registered descendants. They share the root descriptor's
//! live cursor unit, so resuming a page replays the same registration order.
use super::*;
use crate::infrastructure::v13_large_configuration::read_subsystem_roots;
use std::io::Read;
use unica_execution_contract::view_error::ViewError;
use unica_source_designer::owner::{metadata_artifact_property, MD_CLASSES_NS};
use unica_xml_format::names::xml_ncname_is_valid;

fn child_names(owner: roxmltree::Node<'_, '_>) -> Vec<String> {
    owner
        .children()
        .find(|n| n.has_tag_name((MD_CLASSES_NS, "ChildObjects")))
        .into_iter()
        .flat_map(|n| n.children())
        .filter(|n| n.has_tag_name((MD_CLASSES_NS, "Subsystem")))
        .map(|n| n.text().unwrap_or_default().to_owned())
        .collect()
}

struct Subsystem {
    synonym: Option<String>,
    children: Vec<String>,
}

pub(super) struct SubsystemWalk<'a> {
    builder: &'a WorkspaceFindDirectoryBuilder,
    source: &'a LayoutFindSource<'a>,
    deadline: ProviderDeadline,
    cancellation: &'a CancellationToken,
    roots: Option<HashSet<String>>,
}

impl<'a> SubsystemWalk<'a> {
    pub(super) fn new(
        builder: &'a WorkspaceFindDirectoryBuilder,
        source: &'a LayoutFindSource<'a>,
        deadline: ProviderDeadline,
        cancellation: &'a CancellationToken,
    ) -> Self {
        Self {
            builder,
            source,
            deadline,
            cancellation,
            roots: None,
        }
    }

    pub(super) fn offer_tree(
        &mut self,
        build: &mut DirectoryBuild,
        collection: &SourceDirectory,
        relative: &Path,
        name: &str,
        owner: roxmltree::Node<'_, '_>,
    ) -> Result<(), FindBuildError> {
        let children = child_names(owner);
        if children.is_empty() || build.live.as_ref().is_some_and(LiveNames::full) {
            return Ok(());
        }
        // Configuration.xml may be behind the live cursor. Read the complete
        // registration list lazily, once per source, even on continuation.
        if self.roots.is_none() {
            self.roots = Some(
                match registered_roots(self.source.root, self.deadline, self.cancellation) {
                    Ok(names) => names,
                    Err(error) if error.is_local_unreadable() => {
                        build.record_omission(self.source.name, "descriptor_unreadable");
                        HashSet::new()
                    }
                    Err(error) => return Err(error),
                },
            );
        }
        if !self
            .roots
            .as_ref()
            .is_some_and(|names| names.contains(name))
            || metadata_artifact_property(owner, "Name").as_deref() != Some(name)
        {
            return Ok(());
        }
        let at = format!("{}:Subsystem.{name}", self.source.name);
        self.children(build, collection, relative, &at, children)
    }

    fn directory(
        &self,
        parent: &SourceDirectory,
        name: &OsStr,
    ) -> Result<SourceDirectory, FindBuildError> {
        match retain_optional_child(parent, name, self.deadline, self.cancellation)? {
            Some(SourceEntry::Directory(dir)) => Ok(dir),
            None => Err(unreadable()),
            _ => Err(unsafe_layout_entry()),
        }
    }

    fn children(
        &self,
        build: &mut DirectoryBuild,
        parent: &SourceDirectory,
        descriptor: &Path,
        at: &str,
        names: Vec<String>,
    ) -> Result<(), FindBuildError> {
        if names.is_empty() || build.live.as_ref().is_some_and(LiveNames::full) {
            return Ok(());
        }
        if descriptor.components().count() + 1 > SOURCE_TREE_TRAVERSAL_MAX_DEPTH {
            return Err(FindBuildError::new(
                RefusalCode::ProviderLimitExceeded,
                "registered subsystem path exceeds the source tree traversal-depth limit",
            ));
        }
        let owner = descriptor.file_stem().ok_or_else(unsafe_layout_entry)?;
        let directory = self
            .directory(parent, owner)
            .and_then(|dir| self.directory(&dir, OsStr::new("Subsystems")));
        let directory = match directory {
            Ok(dir) => dir,
            Err(error) if error.is_local_unreadable() => {
                for _ in names {
                    build.record_omission(self.source.name, "descriptor_unreadable");
                }
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        let folder = descriptor.with_extension("").join("Subsystems");
        let mut seen = HashSet::new();
        for name in names {
            find_checkpoint(self.deadline, self.cancellation)?;
            if build.live.as_ref().is_some_and(LiveNames::full) {
                break;
            }
            if !seen.insert(name.clone()) {
                continue;
            }
            if !xml_ncname_is_valid(&name) || name.contains('.') {
                build.record_omission(self.source.name, "descriptor_unreadable");
                continue;
            }
            let child_at = format!("{at}.Subsystem.{name}");
            let relative = folder.join(format!("{name}.xml"));
            let child = match self.read_child(&directory, &relative, &name) {
                Ok(data) => data,
                Err(error) if error.is_local_unreadable() => {
                    build.record_omission(self.source.name, "descriptor_unreadable");
                    continue;
                }
                Err(error) => return Err(error),
            };
            self.builder.push(
                build,
                self.source,
                &child_at,
                "Subsystem",
                &name,
                child.synonym.as_deref(),
                &relative,
            )?;
            self.children(build, &directory, &relative, &child_at, child.children)?;
        }
        Ok(())
    }

    fn read_child(
        &self,
        directory: &SourceDirectory,
        relative: &Path,
        name: &str,
    ) -> Result<Subsystem, FindBuildError> {
        let file = match retain_optional_child(
            directory,
            relative.file_name().ok_or_else(unsafe_layout_entry)?,
            self.deadline,
            self.cancellation,
        )? {
            Some(SourceEntry::RegularFile(file)) => file,
            None => return Err(unreadable()),
            _ => return Err(unsafe_layout_entry()),
        };
        let mut bytes = Vec::new();
        let read = file
            .open_named_identity_for_read()
            .map_err(child_read_error)?
            .read_to_end(&mut bytes);
        find_checkpoint(self.deadline, self.cancellation)?;
        file.validate_named_identity()
            .map_err(|_| unsafe_layout_entry())?;
        read.map_err(|_| unreadable())?;
        let (_, document) =
            unica_source_designer::owner::parse_platform_xml_document(relative, &bytes)
                .map_err(|_| unreadable())?;
        let root = document.root_element();
        let mut elements = root.children().filter(|n| n.is_element());
        let owner = elements.next().ok_or_else(unreadable)?;
        let properties = owner
            .children()
            .find(|n| n.has_tag_name((MD_CLASSES_NS, "Properties")))
            .ok_or_else(unreadable)?;
        // As in view, the declared name must match the registration verbatim.
        if !root.has_tag_name((MD_CLASSES_NS, "MetaDataObject"))
            || !owner.has_tag_name((MD_CLASSES_NS, "Subsystem"))
            || elements.next().is_some()
            || unica_xml_format::read::child_text(properties, "Name", Some(MD_CLASSES_NS)) != name
        {
            return Err(unreadable());
        }
        let synonym = properties
            .children()
            .find(|n| n.has_tag_name((MD_CLASSES_NS, "Synonym")))
            .map(unica_xml_format::read::multilang_text)
            .filter(|s| !s.is_empty());
        Ok(Subsystem {
            synonym,
            children: child_names(owner),
        })
    }
}

fn registered_roots(
    root: &SourceDirectory,
    deadline: ProviderDeadline,
    cancellation: &CancellationToken,
) -> Result<HashSet<String>, FindBuildError> {
    let file = match retain_optional_child(
        root,
        OsStr::new("Configuration.xml"),
        deadline,
        cancellation,
    )? {
        Some(SourceEntry::RegularFile(file)) => file,
        None => return Err(unreadable()),
        _ => return Err(unsafe_layout_entry()),
    };
    let checkpoint = || {
        find_checkpoint(deadline, cancellation).map_err(|e| ViewError::new(e.code(), e.to_string()))
    };
    let reader = file
        .open_named_identity_for_read()
        .map_err(child_read_error)?;
    let names = read_subsystem_roots(reader, &checkpoint);
    file.validate_named_identity()
        .map_err(|_| unsafe_layout_entry())?;
    names.map_err(|e| FindBuildError {
        code: e.code(),
        detail: e.detail(),
        message: e.to_string(),
    })
}

fn unreadable() -> FindBuildError {
    FindBuildError::with_detail(
        RefusalDetail::SourceUnreadable,
        "cannot read a registered subsystem",
    )
}
