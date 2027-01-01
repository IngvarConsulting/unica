use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use std::fmt;
use std::str::FromStr;
use unica_refusal::{RefusalCode, RefusalDetail};
use uuid::{Uuid, Variant, Version};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InvocationId(Uuid);

impl InvocationId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for InvocationId {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TaskId(Uuid);

impl TaskId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for TaskId {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DurableIdParseError;

impl fmt::Display for DurableIdParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("expected a canonical RFC4122 UUIDv4 identity")
    }
}

impl std::error::Error for DurableIdParseError {}

fn parse_durable_uuid(encoded: &str) -> Result<Uuid, DurableIdParseError> {
    let uuid = Uuid::parse_str(encoded).map_err(|_| DurableIdParseError)?;
    if encoded.len() != 36
        || uuid.hyphenated().to_string() != encoded
        || uuid.get_variant() != Variant::RFC4122
        || uuid.get_version() != Some(Version::Random)
    {
        return Err(DurableIdParseError);
    }
    Ok(uuid)
}

macro_rules! durable_uuid_identity {
    ($identity:ty) => {
        impl fmt::Display for $identity {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(&self.0.hyphenated(), formatter)
            }
        }

        impl FromStr for $identity {
            type Err = DurableIdParseError;

            fn from_str(encoded: &str) -> Result<Self, Self::Err> {
                parse_durable_uuid(encoded).map(Self)
            }
        }

        impl Serialize for $identity {
            fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
            where
                S: Serializer,
            {
                serializer.collect_str(self)
            }
        }

        impl<'de> Deserialize<'de> for $identity {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                let encoded = String::deserialize(deserializer)?;
                encoded.parse().map_err(serde::de::Error::custom)
            }
        }
    };
}

durable_uuid_identity!(InvocationId);
durable_uuid_identity!(TaskId);

fn encode_sha256(bytes: [u8; 32]) -> String {
    let mut encoded = String::with_capacity(64);
    for byte in bytes {
        use std::fmt::Write as _;
        write!(&mut encoded, "{byte:02x}").expect("writing to a String cannot fail");
    }
    encoded
}

fn deserialize_sha256<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let encoded = String::deserialize(deserializer)?;
    let normalized = encoded.len() == 64
        && encoded
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    normalized
        .then_some(encoded)
        .ok_or_else(|| serde::de::Error::custom("expected a normalized lowercase SHA-256 digest"))
}

/// The identity of normalized arguments. Raw argument data has no place in the
/// invocation model, so callers can construct this value only from a digest.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct NormalizedArgumentsHash(String);

impl NormalizedArgumentsHash {
    pub fn from_sha256(bytes: [u8; 32]) -> Self {
        Self(encode_sha256(bytes))
    }
}

impl<'de> Deserialize<'de> for NormalizedArgumentsHash {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserialize_sha256(deserializer).map(Self)
    }
}

/// An opaque identity suitable for persistence in a resume descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct SafeIdentityHash(String);

impl SafeIdentityHash {
    pub fn from_sha256(bytes: [u8; 32]) -> Self {
        Self(encode_sha256(bytes))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for SafeIdentityHash {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserialize_sha256(deserializer).map(Self)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DomainResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub next: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rev: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<Value>,
    /// Исходный текст предмета (`Body` модуля или метода BSL). Хранится и
    /// подписывается вместе с результатом, но наружу идёт отдельным текстовым
    /// блоком MCP, а не полем конверта.
    #[serde(
        default,
        rename = "sourceText",
        skip_serializing_if = "Option::is_none"
    )]
    pub source_text: Option<String>,
    /// Private, digest-covered coordinates and bounded prefix used by the
    /// host projection. Old completed records omit it without changing bytes.
    #[serde(
        default,
        rename = "sourceTextReadHint",
        skip_serializing_if = "Option::is_none"
    )]
    pub source_text_read_hint: Option<Box<SourceTextReadHint>>,
    /// Private, digest-covered choice a refusal offers a person instead of
    /// a dead end. A host projection that can ask the person in the course
    /// of the call asks it and executes the chosen call; every public
    /// projection drops it. Old completed records omit it without changing
    /// bytes.
    #[serde(
        default,
        rename = "humanChoice",
        skip_serializing_if = "Option::is_none"
    )]
    pub human_choice: Option<Box<HumanChoice>>,
}

