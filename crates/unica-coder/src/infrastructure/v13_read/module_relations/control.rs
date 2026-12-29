//! Reuse the Relations proof. Every file contributing to that proof is
//! checked against a retained input before the extension can be published.
use super::*;
use std::path::{Path, PathBuf};
use unica_bsl::change_control::{Comparison, Prepared};
use unica_source_contract::proposal::{ApplyPlanError, ApplyPlanErrorKind};
use unica_workspace::{actor::ApplyAdmission, apply::ApplyStagedState};

#[derive(Default)]
pub(super) struct Inputs {
    descriptors: BTreeMap<(String, PathBuf), [u8; 32]>,
    pub(super) modules: BTreeMap<String, (PathBuf, String)>,
}
impl Inputs {
    pub(super) fn descriptor(
        &mut self,
        set: &Source<'_, '_>,
        at: &MetadataAddress,
        bytes: &[u8],
    ) -> Option<()> {
        let relative =
            unica_source_designer::layout::metadata_descriptor_relative(at, set.kind()).ok()?;
        self.descriptors.insert(
            (set.name().to_owned(), relative),
            Sha256::digest(bytes).into(),
        );
        Some(())
    }
}

fn read_source<'s, 'a>(
    reader: &'s LogicalViewReadAuthority<'a>,
    ev: &mut Evidence,
) -> Result<Source<'s, 'a>, ViewError> {
    use crate::infrastructure::v13_large_configuration::configuration_registration_kind;
    use unica_source_designer::owner::prove_already_read_source_set_owner;
    let path = Path::new("Configuration.xml");
    let bytes = reader.read.read_relative_whole(path)?;
    let kind = reader.read.source_set_kind();
    let owner = prove_already_read_source_set_owner(path, &bytes, kind)
        .map_err(|_| invalid("invalid configuration owner"))?;
    ev.observe(reader.read.source_set());
    ev.observe(&bytes);
    ev.inputs
        .as_mut()
        .expect("control evidence")
        .descriptors
        .insert(
            (reader.read.source_set().to_owned(), path.to_owned()),
            Sha256::digest(&bytes).into(),
        );
    let mut objects = BTreeMap::<String, Vec<String>>::new();
    for (tag, name) in owner.registrations() {
        if let Some(node) = configuration_registration_kind(tag) {
            objects
                .entry(node.as_str().to_owned())
                .or_default()
                .push(name.to_owned());
        }
    }
    for names in objects.values_mut() {
        names.sort();
    }
    Ok(Source {
        reader,
        objects,
        by_name: kind == SourceSetKind::Extension && metadata_read_codec().maps_by_name(&bytes),
    })
}

mod document;
pub use document::{document, Document};

pub struct Control {
    pub rev: String,
    comparison: Comparison,
    pub binding: Binding,
}

pub struct Binding {
    inputs: Inputs,
    source: QualifiedAddress,
    target: QualifiedAddress,
}

pub fn read(
    method: &QualifiedAddress,
    readers: &[LogicalViewReadAuthority<'_>],
    map: &ProjectSourceMap,
) -> Result<Control, ViewError> {
    let last = method
        .segments()
        .last()
        .filter(|s| s.kind() == NodeKind::Method)
        .and_then(|s| s.name())
        .ok_or_else(|| invalid("ChangeControl requires an extension method"))?;
    let (parents, _) = parents(map, method.source_set());
    let [parent] = parents.as_slice() else {
        return Err(invalid("expected exactly one configuration parent"));
    };
    let mut ev = Evidence {
        digest: Sha256::new(),
        complete: true,
        items: BTreeMap::new(),
        inputs: Some(Inputs::default()),
        drafts: BTreeMap::new(),
    };
    ev.observe(method.to_string());
    if let Some(stamp) = map.declaration_revision {
        ev.observe(stamp);
    }
    let mut sources = BTreeMap::new();
    for set in [method.source_set(), *parent] {
        let r = readers
            .iter()
            .find(|r| r.read.source_set() == set)
            .ok_or_else(|| invalid("missing change control source"))?;
        sources.insert(set, read_source(r, &mut ev)?);
    }
    let ext = &sources[method.source_set()];
    if method.segments().len() < 2 || ext.kind() != SourceSetKind::Extension {
        return Err(invalid("expected extension method"));
    }
    let source = method.prefix(method.segments().len() - 1);
    let module = ext.module(&source, &mut ev)?;
    let selected = method.to_string();
    find_hooks(&sources, map, ext, &module, Some(&selected), &mut ev)?;
    let inputs = ev.inputs.take().expect("control evidence");
    let proof = ev.finish();
    let [edge] = proof.items.as_slice() else {
        return Err(invalid("controlled method has no unique binding"));
    };
    if !proof.complete
        || edge["kind"] != "changeAndValidate"
        || edge["declaration"]["at"] != selected
    {
        return Err(invalid("expected a verified ChangeAndValidate method"));
    }
    let target_at = edge["target"]["at"]
        .as_str()
        .ok_or_else(|| invalid("missing target"))?;
    let target_method =
        QualifiedAddress::parse(target_at).map_err(|_| invalid("invalid target"))?;
    let target = target_method.prefix(target_method.segments().len() - 1);
    let name = target_method
        .segments()
        .last()
        .and_then(|s| s.name())
        .ok_or_else(|| invalid("missing target name"))?;
    let base = &inputs.modules[&target.to_string()].1;
    let mut comparison =
        unica_bsl::change_control::compare(module.projection.source_text(), last, base, name)
            .map_err(invalid)?;
    comparison.props["sourceAt"] = json!(selected);
    comparison.props["sourceRev"] = edge["declaration"]["rev"].clone();
    comparison.props["targetAt"] = json!(target_at);
    comparison.props["targetRev"] = edge["target"]["rev"].clone();
    Ok(Control {
        rev: proof.revision,
        comparison,
        binding: Binding {
            inputs,
            source,
            target,
        },
    })
}

fn stale() -> ApplyPlanError {
    ApplyPlanError::new(
        ApplyPlanErrorKind::Conflict,
        "control inputs changed; read ChangeControl again",
    )
    .at_path("ops[0].args.control")
}

impl Control {
    pub fn props(&self) -> &Value {
        &self.comparison.props
    }
    pub fn prepare(
        &self,
        args: &serde_json::Map<String, Value>,
    ) -> Result<Prepared, ApplyPlanError> {
        let props = self.props();
        let control = &args["control"];
        if args.get("ifRev") != Some(&props["sourceRev"]) {
            return Err(ApplyPlanError::new(
                ApplyPlanErrorKind::Conflict,
                "the extension text changed",
            )
            .at_path("ops[0].args.ifRev"));
        }
        if control["from"] != props["targetAt"]
            || control["ifBaseRev"] != props["targetRev"]
            || control["ifControlRev"] != self.rev
        {
            return Err(stale());
        }
        let text = args
            .get("text")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid_args("expected the clean method text"))?;
        self.comparison.prepare(
            &self.binding.inputs.modules[&self.binding.source.to_string()].1,
            text,
            control["resolve"] == true,
        )
    }
}

