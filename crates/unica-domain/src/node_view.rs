use serde::Serialize;
use serde_json::{Map, Value};
use unica_operation_contract::OperationRef;

/// The seven slots shared by every addressable v0.13 node. Pagination and
/// revision facts intentionally live in `DomainResult`, while `items` belongs
/// to [`CollectionView`] only.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NodeView {
    at: String,
    kind: String,
    title: String,
    #[serde(skip_serializing_if = "Map::is_empty")]
    props: Map<String, Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    branches: Vec<BranchRef>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    can: Vec<OperationRef>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    limits: Vec<String>,
}

/// Предел заголовка узла — тот же, что у компактного свойства: заголовок
/// берётся из синонима, а огромный синоним не должен раздувать каждую
/// строку коллекции. Синоним целиком читается по `<узел>.Props.Synonym`.
// resource-limit: view.title-bytes
// class: format
// unit: bytes
// scope: record
// value: 2048
// resource: Размер заголовка узла и кандидата поиска в ответах view, search и resolve.
// status: unproven
// origin: 02c83648f
// problem: неизвестно
// on-reach: Заголовок усекается по границе символа и помечается многоточием; полное значение читается по адресу свойства <узел>.Props.<имя>, который называет предел в limits.
// issue: #2246
pub const MAX_TITLE_BYTES: usize = 2_048;

/// Заголовок длиннее предела усекается по границе символа и помечается
/// многоточием.
pub fn compact_title(title: String) -> String {
    if title.len() <= MAX_TITLE_BYTES {
        return title;
    }
    let mut end = MAX_TITLE_BYTES - '…'.len_utf8();
    while !title.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &title[..end])
}

impl NodeView {
    /// A branch summary must describe every member. Settings are a sparse selection.
    pub fn describe_branch(&mut self, at: &str, rows: Vec<Value>, settings: bool) {
        if let Some(branch) = self.branches.iter_mut().find(|b| b.at == at) {
            if settings {
                branch.settings = rows;
            } else if branch.count == Some(rows.len()) {
                branch.members = rows;
            } else {
                self.limits
                    .push(format!("Не удалось подтвердить состав {at}"));
            }
        }
    }

    pub fn new(
        at: impl Into<String>,
        kind: impl Into<String>,
        title: impl Into<String>,
        props: Map<String, Value>,
    ) -> Self {
        Self {
            at: at.into(),
            kind: kind.into(),
            title: compact_title(title.into()),
            props,
            branches: Vec::new(),
            can: Vec::new(),
            limits: Vec::new(),
        }
    }

    #[must_use]
    pub fn with_branches(mut self, branches: Vec<BranchRef>) -> Self {
        self.branches = branches;
        self
    }

    /// Adds one branch after those the node already names.
    pub fn with_branch(mut self, branch: BranchRef) -> Self {
        self.branches.push(branch);
        self
    }

    /// Чего в ответе нет и почему. Слот существует, чтобы пропуск был назван:
    /// молчаливое выбрасывание элементов делает счёт ветви и страницу
    /// несогласуемыми, а читателя — уверенным, что он видел всё.
    #[must_use]
    pub fn with_limits(mut self, limits: Vec<String>) -> Self {
        self.limits = limits;
        self
    }

    #[must_use]
    pub fn with_additional_limits(mut self, limits: Vec<String>) -> Self {
        self.limits.extend(limits);
        self
    }

    #[must_use]
    pub fn with_can(mut self, can: Vec<OperationRef>) -> Self {
        self.can = can;
        self
    }

    pub(crate) fn at(&self) -> &str {
        &self.at
    }

    pub(crate) fn kind(&self) -> &str {
        &self.kind
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BranchRef {
    at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bytes: Option<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    members: Vec<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    settings: Vec<Value>,
}

impl BranchRef {
    pub fn new(at: impl Into<String>, count: usize) -> Self {
        Self {
            at: at.into(),
            count: Some(count),
            bytes: None,
            members: Vec::new(),
            settings: Vec::new(),
        }
    }

    pub fn uncounted(at: impl Into<String>) -> Self {
        Self {
            at: at.into(),
            count: None,
            bytes: None,
            members: Vec::new(),
            settings: Vec::new(),
        }
    }

    pub fn at(&self) -> &str {
        &self.at
    }

    /// Размер текста ветви в байтах UTF-8, когда ветвь отдаёт текст.
    #[must_use]
    pub fn with_bytes(mut self, bytes: Option<u64>) -> Self {
        self.bytes = bytes;
        self
    }
}

/// An addressable collection. Rows that refer to existing nodes can carry
/// their logical addresses. A source line has only `line` and `text`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CollectionView {
    #[serde(flatten)]
    node: NodeView,
    items: Vec<Value>,
}

impl CollectionView {
    pub fn new(node: NodeView, items: Vec<Value>) -> Self {
        Self { node, items }
    }

    /// Moves the node and its already serialized rows to the response owner.
    pub fn into_parts(self) -> (NodeView, Vec<Value>) {
        let Self { node, items } = self;
        (node, items)
    }

    pub fn try_map_items<E>(
        mut self,
        map: impl FnMut(Value) -> Result<Value, E>,
    ) -> Result<Self, E> {
        self.items = self.items.into_iter().map(map).collect::<Result<_, _>>()?;
        Ok(self)
    }
}

/// Исходный текст узла или признак, что он не помещается в предел ответа.
/// Отказ строит тот, кто отдаёт сам текст: контракт операции `.Can.<op>`
/// того же узла текста не несёт и предела не касается.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceText {
    Whole(String),
    Oversized {
        bytes: u64,
        prefix: String,
    },
    Window {
        text: Box<SourceText>,
        from: usize,
        to: usize,
    },
}

