//! Classify immediate Designer descriptors before the directory is declared as a source set.

use crate::external_artifact::ExternalArtifactBinding;
use crate::owner::MD_CLASSES_NS;
use serde::Serialize;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use unica_source_contract::SourceSetKind;
use xml::reader::{ParserConfig, XmlEvent};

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

/// A descriptor can contain thousands of registrations unrelated to its identity.
/// Keep only the immediate owner, its name and the extension marker. The parser
/// still consumes and validates the complete XML document.
#[derive(Default)]
struct OwnerIdentity {
    depth: usize,
    metadata_root: bool,
    sidecar: bool,
    artifacts: usize,
    kind: Option<SourceSetKind>,
    properties: usize,
    in_properties: bool,
    names: usize,
    reading_name: bool,
    name: String,
    nested_name: bool,
    extension: bool,
}

impl OwnerIdentity {
    fn observe(&mut self, event: XmlEvent) {
        match event {
            XmlEvent::StartElement { name, .. } => {
                self.depth += 1;
                let md = name.namespace.as_deref() == Some(MD_CLASSES_NS);
                match self.depth {
                    1 => {
                        self.metadata_root = md && name.local_name == "MetaDataObject";
                        self.sidecar = name.local_name == "ConfigDumpInfo";
                    }
                    2 => {
                        self.artifacts += 1;
                        if md && self.metadata_root {
                            self.kind = match name.local_name.as_str() {
                                "Configuration" => Some(SourceSetKind::Configuration),
                                "ExternalDataProcessor" => Some(SourceSetKind::ExternalProcessor),
                                "ExternalReport" => Some(SourceSetKind::ExternalReport),
                                _ => None,
                            };
                        }
                    }
                    3 if self.kind.is_some() && md && name.local_name == "Properties" => {
                        self.properties += 1;
                        self.in_properties = self.properties == 1;
                    }
                    4 if self.in_properties && md => match name.local_name.as_str() {
                        "Name" => {
                            self.names += 1;
                            self.reading_name = self.names == 1;
                        }
                        "ConfigurationExtensionPurpose" => self.extension = true,
                        _ => {}
                    },
                    5 if self.reading_name => {
                        self.nested_name = true;
                        self.reading_name = false;
                    }
                    _ => {}
                }
            }
            XmlEvent::EndElement { .. } => {
                match self.depth {
                    3 => self.in_properties = false,
                    4 => self.reading_name = false,
                    _ => {}
                }
                self.depth -= 1;
            }
            XmlEvent::Characters(text) | XmlEvent::Whitespace(text) | XmlEvent::CData(text)
                if self.reading_name =>
            {
                self.name.push_str(&text)
            }
            // The configuration codec uses the first text child. External
            // owners concatenate all direct text across comments and PIs.
            XmlEvent::Comment(_) | XmlEvent::ProcessingInstruction { .. }
                if self.kind == Some(SourceSetKind::Configuration) =>
            {
                self.reading_name = false
            }
            _ => {}
        }
    }

    fn classify(self, descriptor: &Path) -> Option<(&'static str, SourceObject)> {
        let kind = self.kind?;
        let name = self.name.trim();
        if self.artifacts != 1 || name.is_empty() {
            return None;
        }
        if kind == SourceSetKind::Configuration {
            if !descriptor
                .as_os_str()
                .eq_ignore_ascii_case("Configuration.xml")
            {
                return None;
            }
            let label = if self.extension {
                "extension"
            } else {
                "configuration"
            };
            return Some((
                label,
                SourceObject {
                    kind: "Configuration".into(),
                    name: name.into(),
                },
            ));
        }
        if self.properties != 1 || self.names != 1 || self.nested_name {
            return None;
        }
        let binding = ExternalArtifactBinding::new(kind, name, descriptor).ok()?;
        let label = if kind == SourceSetKind::ExternalReport {
            "external_report"
        } else {
            "external_processor"
        };
        Some((
            label,
            SourceObject {
                kind: binding.kind().into(),
                name: binding.name().into(),
            },
        ))
    }
}

struct CheckedRead<'a, R, F> {
    reader: R,
    checkpoint: &'a F,
    failure: &'a mut Option<io::Error>,
}

impl<R: Read, F: Fn() -> io::Result<()>> Read for CheckedRead<'_, R, F> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let result = (self.checkpoint)().and_then(|()| self.reader.read(bytes));
        match result {
            Err(error) if error.kind() != io::ErrorKind::Interrupted => {
                *self.failure = Some(error);
                Err(io::Error::other("descriptor read failed"))
            }
            other => other,
        }
    }
}

