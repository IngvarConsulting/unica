//! Expression types at a position in the current editor buffer.
use super::*;
use completion_metadata::TypedReceiver;
use unica_bsl_parser::{ExpressionFact, ExpressionValue, LiteralKind};

#[derive(Default)]
pub(super) struct Types<'a> {
    values: BTreeMap<String, Value<'a>>,
    unknown: bool,
}

enum Value<'a> {
    Platform(TypedReceiver<'a>),
    Xdto(XdtoType),
    Named,
}

impl Value<'_> {
    fn items(
        self,
        parsed: &ParsedModule<'_>,
        offset: usize,
        sources: &dyn CompletionSources,
        items: &mut Items,
    ) {
        match self {
            Self::Platform(receiver) => receiver.items(parsed, offset, sources, items),
            Self::Xdto(ty) => completion_xdto::items(&ty, sources, items),
            Self::Named => {}
        }
    }
}

fn builtin_indexed_collection(name: &str) -> bool {
    [
        ("Array", "Массив"),
        ("FixedArray", "ФиксированныйМассив"),
        ("Map", "Соответствие"),
        ("FixedMap", "ФиксированноеСоответствие"),
        ("ValueList", "СписокЗначений"),
        ("ValueTable", "ТаблицаЗначений"),
        ("ValueTreeRowCollection", "КоллекцияСтрокДереваЗначений"),
    ]
    .iter()
    .any(|(en, ru)| {
        unica_bsl_parser::symbols::same_name(name, en)
            || unica_bsl_parser::symbols::same_name(name, ru)
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ParameterMatch {
    Exact,
    Compatible,
    Unknown,
    Incompatible,
}

impl<'a> Types<'a> {
    pub(super) fn match_parameter(&self, expected: &[String]) -> ParameterMatch {
        use ParameterMatch::*;
        if self.unknown || self.values.is_empty() || expected.is_empty() {
            return Unknown;
        }
        let mut exact = 0;
        let mut compatible = 0;
        for (name, value) in &self.values {
            let english = match value {
                Value::Platform(receiver) => Some(receiver.localized_type_name(true)),
                _ => None,
            };
            let aliases = std::iter::once(name.as_str()).chain(english.as_deref());
            let matches = |formal: &str| {
                aliases
                    .clone()
                    .any(|name| same_parameter_type(name, formal))
            };
            if expected.iter().any(|formal| matches(formal)) {
                exact += 1;
            } else if expected.iter().any(|formal| {
                aliases
                    .clone()
                    .any(|name| accepts_parameter_type(name, formal))
            }) {
                compatible += 1;
            }
        }
        let count = self.values.len();
        if exact == count {
            Exact
        } else if exact + compatible == count {
            Compatible
        } else if exact + compatible == 0 {
            Incompatible
        } else {
            Unknown
        }
    }

    pub(super) fn has_members(&self) -> bool {
        self.values
            .values()
            .any(|value| !matches!(value, Value::Named))
    }

    pub(super) fn supports_index(&self) -> bool {
        !self.unknown
            && !self.values.is_empty()
            && self.values.iter().all(|(name, receiver)| match receiver {
                Value::Platform(receiver) => builtin_indexed_collection(&receiver.ty.en),
                Value::Named => builtin_indexed_collection(name),
                Value::Xdto(_) => false,
            })
    }

    pub(super) fn supports_iteration(&self) -> bool {
        let builtin = |name: &str| {
            builtin_indexed_collection(name)
                || [
                    "Structure",
                    "Структура",
                    "FixedStructure",
                    "ФиксированнаяСтруктура",
                ]
                .iter()
                .any(|ty| unica_bsl_parser::symbols::same_name(name, ty))
        };
        !self.unknown
            && !self.values.is_empty()
            && self.values.iter().all(|(name, value)| match value {
                Value::Platform(receiver) => {
                    !receiver.ty.collection_element.is_empty()
                        || builtin(&receiver.ty.en)
                        || builtin(&receiver.ty.ru)
                }
                Value::Named => {
                    unica_bsl_types::doc_comment::strip_array(name).is_some() || builtin(name)
                }
                Value::Xdto(_) => false,
            })
    }

    fn unknown() -> Self {
        Self {
            unknown: true,
            ..Self::default()
        }
    }

    fn receiver(receiver: TypedReceiver<'a>) -> Self {
        Self {
            values: BTreeMap::from([(receiver.type_name(), Value::Platform(receiver))]),
            unknown: false,
        }
    }

    fn xdto(ty: XdtoType) -> Self {
        let label = format!("{{{}}}{}", ty.key.namespace, ty.key.local);
        Self {
            values: BTreeMap::from([(label, Value::Xdto(ty))]),
            unknown: false,
        }
    }

    fn named(name: &str, sources: &'a dyn CompletionSources) -> Self {
        if let Some(lookup) = completion_xdto::documented_type(name) {
            return sources
                .xdto_type(lookup)
                .map_or_else(Self::unknown, Self::xdto);
        }
        match sources
            .platform_catalog()
            .and_then(|catalog| catalog.type_by_name(name))
        {
            Some(ty) => Self::receiver(TypedReceiver { ty, owner: None }),
            None => Self {
                values: BTreeMap::from([(name.to_owned(), Value::Named)]),
                unknown: false,
            },
        }
    }

    fn extend(&mut self, other: Self) {
        self.values.extend(other.values);
        self.unknown |= other.unknown;
    }

    pub(super) fn label(&self, language: Option<ScriptVariant>) -> Option<String> {
        if self.values.is_empty() {
            return None;
        }
        let mut names: Vec<_> = self
            .values
            .keys()
            .map(|name| display_type_text(name, language))
            .collect();
        if self.unknown {
            names.push(
                if language == Some(ScriptVariant::English) {
                    "unknown type"
                } else {
                    "тип неизвестен"
                }
                .into(),
            );
        }
        Some(names.join(" | "))
    }

    pub(super) fn items(
        self,
        parsed: &ParsedModule<'_>,
        offset: usize,
        sources: &dyn CompletionSources,
        items: &mut Items,
    ) {
        let count = self.values.len();
        if count == 1 && !self.unknown {
            if let Some(receiver) = self.values.into_values().next() {
                receiver.items(parsed, offset, sources, items);
            }
            return;
        }
        let mut candidates: BTreeMap<String, (CompletionItem, Vec<String>)> = BTreeMap::new();
        for (name, receiver) in self.values {
            let mut members = Items {
                exact_name: items.exact_name.clone(),
                platform_site: items.platform_site,
                ..Items::default()
            };
            receiver.items(parsed, offset, sources, &mut members);
            for item in members.items {
                candidates
                    .entry(item.label.to_lowercase())
                    .or_insert_with(|| (item, Vec::new()))
                    .1
                    .push(name.clone());
            }
        }
        for (_, (mut item, owners)) in candidates {
            if owners.len() < count || self.unknown {
                item.rank = 8;
                let owners = owners.join(" | ");
                item.detail = Some(match item.detail {
                    Some(detail) => format!("{detail} · {owners}"),
                    None => owners,
                });
            }
            items.add(item);
        }
    }
}

fn same_parameter_type(left: &str, right: &str) -> bool {
    let russian = Some(ScriptVariant::Russian);
    unica_bsl_parser::symbols::same_name(
        &display_type_text(left, russian),
        &display_type_text(right, russian),
    )
}

pub(super) fn any_parameter_type(name: &str) -> bool {
    matches!(name.to_lowercase().as_str(), "произвольный" | "arbitrary")
}

fn accepts_parameter_type(actual: &str, expected: &str) -> bool {
    use unica_bsl_types::doc_comment::strip_array;
    let same = unica_bsl_parser::symbols::same_name;
    if any_parameter_type(expected) {
        return true;
    }
    let array = |name| same(name, "Массив") || same(name, "Array");
    match (strip_array(actual), strip_array(expected)) {
        (Some(actual), Some(expected)) => return same_parameter_type(actual, expected),
        (Some(_), None) if array(expected) => return true,
        (None, Some(_)) if array(actual) => return true,
        _ => {}
    }
    actual.split_once('.').is_some_and(|(family, _)| {
        same(family, expected)
            || ((same(expected, "ЛюбаяСсылка") || same(expected, "AnyRef")) && {
                let family = family.to_lowercase();
                family.ends_with("ссылка") || family.ends_with("ref")
            })
    })
}

struct Inference<'m, 'text, 'a> {
    parsed: &'m ParsedModule<'text>,
    sources: &'a dyn CompletionSources,
}

impl<'a> Inference<'_, '_, 'a> {
    fn facts(&self, facts: Vec<Option<ExpressionFact>>, depth: usize) -> Types<'a> {
        let mut result = Types::default();
        for fact in facts {
            result.extend(fact.map_or_else(Types::unknown, |fact| self.expression(fact, depth)));
        }
        result
    }

    fn expression(&self, fact: ExpressionFact, depth: usize) -> Types<'a> {
        if depth == 0 || self.sources.cancelled() {
            return Types::unknown();
        }
        match fact.value {
            ExpressionValue::Literal(kind) => Types::named(
                match kind {
                    LiteralKind::Number => "Число",
                    LiteralKind::String => "Строка",
                    LiteralKind::Boolean => "Булево",
                    LiteralKind::Date => "Дата",
                },
                self.sources,
            ),
            ExpressionValue::Undefined => Types::named("Неопределено", self.sources),
            ExpressionValue::Null => Types::named("Null", self.sources),
            ExpressionValue::Constructor(name) => Types::named(&name, self.sources),
            ExpressionValue::Receiver(chain) => self.chain(fact.offset, &chain, depth),
            ExpressionValue::Alternatives(facts) => {
                self.facts(facts.into_iter().map(Some).collect(), depth - 1)
            }
            ExpressionValue::Unknown => Types::unknown(),
        }
    }

    fn function(&self, method: &EditorSymbol, depth: usize) -> Types<'a> {
        if let Some(types) = completion_records::return_types(self.parsed, method, self.sources) {
            return self.names(&types);
        }
        self.facts(self.parsed.return_values(method), depth)
    }

    fn global_primitive_result(&self, name: &str) -> Option<Types<'a>> {
        let catalog = self.sources.platform_catalog()?;
        let global = catalog.type_by_id("objects/Global context")?;
        let mut variants = global.method(name)?.variants.iter();
        let returns = &variants.next()?.returns;
        let [result] = returns.as_slice() else {
            return None;
        };
        let TypeName::Primitive(primitive) = &result.ty else {
            return None;
        };
        if !variants.all(|variant| &variant.returns == returns)
            || completion_metadata::current_module_type(self.sources)
                .is_some_and(|(ty, _)| ty.method(name).is_some())
        {
            return None;
        }
        let name = display_type_text(primitive, Some(ScriptVariant::Russian));
        Some(Types::named(&name, self.sources))
    }

    fn names(&self, names: &[String]) -> Types<'a> {
        let mut result = Types::default();
        for name in names {
            result.extend(Types::named(name, self.sources));
        }
        result
    }

    fn elements(&self, collection: ExpressionFact, depth: usize) -> Types<'a> {
        let mut result = Types::default();
        let collections = self.expression(collection, depth);
        result.unknown = collections.unknown;
        for receiver in collections.values.into_values() {
            let Value::Platform(receiver) = receiver else {
                result.unknown = true;
                continue;
            };
            result.unknown |= receiver.ty.collection_element.is_empty();
            for element in &receiver.ty.collection_element {
                match &element.ty {
                    TypeName::Context(id) => {
                        if let Some(ty) = self
                            .sources
                            .platform_catalog()
                            .and_then(|catalog| catalog.type_by_id(id))
                        {
                            result.extend(Types::receiver(TypedReceiver { ty, owner: None }));
                        } else {
                            result.unknown = true;
                        }
                    }
                    TypeName::Primitive(name) => result.extend(Types::named(name, self.sources)),
                    _ => result.unknown = true,
                }
            }
        }
        result
    }
    fn chain(&self, offset: usize, chain: &[ReceiverSegment], depth: usize) -> Types<'a> {
        if depth == 0 || self.sources.cancelled() {
            return Types::unknown();
        }
        let Some((root, tail)) = chain.split_first() else {
            return Types::unknown();
        };
        if let Some(key) = completion_xdto::created_type(self.parsed, offset, chain, depth) {
            let Some(ty) = self.sources.xdto_type(XdtoTypeLookup::Expanded(&key)) else {
                return Types::unknown();
            };
            return self.follow(Types::xdto(ty), chain[1].indices.len(), &chain[2..]);
        }
        let base = if root.call {
            match find_method(&self.parsed.editor_symbols(), &root.name, false) {
                Some(method) if method.kind == EditorSymbolKind::Function => {
                    Some(self.function(&method, depth - 1))
                }
                Some(_) => None,
                None => self.global_primitive_result(&root.name),
            }
        } else {
            let values = self.parsed.reaching_values(offset, &root.name);
            let collection = self.parsed.loop_value(offset, &root.name);
            let parameter =
                completion_records::parameter_types(self.parsed, offset, &root.name, self.sources);
            if values.iter().any(Option::is_some) || collection.is_some() || parameter.is_some() {
                let mut types = Types::default();
                let mut incoming = false;
                for value in values {
                    if let Some(value) = value
                        .filter(|fact| collection.as_ref().is_none_or(|c| fact.offset > c.offset))
                    {
                        types.extend(self.expression(value, depth - 1));
                    } else {
                        incoming = true;
                    }
                }
                if incoming {
                    types.extend(match (collection, parameter) {
                        (Some(collection), _) => self.elements(collection, depth - 1),
                        (_, Some(types)) => self.names(&types),
                        _ => Types::unknown(),
                    });
                }
                Some(types)
            } else {
                None
            }
        };
        let mut result = Types::default();
        if let Some(base) = base {
            result = self.follow(base, root.indices.len(), tail);
        } else if let Some(receiver) = typed_chain(self.parsed, offset, chain, self.sources, depth)
        {
            return Types::receiver(receiver);
        } else if let Some(name) = documented_call_type(self.parsed, offset, chain, self.sources) {
            return Types::named(&name, self.sources);
        }
        if result.values.is_empty() {
            result.unknown = true;
            if let Some((types, unknown)) =
                completion_records::field_types(self.parsed, offset, chain, self.sources)
            {
                let mut result = self.names(&types);
                result.unknown = unknown;
                return result;
            }
        }
        result
    }

    fn follow(&self, base: Types<'a>, indices: usize, tail: &[ReceiverSegment]) -> Types<'a> {
        if tail.is_empty() && indices == 0 {
            return base;
        }
        let mut result = Types {
            unknown: base.unknown,
            ..Types::default()
        };
        for member in base.values.into_values() {
            let resolved = match member {
                Value::Platform(receiver) => self.sources.platform_catalog().and_then(|catalog| {
                    let mut receiver = receiver.indexed(catalog, indices)?;
                    let mut optional = false;
                    let mut unknown = false;
                    for part in tail {
                        unknown |= optional;
                        (receiver, optional) =
                            receiver.follow_result(catalog, &part.name, part.call, self.sources)?;
                        if !part.indices.is_empty() {
                            receiver = receiver.indexed(catalog, part.indices.len())?;
                            unknown |= optional;
                            optional = false;
                        }
                    }
                    let mut types = Types::receiver(receiver);
                    if optional {
                        types.extend(Types::named("Неопределено", self.sources));
                    }
                    types.unknown = unknown;
                    Some(types)
                }),
                Value::Xdto(ty) if indices == 0 => {
                    completion_xdto::follow(ty, tail, self.sources).map(Types::xdto)
                }
                _ => None,
            };
            result.extend(resolved.unwrap_or_else(Types::unknown));
        }
        result
    }
}

pub(super) fn at<'a>(
    parsed: &ParsedModule<'_>,
    offset: usize,
    chain: &[ReceiverSegment],
    sources: &'a dyn CompletionSources,
) -> Types<'a> {
    Inference { parsed, sources }.chain(offset, chain, MAX_INFERENCE_DEPTH)
}

pub(super) fn arguments<'a>(
    parsed: &ParsedModule<'_>,
    facts: Vec<Option<ExpressionFact>>,
    sources: &'a dyn CompletionSources,
) -> Vec<Option<Types<'a>>> {
    let inference = Inference { parsed, sources };
    facts
        .into_iter()
        .map(|fact| fact.map(|fact| inference.expression(fact, MAX_INFERENCE_DEPTH)))
        .collect()
}

pub(super) fn returns(
    parsed: &ParsedModule<'_>,
    method: &EditorSymbol,
    sources: &dyn CompletionSources,
) -> Option<String> {
    Inference { parsed, sources }
        .function(method, MAX_INFERENCE_DEPTH)
        .label(sources.display_language())
}