impl Binding {
    pub fn module(&self) -> &QualifiedAddress {
        &self.source
    }
    pub fn retain(
        &self,
        admission: &ApplyAdmission,
        staged: &mut ApplyStagedState,
        prepared: &Prepared,
    ) -> Result<(), ApplyPlanError> {
        let mut original = |set: &str, path: &Path| -> Result<Vec<u8>, ApplyPlanError> {
            if set == self.source.source_set() {
                staged
                    .read(path)
                    .map_err(|error| ApplyPlanError::staging(error, "ops[0].args.control"))?;
                staged
                    .original_image(path)
                    .map(|bytes| bytes.to_vec())
                    .ok_or_else(stale)
            } else {
                admission.read_apply_dependency(set, path)
            }
        };
        for ((set, path), expected) in &self.inputs.descriptors {
            if <[u8; 32]>::from(Sha256::digest(original(set, path)?)) != *expected {
                return Err(stale());
            }
        }
        for module in [&self.source, &self.target] {
            let (path, text) = &self.inputs.modules[&module.to_string()];
            if module_text_revision(&original(module.source_set(), path)?)
                != module_text_revision(text.as_bytes())
            {
                return Err(stale());
            }
        }
        let path = &self.inputs.modules[&self.source.to_string()].0;
        // A UUID can establish the link without ObjectBelonging. Do not
        // assume that an unmarked module has its property connected.
        let identity = unica_source_designer::module_layout::platform_xml_module_identity(path)
            .map_err(|_| stale())?;
        let descriptor = identity.descriptors.last().ok_or_else(stale)?;
        let xml = staged
            .read(descriptor)
            .map_err(|error| ApplyPlanError::staging(error, "ops[0].args.control"))?
            .ok_or_else(stale)?;
        let property = if identity.role
            == unica_source_designer::module_layout::PlatformXmlModuleRole::FormModule
        {
            "Form"
        } else {
            identity.role.as_str()
        };
        if !metadata_read_codec().is_extended(&xml, property) {
            return Err(ApplyPlanError::new(
                ApplyPlanErrorKind::InvalidSource,
                "the controlled module has no verified Extended property state",
            )
            .at_path("ops[0].args.control"));
        }
        let actual = staged
            .read(path)
            .map_err(|error| ApplyPlanError::staging(error, "ops[0].args.text"))?
            .ok_or_else(stale)?;
        if module_text_revision(&actual) != module_text_revision(prepared.module.as_bytes()) {
            return Err(stale());
        }
        Ok(())
    }
}
fn invalid_args(message: &str) -> ApplyPlanError {
    ApplyPlanError::new(ApplyPlanErrorKind::BadValue, message.to_string())
        .at_path("ops[0].args.text")
}

/// Resolve the actor dependency from the same project map used for reading.
pub fn parent_set<'a>(map: &'a ProjectSourceMap, extension: &str) -> Option<&'a str> {
    match parents(map, extension).0.as_slice() {
        [name] => Some(*name),
        _ => None,
    }
}
