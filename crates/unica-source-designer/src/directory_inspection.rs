//! Classify immediate Designer descriptors before the directory is declared as a source set.

use crate::external_artifact::ExternalArtifactBinding;
use crate::owner::prove_already_read_source_set_owner;
use crate::probe::{classify_already_read_config_dump_info_xml, ConfigDumpInfoXmlKind};
use serde::Serialize;
use std::path::Path;
use unica_source_contract::SourceSetKind;

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct SourceObject {
    pub kind: String,
    pub name: String,
}

#[derive(Debug, Default)]
pub struct DirectoryInventory {
    kinds: std::collections::BTreeSet<&'static str>,
    objects: Vec<SourceObject>,
    invalid_descriptor: bool,
}

#[derive(Debug, Serialize)]
pub struct DirectoryInspection {
    pub kind: &'static str,
    pub objects: Vec<SourceObject>,
}

impl DirectoryInventory {
    pub fn observe(&mut self, descriptor: &Path, bytes: &[u8]) {
        let probe = classify_already_read_config_dump_info_xml(bytes);
        if probe == ConfigDumpInfoXmlKind::RuntimeSidecar
            && descriptor
                .as_os_str()
                .eq_ignore_ascii_case("ConfigDumpInfo.xml")
        {
            return;
        }
        if probe == ConfigDumpInfoXmlKind::MetadataDescriptor
            && descriptor
                .as_os_str()
                .eq_ignore_ascii_case("Configuration.xml")
        {
            if let Ok(owner) =
                prove_already_read_source_set_owner(descriptor, bytes, SourceSetKind::Configuration)
            {
                self.kinds.insert(if owner.is_configuration_extension() {
                    "extension"
                } else {
                    "configuration"
                });
                if let Some(name) = owner.artifact_name() {
                    self.objects.push(SourceObject {
                        kind: "Configuration".to_owned(),
                        name: name.to_owned(),
                    });
                } else {
                    self.invalid_descriptor = true;
                }
                return;
            }
        }
        let (kind, label) = match probe {
            ConfigDumpInfoXmlKind::ExternalProcessor => {
                (SourceSetKind::ExternalProcessor, "external_processor")
            }
            ConfigDumpInfoXmlKind::ExternalReport => {
                (SourceSetKind::ExternalReport, "external_report")
            }
            _ => {
                self.invalid_descriptor = true;
                return;
            }
        };
        match ExternalArtifactBinding::from_descriptor(kind, descriptor, bytes) {
            Ok(Some(binding)) => {
                self.kinds.insert(label);
                self.objects.push(SourceObject {
                    kind: binding.kind().to_owned(),
                    name: binding.name().to_owned(),
                });
            }
            _ => self.invalid_descriptor = true,
        }
    }

    pub fn finish(mut self, empty: bool) -> DirectoryInspection {
        self.objects.sort_unstable();
        let duplicate = self.objects.windows(2).any(|pair| pair[0] == pair[1]);
        let kind = if empty {
            "empty"
        } else if self.invalid_descriptor || duplicate || self.kinds.is_empty() {
            self.objects.clear();
            "unsupported"
        } else if self.kinds.len() > 1 {
            "mixed"
        } else {
            *self.kinds.first().expect("one classified kind")
        };
        DirectoryInspection {
            kind,
            objects: self.objects,
        }
    }
}