impl DirectoryInventory {
    pub fn observe(
        &mut self,
        descriptor: &Path,
        mut reader: impl Read + Seek,
        checkpoint: impl Fn() -> io::Result<()>,
    ) -> io::Result<()> {
        // Match the Designer owner codec's trim_start_matches(BOM).
        loop {
            checkpoint()?;
            let start = reader.stream_position()?;
            let mut bom = [0; 3];
            match reader.read_exact(&mut bom) {
                Ok(()) if bom == [0xef, 0xbb, 0xbf] => continue,
                Err(error) if error.kind() != io::ErrorKind::UnexpectedEof => return Err(error),
                _ => reader.seek(SeekFrom::Start(start))?,
            };
            break;
        }
        let mut read_failure = None;
        let checked = CheckedRead {
            reader,
            checkpoint: &checkpoint,
            failure: &mut read_failure,
        };
        let mut config = ParserConfig::new()
            .coalesce_characters(false)
            .ignore_comments(false);
        config.allow_multiple_root_elements = false;
        config.override_encoding = Some(xml::Encoding::Utf8);
        config.ignore_invalid_encoding_declarations = true;
        config.max_data_length = usize::MAX;
        config.max_attribute_length = usize::MAX;
        config.max_name_length = usize::MAX;
        config.max_attributes = usize::MAX;
        let mut parser = config.create_reader(BufReader::new(checked));
        let mut owner = OwnerIdentity::default();
        loop {
            checkpoint()?;
            match parser.next() {
                Ok(XmlEvent::EndDocument) => break,
                Ok(XmlEvent::Doctype { .. }) | Err(_) => {
                    if let Some(error) = read_failure {
                        return Err(error);
                    }
                    self.invalid_descriptor = true;
                    return Ok(());
                }
                Ok(event) => owner.observe(event),
            }
        }
        if owner.sidecar
            && descriptor
                .as_os_str()
                .eq_ignore_ascii_case("ConfigDumpInfo.xml")
        {
            return Ok(());
        }
        if let Some((kind, object)) = owner.classify(descriptor) {
            self.kinds.insert(kind);
            self.objects.push(object);
        } else {
            self.invalid_descriptor = true;
        }
        Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn inspect(xml: &str, file: &str) -> DirectoryInspection {
        let mut inventory = DirectoryInventory::default();
        inventory
            .observe(Path::new(file), Cursor::new(xml), || Ok(()))
            .unwrap();
        inventory.finish(false)
    }

    fn owner(kind: &str, properties: &str) -> String {
        format!(
            r#"<MetaDataObject xmlns="{MD_CLASSES_NS}"><{kind}>{properties}</{kind}></MetaDataObject>"#
        )
    }

    #[test]
    fn complete_document_and_direct_owner_properties_are_required() {
        let report = owner(
            "ExternalReport",
            "<Properties><Name>Al<!--item-->pha</Name></Properties>",
        );
        let good = inspect(&report, "arbitrary.xml");
        assert_eq!(good.kind, "external_report");
        assert_eq!(good.objects[0].name, "Alpha");
        let malformed = format!("{report}<unclosed>");
        let wrong_namespace = report.replace(MD_CLASSES_NS, "urn:other");
        for bad in [
            malformed,
            wrong_namespace,
            report.replace("</MetaDataObject>", "<ExternalReport/></MetaDataObject>"),
            report.replace("</Properties>", "<Name>Beta</Name></Properties>"),
            report.replace("</ExternalReport>", "<Properties/></ExternalReport>"),
            report.replace("pha", "<Name/>pha"),
            report.replace("<Properties>", "<Properties xmlns='urn:other'>"),
            format!("<!DOCTYPE MetaDataObject>{report}"),
        ] {
            assert_eq!(inspect(&bad, "synthetic.xml").kind, "unsupported");
        }
        let config = owner("Configuration", "<Properties><Name>Base<!--boundary-->tail</Name><ConfigurationExtensionPurpose/></Properties>");
        let extension = inspect(&config, "Configuration.xml");
        assert_eq!(extension.kind, "extension");
        assert_eq!(extension.objects[0].name, "Base");
    }

    #[test]
    fn cancellation_interrupts_a_single_large_xml_event() {
        let report = owner(
            "ExternalReport",
            &format!("<Unused>{}</Unused>", "q".repeat(128 * 1024)),
        );
        let mut inventory = DirectoryInventory::default();
        let checks = std::cell::Cell::new(0);
        let error = inventory
            .observe(Path::new("owner.xml"), Cursor::new(report), || {
                checks.set(checks.get() + 1);
                if checks.get() >= 18 {
                    return Err(io::Error::other("cancelled while reading"));
                }
                Ok(())
            })
            .unwrap_err();
        assert_eq!(error.to_string(), "cancelled while reading");
    }
}
