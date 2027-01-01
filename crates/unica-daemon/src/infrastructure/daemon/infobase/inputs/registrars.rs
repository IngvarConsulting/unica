//! Проверка обязательных движений по зарегистрированным объектам выгрузки.
use super::super::super::v13_infobase_exports::{
    closed_workspace_relative_path, open_workspace_file, valid_1c_identifier,
};
use super::PushSelection;
use std::{collections::BTreeSet, io::Read, path::Path};
use unica_source_contract::SourceSetKind;
use unica_source_designer::owner::{
    parse_platform_xml_document, prove_already_read_source_set_owner, MD_CLASSES_NS,
};
use unica_work_control::cancellation::CancellationToken;

// resource-limit: push.registrar-descriptor-bytes
// class: step
// unit: bytes
// scope: request
// value: 33554432
// resource: Объём одного описания XML при проверке движений документа.
// status: unproven
// origin: #3804
// problem: Перед загрузкой в память читается описание конфигурации, регистра или документа.
// on-reach: при превышении проверка останавливает загрузку до вызова раннера
const MAX_DESCRIPTOR_BYTES: u64 = 32 * 1024 * 1024;
const READABLE: &str = "http://v8.1c.ru/8.3/xcf/readable";

fn read(root: &Path, path: &Path) -> Result<Option<Vec<u8>>, String> {
    let Some(file) = open_workspace_file(root, path).map_err(|_| unavailable())? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    file.take(MAX_DESCRIPTOR_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| unavailable())?;
    if bytes.len() as u64 > MAX_DESCRIPTOR_BYTES {
        return Err(unavailable());
    }
    Ok(Some(bytes))
}

fn unavailable() -> String {
    "cannot verify register records in the selected configuration".to_owned()
}

fn property<'a, 'b>(
    node: roxmltree::Node<'a, 'b>,
    name: &str,
) -> Result<Option<roxmltree::Node<'a, 'b>>, String> {
    let mut fields = node
        .children()
        .filter(|child| child.is_element() && child.tag_name().name() == name);
    let field = fields.next();
    if fields.next().is_some()
        || field.is_some_and(|n| n.tag_name().namespace() != Some(MD_CLASSES_NS))
    {
        return Err(unavailable());
    }
    Ok(field)
}

fn text(node: roxmltree::Node<'_, '_>) -> Option<String> {
    if node.children().any(|n| n.is_element()) {
        return None;
    }
    let value: String = node
        .children()
        .filter(|n| n.is_text())
        .filter_map(|n| n.text())
        .collect();
    Some(value.trim().to_owned())
}

fn inspect(
    root: &Path,
    directory: &Path,
    kind: &str,
    name: &str,
    visit: impl FnOnce(roxmltree::Node<'_, '_>) -> Result<(), String>,
) -> Result<(), String> {
    if !valid_1c_identifier(name) {
        return Err(unavailable());
    }
    let layout = unica_source_designer::layout::metadata_kind(kind).ok_or_else(unavailable)?;
    let path = directory.join(layout.directory).join(format!("{name}.xml"));
    let raw = read(root, &path)?.ok_or_else(unavailable)?;
    let (_, xml) = parse_platform_xml_document(&path, &raw).map_err(|_| unavailable())?;
    let root = xml.root_element();
    if !root.has_tag_name((MD_CLASSES_NS, "MetaDataObject"))
        || root.children().filter(|node| node.is_element()).count() != 1
    {
        return Err(unavailable());
    }
    let artifact = property(root, kind)?.ok_or_else(unavailable)?;
    let props = property(artifact, "Properties")?.ok_or_else(unavailable)?;
    if property(props, "Name")?.and_then(text).as_deref() != Some(name) {
        return Err(unavailable());
    }
    visit(props)
}

impl PushSelection {
    pub(in super::super) fn check_registrars(
        &self,
        root: &Path,
        cancellation: &CancellationToken,
    ) -> Result<(), String> {
        for set in self.names.iter().filter(|set| self.writes(set)) {
            let (kind, dir) = &self.bindings[set];
            let source = match kind.as_str() {
                "CONFIGURATION" => SourceSetKind::Configuration,
                "EXTENSION" => SourceSetKind::Extension,
                _ => continue,
            };
            let directory = if dir.is_empty() || dir == "." {
                std::path::PathBuf::new()
            } else {
                closed_workspace_relative_path(dir).map_err(|_| unavailable())?
            };
            let path = directory.join("Configuration.xml");
            // При отсутствии описания набора саму возможность загрузки проверяет раннер.
            let Some(raw) = read(root, &path)? else {
                continue;
            };
            if !raw.windows(b"Register".len()).any(|w| w == b"Register") {
                continue;
            }
            let owner = prove_already_read_source_set_owner(&path, &raw, source)
                .map_err(|_| unavailable())?;
            let extension =
                source == SourceSetKind::Extension || owner.is_configuration_extension();
            let mut missing = BTreeSet::new();
            for (kind, name) in owner.registrations() {
                if cancellation.is_cancelled() {
                    return Err(unavailable());
                }
                if !matches!(
                    kind,
                    "AccumulationRegister"
                        | "AccountingRegister"
                        | "CalculationRegister"
                        | "InformationRegister"
                ) {
                    continue;
                }
                if kind != "InformationRegister" && !extension {
                    missing.insert(format!("{kind}.{name}"));
                    continue;
                }
                inspect(root, &directory, kind, name, |props| {
                    if extension
                        && property(props, "ObjectBelonging")?
                            .and_then(text)
                            .as_deref()
                            == Some("Adopted")
                    {
                        return Ok(());
                    }
                    if kind == "InformationRegister" {
                        match property(props, "WriteMode")?.and_then(text).as_deref() {
                            Some("RecorderSubordinate") => {}
                            Some("Independent") => return Ok(()),
                            _ => return Err(unavailable()),
                        }
                    }
                    missing.insert(format!("{kind}.{name}"));
                    Ok(())
                })?;
            }
            for (kind, name) in owner.registrations() {
                if missing.is_empty() {
                    break;
                }
                if cancellation.is_cancelled() {
                    return Err(unavailable());
                }
                if kind != "Document" {
                    continue;
                }
                inspect(root, &directory, kind, name, |props| {
                    if let Some(records) = property(props, "RegisterRecords")? {
                        for item in records
                            .children()
                            .filter(|i| i.has_tag_name((READABLE, "Item")))
                        {
                            if let Some(reference) = text(item) {
                                missing.remove(&reference);
                            }
                        }
                    }
                    Ok(())
                })?;
            }
            if let Some(reference) = missing.first() {
                return Err(format!("assign a registrar for {set}:{reference} via Document registerRecords before push"));
            }
        }
        Ok(())
    }
}
