//! An external artifact's logical identity is independent of its export filename.

use crate::owner::prove_already_read_source_set_owner;
use crate::probe::{classify_already_read_config_dump_info_xml, ConfigDumpInfoXmlKind};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io;
use std::path::{Component, Path, PathBuf};
use unica_source_contract::portable_path::PortablePathExt;
use unica_source_contract::SourceSetKind;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalArtifactBinding {
    kind: &'static str,
    name: String,
    descriptor: PathBuf,
    payload: PathBuf,
    version: Option<String>,
}

impl ExternalArtifactBinding {
    /// Use the same owner evidence for reading and staged mutations. An
    /// actual runtime sidecar is not an artifact; its filename alone is
    /// insufficient to identify it.
    pub fn from_descriptor(
        source_kind: SourceSetKind,
        descriptor: &Path,
        bytes: &[u8],
    ) -> Result<Option<Self>, String> {
        if descriptor
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("ConfigDumpInfo.xml"))
            && classify_already_read_config_dump_info_xml(bytes)
                == ConfigDumpInfoXmlKind::RuntimeSidecar
        {
            return Ok(None);
        }
        let evidence = prove_already_read_source_set_owner(descriptor, bytes, source_kind)
            .map_err(|error| error.message)?;
        let name = evidence
            .artifact_name()
            .ok_or("external descriptor has no non-empty Properties/Name")?;
        let mut binding = Self::new(source_kind, name, descriptor)?;
        binding.version = evidence.version().map(str::to_owned);
        Ok(Some(binding))
    }

    /// Identity has already been observed by the caller's descriptor reader.
    /// This value maps paths; it does not grant read or write authority.
    pub fn new(source_kind: SourceSetKind, name: &str, descriptor: &Path) -> Result<Self, String> {
        let kind = match source_kind {
            SourceSetKind::ExternalProcessor => "ExternalDataProcessor",
            SourceSetKind::ExternalReport => "ExternalReport",
            _ => {
                return Err("external artifact mapping requires an external source set".to_string())
            }
        };
        if name.is_empty() || name.contains(['/', '\\', '.']) {
            return Err("external artifact has no valid logical owner name".to_string());
        }
        if !matches!(
            descriptor.components().collect::<Vec<_>>().as_slice(),
            [Component::Normal(_)]
        ) || descriptor
            .extension()
            .is_none_or(|extension| !extension.eq_ignore_ascii_case("xml"))
        {
            return Err("external artifact descriptor must be one immediate XML file".to_string());
        }
        let stem = descriptor
            .file_stem()
            .filter(|stem| !stem.is_empty())
            .ok_or("external artifact descriptor has no stem")?;
        Ok(Self {
            kind,
            name: name.to_string(),
            descriptor: descriptor.to_path_buf(),
            payload: PathBuf::from(stem),
            version: None,
        })
    }
    pub fn kind(&self) -> &'static str {
        self.kind
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn descriptor(&self) -> &Path {
        &self.descriptor
    }
    pub fn payload(&self) -> &Path {
        &self.payload
    }
    pub fn version(&self) -> Option<&str> {
        self.version.as_deref()
    }

    /// Placement binds the logical owner to its physical paths. The XML
    /// format is separate evidence used for write admission.
    pub fn same_placement(&self, other: &Self) -> bool {
        self.kind == other.kind
            && self.name == other.name
            && self.descriptor == other.descriptor
            && self.payload == other.payload
    }

    /// The canonical layout functions first describe a logical owner's path;
    /// only that exact first component is replaced by the proven physical root.
    pub fn physical_path(&self, canonical: &Path) -> Result<PathBuf, String> {
        let mut parts = canonical.components();
        let Some(Component::Normal(first)) = parts.next() else {
            return Err("external path has no owner component".to_string());
        };
        let remainder = parts.collect::<PathBuf>();
        if first == format!("{}.xml", self.name).as_str() && remainder.as_os_str().is_empty() {
            return Ok(self.descriptor.clone());
        }
        if first != self.name.as_str() {
            return Err("external path belongs to another logical owner".to_string());
        }
        Ok(self.payload.join(remainder))
    }
    pub fn module_owner_plan(
        &self,
        target: &unica_address::source_target::MetadataAddress,
        route: unica_address::module_routes::ModuleRouteKind,
        source_kind: SourceSetKind,
    ) -> Result<crate::owner::EventOwnerEvidencePlan, String> {
        let descriptors =
            crate::module_layout::module_descriptor_requirements(target, route, source_kind)?;
        self.physical_owner_plan(crate::owner::owner_evidence_plan(
            source_kind,
            target,
            &descriptors,
        )?)
    }

    pub fn physical_owner_plan(
        &self,
        mut plan: crate::owner::EventOwnerEvidencePlan,
    ) -> Result<crate::owner::EventOwnerEvidencePlan, String> {
        for descriptor in &mut plan.descriptors {
            descriptor.relative = self.physical_path(&descriptor.relative)?;
        }
        Ok(plan)
    }

    pub fn logical_path(&self, physical: &Path) -> Option<PathBuf> {
        if physical == self.descriptor {
            return Some(PathBuf::from(format!("{}.xml", self.name)));
        }
        physical
            .strip_prefix(&self.payload)
            .ok()
            .map(|tail| PathBuf::from(&self.name).join(tail))
    }
}