/// Узел с исходным текстом (`Body` модуля или метода BSL). Текст в
/// сериализацию узла не входит: ответ несёт его отдельным каналом.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TextView {
    #[serde(flatten)]
    node: NodeView,
    #[serde(skip)]
    text: SourceText,
    #[serde(skip)]
    revision: Option<String>,
}

impl TextView {
    pub fn new(node: NodeView, text: SourceText) -> Self {
        Self {
            node,
            text,
            revision: None,
        }
    }

    #[must_use]
    pub fn with_revision(mut self, revision: Option<String>) -> Self {
        self.revision = revision;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum NodeViewData {
    Node(NodeView),
    Collection(CollectionView),
    Text(TextView),
}

impl NodeViewData {
    #[must_use]
    pub fn with_limit(mut self, limit: impl Into<String>) -> Self {
        match &mut self {
            Self::Node(node) => node.limits.push(limit.into()),
            Self::Collection(collection) => collection.node.limits.push(limit.into()),
            Self::Text(text) => text.node.limits.push(limit.into()),
        }
        self
    }

    pub fn at(&self) -> &str {
        match self {
            Self::Node(node) => node.at(),
            Self::Collection(collection) => collection.node.at(),
            Self::Text(text) => text.node.at(),
        }
    }

    pub fn kind(&self) -> &str {
        match self {
            Self::Node(node) => node.kind(),
            Self::Collection(collection) => collection.node.kind(),
            Self::Text(text) => text.node.kind(),
        }
    }

    /// Отделяет исходный текст: узел остаётся без него.
    pub fn take_text(&mut self) -> Option<(SourceText, Option<String>)> {
        match self {
            Self::Text(text) => Some((
                std::mem::replace(&mut text.text, SourceText::Whole(String::new())),
                text.revision.take(),
            )),
            Self::Node(_) | Self::Collection(_) => None,
        }
    }

    #[must_use]
    pub fn with_prop(mut self, name: &str, value: Value) -> Self {
        if let Self::Node(node) = &mut self {
            node.props.insert(name.into(), value);
        }
        self
    }

    #[must_use]
    pub fn with_additional_limits(mut self, limits: Vec<String>) -> Self {
        if let Self::Node(node) = &mut self {
            node.limits.extend(limits);
        }
        self
    }

    #[must_use]
    pub fn with_branch(mut self, branch: BranchRef) -> Self {
        if let Self::Node(node) = &mut self {
            node.branches.push(branch);
        }
        self
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_title_past_the_limit_is_cut_on_a_character_boundary_and_marked() {
        let short = "Валюты".to_string();
        assert_eq!(compact_title(short.clone()), short);
        // Two-, three- and four-byte characters and the first length past
        // the limit: the cut keeps all it can and marks itself.
        for long in [
            "р".repeat(MAX_TITLE_BYTES),
            "€".repeat(MAX_TITLE_BYTES),
            "𝄞".repeat(MAX_TITLE_BYTES),
            "a".repeat(MAX_TITLE_BYTES + 1),
        ] {
            let title = compact_title(long.clone());
            let kept = title.strip_suffix('…').expect("the cut is marked");
            assert!(title.len() <= MAX_TITLE_BYTES);
            assert!(kept.len() + 4 > MAX_TITLE_BYTES - '…'.len_utf8());
            assert!(long.starts_with(kept));
        }
        let exact = "a".repeat(MAX_TITLE_BYTES);
        assert_eq!(compact_title(exact.clone()), exact);
    }
    use super::{
        compact_title, BranchRef, CollectionView, NodeView, NodeViewData, MAX_TITLE_BYTES,
    };
    use serde_json::{json, Map};

    /// rule: CTR.SOURCE.LOGICAL-NODE-VIEW-SHAPE
    #[test]
    fn node_view_has_exactly_seven_common_slots_and_omits_empty_optional_slots() {
        let view = NodeView::new(
            "main:Catalog.Валюты",
            "Catalog",
            "Валюты",
            Map::from_iter([("hierarchical".to_string(), json!(false))]),
        )
        .with_branches(vec![BranchRef::new("main:Catalog.Валюты.Attribute", 12)]);
        let value = serde_json::to_value(view).unwrap();
        assert_eq!(
            value,
            json!({
                "at": "main:Catalog.Валюты",
                "kind": "Catalog",
                "title": "Валюты",
                "props": {"hierarchical": false},
                "branches": [{"at": "main:Catalog.Валюты.Attribute", "count": 12}]
            })
        );
        let allowed = ["at", "kind", "title", "props", "branches", "can", "limits"];
        assert!(value
            .as_object()
            .unwrap()
            .keys()
            .all(|key| allowed.contains(&key.as_str())));
        for forbidden in ["set", "sourceState", "fileExists", "layout", "provider"] {
            assert!(value.get(forbidden).is_none());
        }
    }

    /// rule: CTR.SOURCE.LOGICAL-NODE-VIEW-SHAPE
    #[test]
    fn only_a_collection_adds_items_and_data_rows_do_not_gain_addresses() {
        let data = NodeViewData::Collection(CollectionView::new(
            NodeView::new(
                "main:Document.Заказ.Module.Object.Body",
                "Body",
                "Тело модуля объекта Заказ",
                Map::new(),
            ),
            vec![json!({"line": 1, "text": "Процедура ПередЗаписью()"})],
        ));
        let value = serde_json::to_value(data).unwrap();
        assert_eq!(
            value,
            json!({
                "at": "main:Document.Заказ.Module.Object.Body",
                "kind": "Body",
                "title": "Тело модуля объекта Заказ",
                "items": [{"line": 1, "text": "Процедура ПередЗаписью()"}]
            })
        );
    }
}
