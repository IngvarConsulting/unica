//! A document snapshot has two distinct inputs for the extension: the
//! saved image retained by Apply and the text displayed in the editor.
use super::*;
use unica_bsl::change_control;

pub struct Document {
    pub rev: String,
    pub props: Value,
    pub items: Vec<Value>,
    pub binding: Option<Binding>,
    selected: Option<Comparison>,
    text: String,
}

impl Document {
    pub fn method(self, edit: Option<&Value>) -> Result<Value, ViewError> {
        let comparison = self
            .selected
            .ok_or_else(|| invalid("controlled method is unavailable"))?;
        let Some(edit) = edit else {
            return Ok(comparison.props);
        };
        if edit.as_object().is_none_or(|m| m.len() != 2) || !edit["ifControlRev"].is_string() {
            return Err(invalid("edit needs ifControlRev and text"));
        }
        let input = edit["text"]
            .as_str()
            .ok_or_else(|| invalid("edit needs clean text"))?;
        if edit["ifControlRev"] != self.rev {
            return Err(ViewError::new(
                RefusalCode::StaleRevision,
                "the document changed",
            ));
        }
        comparison.edit(&self.text, input).map_err(invalid)
    }
}

struct Image {
    at: QualifiedAddress,
    rev: String,
    text: String,
}

fn image(
    source: &Source<'_, '_>,
    at: &QualifiedAddress,
    draft: Option<Draft<'_>>,
    ev: &mut Evidence,
) -> Result<Image, ViewError> {
    let reader = source.reader;
    let snapshot = reader.snapshot(at)?;
    let cap = reader
        .profile
        .module_capability(at)
        .ok_or_else(|| invalid("expected module"))?;
    if module_prefix(at, reader.profile, cap)?.0 != *at {
        return Err(invalid("expected a complete module address"));
    }
    reader.verify_module_owner(at, cap, &snapshot)?;
    let address = module_source_address(at, cap)?;
    let saved = reader
        .read
        .module_source(&address)?
        .ok_or_else(|| invalid("missing module source"))?;
    let saved_rev = module_text_revision(saved.as_bytes());
    if draft.as_ref().is_some_and(|d| d.if_rev != saved_rev) {
        return Err(ViewError::new(
            RefusalCode::StaleRevision,
            "the saved Body changed",
        ));
    }
    let text = draft
        .as_ref()
        .map_or_else(|| saved.to_string(), |d| d.text.to_owned());
    let rev = module_text_revision(text.as_bytes());
    ev.observe(at.to_string());
    ev.observe(&saved_rev);
    ev.observe(&rev);
    if source.kind() == SourceSetKind::Configuration {
        ev.observe([draft.is_some() as u8]);
    }
    let path = unica_source_designer::module_layout::module_relative(&address, source.kind())
        .map_err(|_| invalid("missing module layout"))?;
    ev.inputs
        .as_mut()
        .unwrap()
        .modules
        .insert(at.to_string(), (path, saved.to_string()));
    Ok(Image {
        at: at.clone(),
        text,
        rev,
    })
}

fn project(source: &Source<'_, '_>, image: &Image) -> Result<Module, ViewError> {
    let reader = source.reader;
    let cap = reader
        .profile
        .module_capability(&image.at)
        .ok_or_else(|| invalid("expected module"))?;
    let snapshot = reader.snapshot(&image.at)?;
    let projection =
        reader.project_module_text(&image.at, cap, &snapshot, Some(&image.text), |_| {
            invalid("cannot project the controlled module")
        })?;
    Ok(Module {
        at: image.at.clone(),
        rev: image.rev.clone(),
        projection,
    })
}

fn problem(at: Option<&str>, range: Value, code: &str, message: &str) -> Value {
    json!({"kind":"problem","sourceAt":at,"range":range,"code":code,"message":message})
}

fn origin() -> Value {
    json!({"start":{"line":0,"character":0},"end":{"line":0,"character":0}})
}