/// A question with ready calls for each answer. Cancelling is always
/// possible and is not an option here: it keeps the refusal the choice came
/// with. The text names the subject and what each answer loses, never project
/// paths or provider commands (INV.MCP.HUMAN-CHOICE).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct HumanChoice {
    /// Stable code of the question: a client draws its own screen by it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub code: String,
    pub question: String,
    /// Structured facts of the question for such a screen, for example the
    /// sessions that hold an infobase. Never credentials or project paths.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    pub options: Vec<HumanChoiceOption>,
    /// What the person can do instead when they cancel, shown with the
    /// cancel answer, for example a way that keeps the refused data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_description: Option<String>,
    /// A confirmation of the call itself rather than a way out of a refusal:
    /// a client that cannot ask runs the first option as if the person had
    /// chosen it, so it works as it did before the question existed. Asked
    /// and not answered, it keeps the refusal, which then means «cancelled».
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub proceeds_unasked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct HumanChoiceOption {
    /// Stable answer value, unique within the choice; never `cancel`.
    pub id: String,
    /// Label of the answer as the person sees it.
    pub title: String,
    /// What the answer loses.
    pub description: String,
    /// Public tool executing the answer, with its public arguments.
    pub tool: String,
    pub arguments: serde_json::Map<String, Value>,
    /// Calls that follow the first one, in order. A refused call stops the
    /// chain: the calls after it do not run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub then: Vec<HumanChoiceCall>,
}

/// One more call of a chosen answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct HumanChoiceCall {
    pub tool: String,
    pub arguments: serde_json::Map<String, Value>,
}

/// Argument that carries a person's confirmation of a destructive call. Only
/// the door sets it, copying the option it offered; a call that arrives with
/// it from the model is refused before it reaches the daemon.
pub const HUMAN_CONFIRMATION_KEY: &str = "humanConfirmation";

/// Argument of `unica.apply` that carries a person's choice to re-export a
/// source set before the same edit: `{"sourceSet": <set>, "format": <format>}`.
/// Like [`HUMAN_CONFIRMATION_KEY`], only the door sets it, copying the option
/// it offered; a call that arrives with it from the model is refused before it
/// reaches the daemon.
pub const HUMAN_REEXPORT_KEY: &str = "humanReexport";

/// The arguments only a person's answer sets: a model call carrying any of
/// them is refused at the door.
pub const HUMAN_ANSWER_KEYS: [&str; 2] = [HUMAN_CONFIRMATION_KEY, HUMAN_REEXPORT_KEY];

impl HumanChoice {
    /// The question confirming `arguments` of `tool` before it runs: its one
    /// option is the same call carrying the confirmation of this very
    /// question. `title` and `description` are the agreed label and what the
    /// call loses.
    ///
    /// The confirmations the call already carries go with the new one: a
    /// call the person answered several questions about is asked them one by
    /// one and runs once. Each mark stays bound to its question and to these
    /// arguments, so a changed call keeps none of them.
    pub fn confirmation(
        code: impl Into<String>,
        question: impl Into<String>,
        title: impl Into<String>,
        description: impl Into<String>,
        tool: impl Into<String>,
        arguments: &serde_json::Map<String, Value>,
    ) -> Self {
        Self::confirmation_for_target(code, question, title, description, tool, arguments, None)
    }