#[derive(Debug, Clone, Default)]
pub struct ExternalArtifactInventory {
    bindings: BTreeMap<String, ExternalArtifactBinding>,
}
impl ExternalArtifactInventory {
    pub fn insert(&mut self, binding: ExternalArtifactBinding) -> Result<(), String> {
        if self.bindings.contains_key(binding.name()) {
            return Err(format!(
                "external owner `{}.{}` is ambiguous",
                binding.kind(),
                binding.name()
            ));
        }
        self.bindings.insert(binding.name().to_string(), binding);
        Ok(())
    }
    pub fn get(&self, name: &str) -> Option<&ExternalArtifactBinding> {
        self.bindings.get(name)
    }
    /// A writer may use the payload only when no other proved owner maps to
    /// that directory. Distinct XML extensions can have the same file stem.
    pub fn owner_with_exclusive_payload(
        &self,
        name: &str,
        equivalent: impl Fn(&OsStr, &OsStr) -> io::Result<bool>,
    ) -> Result<Option<&ExternalArtifactBinding>, String> {
        let Some(owner) = self.get(name) else {
            return Ok(None);
        };
        let payload = owner.payload().as_os_str();
        for other in self.iter().filter(|other| other.name() != name) {
            let equal = |other: &Path| {
                equivalent(payload, other.as_os_str()).map_err(|err| err.to_string())
            };
            if equal(other.payload())? || equal(other.descriptor())? {
                return Err(format!(
                    "external owner `{name}` cannot exclusively use `{}` with `{}`",
                    owner.payload().portable(),
                    other.descriptor().portable(),
                ));
            }
        }
        Ok(Some(owner))
    }
    pub fn iter(&self) -> impl Iterator<Item = &ExternalArtifactBinding> {
        self.bindings.values()
    }
    pub fn is_empty(&self) -> bool {
        self.bindings.is_empty()
    }
    pub fn has_uniform_format(&self, version: &str) -> bool {
        !self.is_empty()
            && self
                .iter()
                .all(|binding| binding.version() == Some(version))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn case_sensitive(left: &OsStr, right: &OsStr) -> io::Result<bool> {
        Ok(left == right)
    }

    #[test]
    fn external_form_add_requires_exclusive_payload_even_for_distinct_xml_names() {
        let kind = SourceSetKind::ExternalProcessor;
        for (first, second) in [("alias.xml", "alias.XML"), ("alias.v1.Xml", "alias.v1.XML")] {
            let mut inventory = ExternalArtifactInventory::default();
            let a = ExternalArtifactBinding::new(kind, "First", Path::new(first)).unwrap();
            let b = ExternalArtifactBinding::new(kind, "Second", Path::new(second)).unwrap();
            assert_ne!(a.descriptor(), b.descriptor());
            assert_eq!(a.payload(), b.payload());
            inventory.insert(a).unwrap();
            inventory.insert(b).unwrap();
            inventory
                .insert(
                    ExternalArtifactBinding::new(kind, "Third", Path::new("third.xml")).unwrap(),
                )
                .unwrap();
            assert!(inventory.get("First").is_some());
            assert!(inventory.get("Second").is_some());
            assert!(inventory
                .owner_with_exclusive_payload("First", case_sensitive)
                .is_err());
            assert!(inventory
                .owner_with_exclusive_payload("Second", case_sensitive)
                .is_err());
            assert!(inventory
                .owner_with_exclusive_payload("Third", case_sensitive)
                .unwrap()
                .is_some());
        }
        for path in ["alias", "alias.epf", "alias.xml.bak", "nested/alias.xml"] {
            assert!(ExternalArtifactBinding::new(kind, "Other", Path::new(path)).is_err());
        }
    }

    #[test]
    fn external_form_add_refuses_a_payload_occupied_by_a_descriptor() {
        let kind = SourceSetKind::ExternalReport;
        let mut inventory = ExternalArtifactInventory::default();
        inventory
            .insert(
                ExternalArtifactBinding::new(kind, "First", Path::new("alias.xml.xml")).unwrap(),
            )
            .unwrap();
        inventory
            .insert(ExternalArtifactBinding::new(kind, "Second", Path::new("alias.xml")).unwrap())
            .unwrap();
        assert!(inventory
            .owner_with_exclusive_payload("First", case_sensitive)
            .is_err());
        assert!(inventory
            .owner_with_exclusive_payload("Second", case_sensitive)
            .unwrap()
            .is_some());
    }

    #[test]
    fn external_form_add_uses_the_source_directories_name_equivalence() {
        let kind = SourceSetKind::ExternalProcessor;
        let mut inventory = ExternalArtifactInventory::default();
        inventory
            .insert(ExternalArtifactBinding::new(kind, "First", Path::new("alias.xml")).unwrap())
            .unwrap();
        inventory
            .insert(ExternalArtifactBinding::new(kind, "Second", Path::new("ALIAS.XML")).unwrap())
            .unwrap();
        assert!(inventory
            .owner_with_exclusive_payload("First", case_sensitive)
            .unwrap()
            .is_some());
        assert!(inventory
            .owner_with_exclusive_payload("First", |left, right| Ok(
                left.eq_ignore_ascii_case(right)
            ))
            .is_err());
    }
}