pub fn document(
    at: &QualifiedAddress,
    selected: Option<&str>,
    mut drafts: BTreeMap<String, Draft<'_>>,
    readers: &[LogicalViewReadAuthority<'_>],
    map: &ProjectSourceMap,
) -> Result<Document, ViewError> {
    let (bases, _) = parents(map, at.source_set());
    let mut ev = Evidence {
        digest: Sha256::new(),
        complete: true,
        items: BTreeMap::new(),
        inputs: Some(Inputs::default()),
        drafts: BTreeMap::new(),
    };
    ev.observe(b"ChangeControl.document");
    if let Some(stamp) = map.declaration_revision {
        ev.observe(stamp);
    }
    let mut sources = BTreeMap::new();
    let parent = match bases.as_slice() {
        [base] => Some(*base),
        _ => None,
    };
    for set in std::iter::once(at.source_set()).chain(parent) {
        let reader = readers
            .iter()
            .find(|r| r.read.source_set() == set)
            .ok_or_else(|| invalid("missing control source"))?;
        sources.insert(set, read_source(reader, &mut ev)?);
    }
    let ext = &sources[at.source_set()];
    if ext.kind() != SourceSetKind::Extension {
        return Err(invalid("expected an extension module"));
    }
    let source = image(ext, at, drafts.remove(&at.to_string()), &mut ev)?;
    let mut targets = Vec::new();
    visit_counterparts(&sources, map, ext, at, &mut ev, |_, other, _| {
        targets.push(other)
    })?;
    let base = match targets.as_slice() {
        [addr] if ev.complete => Some(image(
            &sources[addr.source_set()],
            addr,
            drafts.remove(&addr.to_string()),
            &mut ev,
        )?),
        _ => None,
    };
    if !drafts.is_empty() {
        return Err(invalid("draft outside this control binding"));
    }
    let mut items = change_control::problems(&source.text);
    let mut comparison = None;
    if items.is_empty() {
        let current = project(ext, &source)?;
        let target = match &base {
            Some(b) if change_control::problems(&b.text).is_empty() => {
                Some(project(&sources[b.at.source_set()], b)?)
            }
            _ => None,
        };
        // A removed or redirected hook no longer occurs in the effective
        // source. Prove its earlier endpoint against the original pair too.
        if let Some(b) = &base {
            let saved = &ev.inputs.as_ref().unwrap().modules;
            let old_ext = &saved[&at.to_string()].1;
            let old_base = &saved[&b.at.to_string()].1;
            if old_ext != &source.text {
                if change_control::problems(old_ext)
                    .iter()
                    .any(|issue| issue["code"] == "binding")
                {
                    items.push(problem(
                        None,
                        origin(),
                        "binding",
                        "В сохранённом модуле у одного метода несколько аннотаций расширения",
                    ));
                }
                let original = |at: &QualifiedAddress, text: &String| Image {
                    at: at.clone(),
                    rev: module_text_revision(text.as_bytes()),
                    text: text.clone(),
                };
                let prior = project(ext, &original(at, old_ext))?;
                let previous_base =
                    project(&sources[b.at.source_set()], &original(&b.at, old_base))?;
                for m in prior.projection.methods() {
                    let Some(hook) = &m.extension else { continue };
                    if json!(hook.kind) != "changeAndValidate" {
                        continue;
                    }
                    let previous = hook
                        .argument_bytes
                        .clone()
                        .and_then(|r| argument(old_ext, r))
                        .and_then(|(name, _)| previous_base.unique(name));
                    if previous.is_none() || prior.unique(&m.name).is_none() {
                        let location = current
                            .unique(&m.name)
                            .and_then(|m| current.point(m))
                            .map(|p| p["range"].clone())
                            .unwrap_or_else(origin);
                        items.push(problem(
                            None,
                            location,
                            "binding",
                            "Не удалось однозначно определить прежний метод основы",
                        ));
                    }
                }
            }
        }
        for m in current.projection.methods() {
            ext.reader.read_checkpoint()?;
            let Some(hook) = &m.extension else { continue };
            if json!(hook.kind) != "changeAndValidate" {
                continue;
            }
            let range = current
                .point(m)
                .map(|p| p["range"].clone())
                .unwrap_or_else(origin);
            let unique = current.unique(&m.name).is_some();
            let key = unique.then_some(m.at.as_str());
            let Some((target, method)) = target
                .as_ref()
                .and_then(|b| {
                    let (name, _) = argument(&source.text, hook.argument_bytes.clone()?)?;
                    Some((b, b.unique(name)?))
                })
                .filter(|_| unique)
            else {
                items.push(problem(
                    key,
                    range,
                    "binding",
                    "Не удалось однозначно определить контролируемый метод",
                ));
                continue;
            };
            match change_control::compare(
                &source.text,
                &m.name,
                target.projection.source_text(),
                &method.name,
            ) {
                Ok(mut view) => {
                    view.props["sourceAt"] = json!(m.at);
                    view.props["sourceRev"] = json!(current.rev);
                    view.props["targetAt"] = json!(method.at);
                    view.props["targetRev"] = json!(target.rev);
                    items.push(json!({"kind":"method","sourceAt":m.at,"targetAt":method.at,"bodyRange":view.props["bodyRange"]}));
                    items.extend(view.differences(&m.at));
                    if selected == Some(m.at.as_str()) {
                        comparison = Some(view);
                    }
                }
                Err(msg) => {
                    let (code, description) = match msg {
                        "incompatible method signature" => (
                            "signature",
                            "Сигнатура метода расширения отличается от сигнатуры метода основы",
                        ),
                        "invalid controlled BSL source" => (
                            "syntax",
                            "Ошибка в контролируемом или исполняемом тексте метода",
                        ),
                        "unclosed control directive" | "unpaired or nested control directives" => (
                            "markup",
                            "Проверьте пары директив вставки и удаления в границах метода",
                        ),
                        "nested control in base" => {
                            ("markup", "В методе основы обнаружены директивы контроля")
                        }
                        _ => (
                            "markup",
                            "Не удалось определить границы контролируемого тела метода",
                        ),
                    };
                    items.push(problem(key, range, code, description));
                }
            }
        }
        if target.is_none() && items.is_empty() {
            items.push(problem(
                None,
                origin(),
                "binding",
                "Не удалось прочитать модуль основы",
            ));
        }
    }
    ev.complete = base.is_some() && !items.iter().any(|i| i["kind"] == "problem");
    let props = json!({"sourceRev":source.rev,"targetModuleAt":base.as_ref().map(|b|b.at.to_string()),
        "targetRev":base.as_ref().map(|b|&b.rev),"complete":ev.complete});
    let binding = base.map(|b| Binding {
        source: at.clone(),
        target: b.at,
        inputs: ev.inputs.take().unwrap(),
    });
    ev.observe(props.to_string());
    let rev = ev.finish().revision;
    Ok(Document {
        rev,
        props,
        items,
        binding,
        selected: comparison,
        text: source.text,
    })
}