    /// Include a private operation target in the mark only. The target never
    /// becomes an argument, a displayed fact or part of the question.
    pub fn confirmation_for_target(
        code: impl Into<String>,
        question: impl Into<String>,
        title: impl Into<String>,
        description: impl Into<String>,
        tool: impl Into<String>,
        arguments: &serde_json::Map<String, Value>,
        target: Option<&[u8]>,
    ) -> Self {
        let question = question.into();
        let tool = tool.into();
        let mut confirmed = without_confirmation(arguments);
        let token = confirmation_token(&question, &tool, &confirmed, target);
        let mut marks = confirmation_marks(arguments);
        if target.is_some() {
            // A new selection supersedes the old target of this operation.
            marks.retain(|mark| !mark.starts_with(TARGET_MARK));
        }
        if !marks.contains(&token.as_str()) {
            marks.push(&token);
        }
        confirmed.insert(
            HUMAN_CONFIRMATION_KEY.to_string(),
            Value::String(marks.join(" ")),
        );
        Self {
            code: code.into(),
            question,
            data: None,
            options: vec![HumanChoiceOption {
                id: "confirm".to_string(),
                title: title.into(),
                description: description.into(),
                tool,
                arguments: confirmed,
                then: Vec::new(),
            }],
            cancel_description: None,
            proceeds_unasked: true,
        }
    }

    /// The same question with the structured facts a client screen shows.
    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }

    /// Whether `arguments` carry the confirmation of exactly this question
    /// for exactly these arguments. A changed call, set, file or question
    /// needs a new confirmation.
    pub fn is_confirmed(
        question: &str,
        tool: &str,
        arguments: &serde_json::Map<String, Value>,
    ) -> bool {
        Self::is_confirmed_for_target(question, tool, arguments, None)
    }

    /// Match both the public question and the private destination, if any.
    pub fn is_confirmed_for_target(
        question: &str,
        tool: &str,
        arguments: &serde_json::Map<String, Value>,
        target: Option<&[u8]>,
    ) -> bool {
        let expected = confirmation_token(question, tool, &without_confirmation(arguments), target);
        confirmation_marks(arguments).contains(&expected.as_str())
    }

    /// An InputRequired replay must recover the question before the door can
    /// check the answer. This is deliberately not a valid confirmation token.
    /// Issuing the question replaces it with the mark for the actual target.
    pub fn mark_target_retry(arguments: &mut serde_json::Map<String, Value>) {
        arguments.insert(
            HUMAN_CONFIRMATION_KEY.into(),
            Value::String(format!("{TARGET_MARK}retry")),
        );
    }

    /// A reply must not fall back to a fresh call if the new destination
    /// would not itself prompt for confirmation.
    pub fn has_target_confirmation(arguments: &serde_json::Map<String, Value>) -> bool {
        confirmation_marks(arguments)
            .iter()
            .any(|mark| mark.starts_with(TARGET_MARK))
    }
}

const TARGET_MARK: &str = "unica-confirmation-target-1:";

/// The confirmation marks a call carries, one per answered question.
fn confirmation_marks(arguments: &serde_json::Map<String, Value>) -> Vec<&str> {
    match arguments.get(HUMAN_CONFIRMATION_KEY) {
        Some(Value::String(marks)) => marks.split(' ').filter(|mark| !mark.is_empty()).collect(),
        _ => Vec::new(),
    }
}

/// The call without the confirmation it may carry.
pub fn without_confirmation(
    arguments: &serde_json::Map<String, Value>,
) -> serde_json::Map<String, Value> {
    let mut arguments = arguments.clone();
    arguments.remove(HUMAN_CONFIRMATION_KEY);
    arguments
}

fn confirmation_token(
    question: &str,
    tool: &str,
    arguments: &serde_json::Map<String, Value>,
    target: Option<&[u8]>,
) -> String {
    use sha2::{Digest, Sha256};
    let bytes = serde_json::to_vec(&serde_json::json!({
        "question": question,
        "tool": tool,
        "arguments": canonical(&Value::Object(arguments.clone())),
    }))
    .expect("a confirmed call serializes");
    if let Some(target) = target {
        let digest = Sha256::new()
            .chain_update(bytes)
            .chain_update([0])
            .chain_update(target)
            .finalize();
        return format!("{TARGET_MARK}{digest:x}");
    }
    let digest = Sha256::digest(bytes);
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("unica-confirmation-1:{hex}")
}

/// Keys sorted at every level: the token does not depend on the order the
/// caller wrote them in.
fn canonical(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let sorted: std::collections::BTreeMap<&String, Value> = map
                .iter()
                .map(|(key, value)| (key, canonical(value)))
                .collect();
            Value::Object(
                sorted
                    .into_iter()
                    .map(|(key, value)| (key.clone(), value))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
        other => other.clone(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct SourceTextReadHint {
    pub from_line: usize,
    pub to_line: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
}

impl DomainResult {
    pub fn success(summary: impl Into<String>) -> Self {
        Self {
            ok: true,
            at: None,
            summary: summary.into(),
            data: None,
            changed: Vec::new(),
            warnings: Vec::new(),
            diagnostics: Vec::new(),
            artifacts: Vec::new(),
            next: Vec::new(),
            rev: None,
            cursor: None,
            page: None,
            source_text: None,
            source_text_read_hint: None,
            human_choice: None,
        }
    }

    /// Отказ со свободным кодом — только для стенда
    /// `receipt-ledger-test-support`, который проигрывает протокол демона v5.
    /// Этот протокол в продукт не входит, и его коды в канонический словарь
    /// не объявляются. На поверхности код приходит типом:
    /// см. [`Self::canonical_rejection`].
    #[cfg(feature = "receipt-ledger-test-support")]
    pub fn scenario_rejection(at: Option<String>, code: &str, message: impl Into<String>) -> Self {
        let message = message.into();
        let mut result = Self::success(message.clone());
        result.ok = false;
        result.at = at;
        result.diagnostics = vec![serde_json::json!({"code": code, "message": message})];
        result
    }

    pub fn canonical_rejection(
        at: Option<String>,
        code: RefusalCode,
        message: impl Into<String>,
    ) -> Self {
        Self::rejection(at, code, None, message)
    }

    /// Отказ с уточнением: исход выбирает уточнение, а не умолчание кода.
    /// Нужен там, где один код покрывает несколько исходов, — иначе читатель
    /// не может выбрать действие, ради чего исход и вводится.
    pub fn canonical_rejection_detailed(
        at: Option<String>,
        detail: RefusalDetail,
        message: impl Into<String>,
    ) -> Self {
        Self::rejection(at, detail.code(), Some(detail), message)
    }

    fn rejection(
        at: Option<String>,
        code: RefusalCode,
        detail: Option<RefusalDetail>,
        message: impl Into<String>,
    ) -> Self {
        // Исход выводится, а не выбирается рядом с кодом: два закрытых словаря
        // со временем разошлись бы. Уточнение, когда оно есть, перекрывает
        // умолчание кода — так один код обслуживает несколько исходов, не
        // теряя различия.
        let outcome = detail.map_or_else(|| code.outcome(), RefusalDetail::outcome);
        let message = message.into();
        let mut result = Self::success(message.clone());
        result.ok = false;
        result.at = at;
        let mut diagnostic = serde_json::json!({
            "code": code.as_str(),
            "outcome": outcome.as_str(),
            "message": message,
        });
        if let Some(detail) = detail {
            diagnostic["detailCode"] = serde_json::Value::from(detail.as_str());
        }
        result.diagnostics = vec![diagnostic];
        result
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum InvocationStatus {
    Queued,
    Working,
    Completed,
    Failed,
    Cancelled,
}

/// Execution failure code: the workspace actor changed before the call ran or
/// before its result was published.
pub const WORKSPACE_CHANGED_FAILURE: &str = "workspace_changed";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvocationFailure {
    pub code: String,
    pub message: String,
}

impl InvocationFailure {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

#[cfg(test)]
mod confirmation_tests {
    use super::{HumanChoice, HUMAN_CONFIRMATION_KEY};
    use serde_json::{json, Map, Value};

    const QUESTION: &str = "Перезаписать базу «origin» исходниками набора «main»?";

    fn call(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    /// rule: INV.MCP.HUMAN-CHOICE
    #[test]
    fn confirmation_target_is_private_and_specific_to_one_selection() {
        let args = call(json!({"op":"pull","args":{"force":true},"dryRun":false}));
        let choice = HumanChoice::confirmation_for_target(
            "source.pull_unsaved",
            QUESTION,
            "confirm",
            "loss",
            "unica.run",
            &args,
            Some(b"private-path"),
        );
        let marked = &choice.options[0].arguments;
        assert!(HumanChoice::has_target_confirmation(marked));
        assert!(HumanChoice::is_confirmed_for_target(
            QUESTION,
            "unica.run",
            marked,
            Some(b"private-path")
        ));
        assert!(!HumanChoice::is_confirmed_for_target(
            QUESTION,
            "unica.run",
            marked,
            Some(b"other")
        ));
        assert!(!HumanChoice::is_confirmed(QUESTION, "unica.run", marked));
        assert!(!serde_json::to_string(&choice)
            .unwrap()
            .contains("private-path"));
        assert_eq!(super::without_confirmation(marked), args);
    }

    /// The confirmation offers the same call with a mark bound to this
    /// question and these arguments; a client that cannot ask runs it.
    /// rule: INV.MCP.HUMAN-CHOICE
    #[test]
    fn a_confirmation_offers_the_same_call_marked_as_confirmed() {
        let push =
            call(json!({"op":"push","args":{"force":true,"sourceSet":"main"},"dryRun":false}));
        let choice = HumanChoice::confirmation(
            "infobase.push_force",
            QUESTION,
            "Перезаписать базу",
            "lost",
            "unica.run",
            &push,
        );

        assert!(choice.proceeds_unasked);
        assert_eq!(choice.options.len(), 1);
        let confirmed = &choice.options[0].arguments;
        assert!(confirmed.contains_key(HUMAN_CONFIRMATION_KEY));
        assert_eq!(super::without_confirmation(confirmed), push);
        assert!(HumanChoice::is_confirmed(QUESTION, "unica.run", confirmed));
        assert!(!HumanChoice::is_confirmed(QUESTION, "unica.run", &push));
    }

    /// The mark confirms only the question and the call it was given for;
    /// the order the caller wrote the arguments in does not matter.
    /// rule: INV.MCP.HUMAN-CHOICE
    #[test]
    fn a_confirmation_does_not_carry_over_to_another_call_or_question() {
        let push =
            call(json!({"op":"push","args":{"force":true,"sourceSet":"main"},"dryRun":false}));
        let confirmed = HumanChoice::confirmation(
            "infobase.push_force",
            QUESTION,
            "t",
            "d",
            "unica.run",
            &push,
        )
        .options[0]
            .arguments
            .clone();
        let mark = confirmed[HUMAN_CONFIRMATION_KEY].clone();
        let with_mark = |mut other: Map<String, Value>| {
            other.insert(HUMAN_CONFIRMATION_KEY.into(), mark.clone());
            other
        };

        let reordered =
            call(json!({"dryRun":false,"args":{"sourceSet":"main","force":true},"op":"push"}));
        assert!(HumanChoice::is_confirmed(
            QUESTION,
            "unica.run",
            &with_mark(reordered)
        ));
        let other_set =
            call(json!({"op":"push","args":{"force":true,"sourceSet":"ext"},"dryRun":false}));
        assert!(!HumanChoice::is_confirmed(
            QUESTION,
            "unica.run",
            &with_mark(other_set)
        ));
        assert!(!HumanChoice::is_confirmed(
            "Другой вопрос?",
            "unica.run",
            &confirmed
        ));
        assert!(!HumanChoice::is_confirmed(
            QUESTION,
            "unica.apply",
            &confirmed
        ));
        let mut forged = push.clone();
        forged.insert(
            HUMAN_CONFIRMATION_KEY.into(),
            json!("unica-confirmation-1:forged"),
        );
        assert!(!HumanChoice::is_confirmed(QUESTION, "unica.run", &forged));
    }

    /// A call the person answered two questions about carries both marks:
    /// the second question keeps the first answer, each mark confirms only
    /// its own question, and a changed call keeps neither.
    /// rule: INV.MCP.HUMAN-CHOICE
    /// rule: INV.RUNTIME.DESTRUCTIVE-CONFIRMATION
    #[test]
    fn marks_of_several_questions_accumulate_for_one_call() {
        let edit = call(json!({"at":"main:Document.First","ops":[{"op":"object.remove"}]}));
        let first = HumanChoice::confirmation("a", "Первый?", "t", "d", "unica.apply", &edit)
            .options
            .remove(0)
            .arguments;
        let both = HumanChoice::confirmation("b", "Второй?", "t", "d", "unica.apply", &first)
            .options
            .remove(0)
            .arguments;

        assert!(HumanChoice::is_confirmed("Первый?", "unica.apply", &both));
        assert!(HumanChoice::is_confirmed("Второй?", "unica.apply", &both));
        assert!(!HumanChoice::is_confirmed("Третий?", "unica.apply", &both));
        assert_eq!(super::without_confirmation(&both), edit);
        // Asking the same question again adds no second copy of its mark.
        let again = HumanChoice::confirmation("b", "Второй?", "t", "d", "unica.apply", &both)
            .options
            .remove(0)
            .arguments;
        assert_eq!(again, both);

        // The marks bind the arguments: another call keeps none of them.
        let mut changed = call(json!({"at":"main:Document.Second","ops":[{"op":"object.remove"}]}));
        changed.insert(
            HUMAN_CONFIRMATION_KEY.into(),
            both[HUMAN_CONFIRMATION_KEY].clone(),
        );
        assert!(!HumanChoice::is_confirmed(
            "Первый?",
            "unica.apply",
            &changed
        ));
        assert!(!HumanChoice::is_confirmed(
            "Второй?",
            "unica.apply",
            &changed
        ));
    }

    /// Old records without the new fields read back unchanged, and a choice
    /// without them writes the same bytes as before.
    /// rule: INV.MCP.HUMAN-CHOICE
    #[test]
    fn a_choice_without_a_chain_or_confirmation_keeps_its_bytes() {
        let old = json!({"question":"q","options":[{"id":"a","title":"t","description":"d","tool":"unica.run","arguments":{"op":"pull"}}]});
        let choice: HumanChoice = serde_json::from_value(old.clone()).unwrap();
        assert!(!choice.proceeds_unasked);
        assert!(choice.options[0].then.is_empty());
        assert_eq!(serde_json::to_value(&choice).unwrap(), old);
    }
}

#[cfg(test)]
mod tests {
    use super::{DomainResult, InvocationId, NormalizedArgumentsHash, SafeIdentityHash, TaskId};
    use serde_json::{json, Value};

    #[test]
    fn legacy_inventory_size_diagnostic_remains_readable_as_data() {
        use super::DomainResult;
        use unica_refusal::RefusalCode;

        let mut historical = DomainResult::success("historical inventory refusal");
        historical.ok = false;
        historical.diagnostics.push(serde_json::json!({
            "code": RefusalCode::ProviderUnavailable.as_str(),
            "detailCode": "inventory_too_large",
            "outcome": "goElsewhere"
        }));
        let bytes = serde_json::to_vec(&historical).unwrap();
        let decoded: DomainResult = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(decoded, historical);
    }

    #[test]
    fn empty_optional_result_slots_are_omitted_from_the_canonical_envelope() {
        let result = DomainResult::success("ready");

        assert_eq!(
            serde_json::to_value(result).expect("serialize domain result"),
            json!({"ok": true, "summary": "ready"})
        );
    }

    #[test]
    fn canonical_result_uses_only_the_approved_v013_slots() {
        let result = DomainResult {
            ok: true,
            at: Some("source://main/Catalog.Items".to_string()),
            summary: "applied".to_string(),
            data: Some(json!({"kind": "catalog"})),
            changed: vec![json!({"at": "source://main/Catalog.Items"})],
            warnings: vec![json!({"code": "support_warning"})],
            diagnostics: vec![json!({"severity": "warning"})],
            artifacts: vec![json!({"kind": "cf"})],
            next: vec![json!({"op": "view"})],
            rev: Some("rev-2".to_string()),
            cursor: Some("cursor-2".to_string()),
            page: Some(json!({"stoppedBy": "limit"})),
            source_text: None,
            source_text_read_hint: None,
            human_choice: None,
        };

        let serialized = serde_json::to_value(result).expect("serialize domain result");
        assert_eq!(
            serialized.as_object().unwrap().keys().collect::<Vec<_>>(),
            [
                "ok",
                "at",
                "summary",
                "data",
                "changed",
                "warnings",
                "diagnostics",
                "artifacts",
                "next",
                "rev",
                "cursor",
                "page",
            ]
        );
        for forbidden in ["set", "sourceState", "fileExists", "job", "work"] {
            assert!(
                serialized.get(forbidden).is_none(),
                "forbidden slot {forbidden}"
            );
        }
    }

    #[test]
    fn canonical_result_rejects_legacy_slots_during_deserialization() {
        let with_legacy_job = json!({
            "ok": true,
            "summary": "ready",
            "job": {"id": "legacy"}
        });

        assert!(serde_json::from_value::<DomainResult>(with_legacy_job).is_err());
    }

    #[test]
    fn invocation_identity_accepts_a_normalized_hash_instead_of_raw_arguments() {
        let normalized = NormalizedArgumentsHash::from_sha256([0x2a; 32]);

        assert_eq!(
            serde_json::to_value(normalized).expect("serialize normalized hash"),
            Value::String("2a".repeat(32))
        );
    }

    #[test]
    fn persisted_identity_hashes_reject_raw_or_non_normalized_strings() {
        for unsafe_value in [
            "{\"raw\":\"arguments\"}",
            "https://user:password@example.invalid/tool",
            &"AA".repeat(32),
        ] {
            assert!(
                serde_json::from_value::<NormalizedArgumentsHash>(json!(unsafe_value)).is_err(),
                "normalized argument hash accepted {unsafe_value}"
            );
            assert!(
                serde_json::from_value::<SafeIdentityHash>(json!(unsafe_value)).is_err(),
                "safe identity hash accepted {unsafe_value}"
            );
        }
    }

    #[test]
    fn durable_ids_round_trip_as_canonical_uuid_v4_strings() {
        let invocation_id = InvocationId::new();
        let invocation_json = serde_json::to_value(invocation_id).unwrap();
        let invocation_text = invocation_json.as_str().unwrap().to_string();
        assert_eq!(invocation_text.len(), 36);
        assert_eq!(invocation_text, invocation_text.to_ascii_lowercase());
        assert_eq!(
            serde_json::from_value::<InvocationId>(invocation_json).unwrap(),
            invocation_id
        );
        assert_eq!(invocation_id.to_string(), invocation_text);

        let task_id = TaskId::new();
        let task_json = serde_json::to_value(task_id).unwrap();
        let task_text = task_json.as_str().unwrap().to_string();
        assert_eq!(task_text.len(), 36);
        assert_eq!(task_text, task_text.to_ascii_lowercase());
        assert_eq!(
            serde_json::from_value::<TaskId>(task_json).unwrap(),
            task_id
        );
        assert_eq!(task_id.to_string(), task_text);
    }

    #[test]
    fn durable_ids_reject_noncanonical_non_v4_and_malformed_values() {
        for encoded in [
            "00000000-0000-0000-0000-000000000000",
            "550e8400-e29b-11d4-a716-446655440000",
            "6ba7b810-9dad-31d1-80b4-00c04fd430c8",
            "550E8400-E29B-41D4-A716-446655440000",
            "550e8400e29b41d4a716446655440000",
            "not-a-uuid",
        ] {
            assert!(
                encoded.parse::<InvocationId>().is_err(),
                "accepted {encoded}"
            );
            assert!(encoded.parse::<TaskId>().is_err(), "accepted {encoded}");
            assert!(serde_json::from_value::<InvocationId>(json!(encoded)).is_err());
            assert!(serde_json::from_value::<TaskId>(json!(encoded)).is_err());
        }
    }

    mod refusal_envelope {
        use super::super::*;
        use unica_refusal::{Outcome, RefusalCode, RefusalDetail};

        /// rule: INV.WIRE.V13-REFUSAL-CHANNEL
        #[test]
        fn a_refusal_carries_code_outcome_and_message_and_nothing_else() {
            let result = DomainResult::canonical_rejection(
                Some("main:Catalog.Валюты".to_string()),
                RefusalCode::NotFound,
                "node was not found",
            );
            assert!(!result.ok);
            assert_eq!(result.diagnostics.len(), 1);
            let diagnostic = &result.diagnostics[0];
            assert_eq!(diagnostic["code"], "not_found");
            assert_eq!(diagnostic["outcome"], "fixCall");
            assert_eq!(diagnostic["message"], "node was not found");
            assert!(
                diagnostic.get("detailCode").is_none(),
                "уточнения не просили — поля быть не должно, иначе читатель \
                 не отличит «уточнения нет» от «уточнение пустое»"
            );
            let keys: Vec<&str> = diagnostic
                .as_object()
                .expect("диагностика — объект")
                .keys()
                .map(String::as_str)
                .collect();
            assert_eq!(keys, vec!["code", "outcome", "message"]);
        }

        /// rule: INV.WIRE.V13-REFUSAL-CHANNEL
        #[test]
        fn a_detail_overrides_the_default_outcome_of_its_code() {
            // Умолчание `provider_unavailable` — «нужен человек»; уточнение
            // «исходник не читается» отправляет агента чинить предмет.
            assert_eq!(
                RefusalCode::ProviderUnavailable.outcome(),
                Outcome::NeedsHuman
            );
            let result = DomainResult::canonical_rejection_detailed(
                None,
                RefusalDetail::SourceUnreadable,
                "Configuration.xml is not UTF-8",
            );
            let diagnostic = &result.diagnostics[0];
            assert_eq!(diagnostic["code"], "provider_unavailable");
            assert_eq!(diagnostic["detailCode"], "source_unreadable");
            assert_eq!(diagnostic["outcome"], "fixSource");
        }

        /// rule: INV.WIRE.V13-REFUSAL-CHANNEL
        #[test]
        fn every_code_answers_with_one_of_the_six_outcomes() {
            for code in RefusalCode::ALL {
                let result = DomainResult::canonical_rejection(None, code, "проба");
                let outcome = result.diagnostics[0]["outcome"]
                    .as_str()
                    .expect("исход обязателен у всякого отказа")
                    .to_string();
                assert!(
                    Outcome::ALL_WIRE_NAMES.contains(&outcome.as_str()),
                    "{code} ответил исходом {outcome} вне закрытого набора"
                );
            }
        }

        /// rule: INV.WIRE.V13-REFUSAL-CHANNEL
        #[test]
        fn the_six_outcomes_are_spelled_as_published_on_the_wire() {
            assert_eq!(
                Outcome::ALL_WIRE_NAMES,
                [
                    "retry",
                    "fixCall",
                    "fixSource",
                    "needsHuman",
                    "goElsewhere",
                    "deadEnd"
                ],
            );
            let result =
                DomainResult::canonical_rejection(None, RefusalCode::DeadlineExceeded, "проба");
            assert_eq!(result.diagnostics[0]["outcome"], "retry");
        }

        #[test]
        fn a_pending_dependency_retries_without_claiming_engine_delivery() {
            let result = DomainResult::canonical_rejection_detailed(
                None,
                RefusalDetail::DependencyPending,
                "search index is not ready",
            );
            assert!(!result.ok);
            assert_eq!(result.diagnostics[0]["code"], "provider_unavailable");
            assert_eq!(result.diagnostics[0]["detailCode"], "dependency_pending");
            assert_eq!(result.diagnostics[0]["outcome"], "retry");
        }
    }
}
