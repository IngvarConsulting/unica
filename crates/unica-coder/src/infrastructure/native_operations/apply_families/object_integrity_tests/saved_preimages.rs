use super::{request, Fixture, SourceSetKind};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use unica_execution_contract::invocation::DomainResult;
use unica_work_control::cancellation::CancellationToken;
use unica_work_control::provider_deadline::ProviderDeadline;
use unica_workspace::actor::{
    ApplyEffectDisposition, ApplyPublicationError, ApplyPublicationErrorKind,
    ApplyPublicationResult,
};
use unica_workspace::test_support::{file_identity_for_test, tree_snapshot};

const DOCUMENT: &str = "main:Document.Records";
const MODULE: &str = "Documents/Records/Ext/ObjectModule.bsl";
const DESCRIPTOR: &str = "Documents/Records.xml";

fn document_fixture() -> Fixture {
    let fixture = Fixture::new(SourceSetKind::Configuration);
    let module = fixture.source.join(MODULE);
    std::fs::create_dir_all(module.parent().unwrap()).unwrap();
    std::fs::write(
        &module,
        "\u{feff}Procedure Handle()\r\n\t// Original\r\nEndProcedure\r\n",
    )
    .unwrap();
    fixture
}

fn comment(value: &str) -> Value {
    json!({"op":"props.set", "args":{"values":{"Comment":value}}})
}

fn code(value: &str) -> Value {
    json!({"op":"code.replace", "args":{
        "at":"main:Document.Records.Module.Object.Method.Handle",
        "text":format!("Procedure Handle()\n\t// {value}\nEndProcedure\n")
    }})
}

fn save(fixture: &Fixture, at: &str, operations: Value) -> (String, ApplyPublicationResult) {
    let batch = fixture.prepare(&request(at, operations));
    let projected = fixture.actor.preview_prepared_apply(&batch).unwrap();
    assert_eq!(projected.commit_count_for_test(), 0);
    assert_eq!(
        projected.effects().disposition(),
        ApplyEffectDisposition::Projected
    );
    let mut preview = DomainResult::success("preview");
    preview.rev = Some(projected.rev().into());
    let token = fixture.actor.save_prepared_apply(batch, preview).unwrap();
    (token, projected)
}

fn execute(
    fixture: &Fixture,
    token: &str,
) -> Result<ApplyPublicationResult, ApplyPublicationError> {
    let mut actual = None;
    fixture
        .actor
        .execute_saved_apply(
            token,
            ProviderDeadline::from_budget(Duration::from_secs(5)),
            &CancellationToken::new(),
            |preview, outcome| {
                actual = Some(outcome);
                preview
            },
        )
        .unwrap();
    actual.expect("a fresh saved token reached publication")
}

type Files = BTreeMap<PathBuf, (Vec<u8>, String)>;

fn files(root: &Path) -> Option<Files> {
    root.try_exists().unwrap().then(|| {
        tree_snapshot(root)
            .into_iter()
            .map(|(relative, bytes)| {
                let identity = file_identity_for_test(&root.join(&relative))
                    .unwrap()
                    .unwrap_or_else(|| panic!("missing identity for {}", relative.display()));
                (relative, (bytes, identity))
            })
            .collect()
    })
}

fn cache_root(fixture: &Fixture) -> PathBuf {
    fixture.source.parent().unwrap().join(".build/unica")
}

/// rule: INV.SOURCE.EMPTY-APPLY-PUBLICATION
#[test]
fn saved_equivalent_bsl_and_metadata_apply_has_no_commit_or_cache_change() {
    let fixture = document_fixture();
    let cache = cache_root(&fixture);
    let original_source = files(&fixture.source);
    let original_cache = files(&cache);
    let operations = json!([comment("Published"), code("Published")]);
    let (token, projected) = save(&fixture, DOCUMENT, operations.clone());
    assert_eq!(projected.effects().events().len(), 2);
    assert_eq!(files(&fixture.source), original_source);
    assert_eq!(files(&cache), original_cache);

    let published = execute(&fixture, &token).unwrap();
    assert_eq!(published.commit_count_for_test(), 1);
    assert_eq!(published.effects().events().len(), 2);
    assert_eq!(published.rev(), projected.rev());
    assert_eq!(
        std::fs::read_to_string(fixture.source.join(MODULE)).unwrap(),
        "\u{feff}Procedure Handle()\r\n\t// Published\r\nEndProcedure\r\n"
    );
    assert!(std::fs::read_to_string(fixture.source.join(DESCRIPTOR))
        .unwrap()
        .contains("<Comment>Published</Comment>"));
    assert!(cache.join("state.json").is_file());
    assert_ne!(files(&cache), original_cache);

    assert_empty_publication(&fixture, DOCUMENT, operations, &token);
    assert_empty_publication(
        &fixture,
        DOCUMENT,
        json!([
            comment("Transient"),
            code("Transient"),
            comment("Published"),
            code("Published")
        ]),
        &token,
    );
}

fn assert_empty_publication(fixture: &Fixture, at: &str, operations: Value, first_token: &str) {
    let cache = cache_root(fixture);
    let before_source = files(&fixture.source);
    let before_cache = files(&cache);
    let (fresh_token, projected) = save(fixture, at, operations);
    assert_ne!(fresh_token, first_token);
    assert!(projected.effects().events().is_empty());
    assert_eq!(files(&fixture.source), before_source);
    assert_eq!(files(&cache), before_cache);

    let empty = execute(fixture, &fresh_token).unwrap();
    assert_eq!(empty.rev(), projected.rev());
    assert_eq!(empty.commit_count_for_test(), 0);
    assert_eq!(
        empty.effects().disposition(),
        ApplyEffectDisposition::Committed
    );
    assert!(empty.effects().events().is_empty());
    assert!(empty.effects().cache().invalidated.is_empty());
    assert!(empty.effects().cache().refreshed.is_empty());
    assert_eq!(files(&fixture.source), before_source);
    assert_eq!(files(&cache), before_cache);
}

/// rule: INV.SOURCE.EMPTY-APPLY-PUBLICATION
/// rule: INV.SOURCE.BOUND-PREIMAGES
#[test]
fn saved_configuration_property_checks_the_preimage_and_leaves_an_equivalent_commit_empty() {
    let fixture = Fixture::new(SourceSetKind::Configuration);
    let cache = cache_root(&fixture);
    let descriptor = fixture.source.join("Configuration.xml");
    let at = "main:Configuration";
    let rename = |name| json!([{"op":"props.set", "args":{"values":{"Name":name}}}]);
    let original_source = files(&fixture.source);
    let original_cache = files(&cache);
    let (token, projected) = save(&fixture, at, rename("Published"));
    assert_eq!(files(&fixture.source), original_source);
    assert_eq!(files(&cache), original_cache);

    let published = execute(&fixture, &token).unwrap();
    assert_eq!(published.rev(), projected.rev());
    assert_eq!(published.commit_count_for_test(), 1);
    let [event] = published.effects().events() else {
        panic!("a configuration edit publishes one effect");
    };
    assert_eq!(
        event.kind,
        unica_source_contract::events::DomainEventKind::ConfigXmlChanged
    );
    assert!(std::fs::read_to_string(&descriptor)
        .unwrap()
        .contains("<Name>Published</Name>"));
    assert!(cache.join("state.json").is_file());
    assert_ne!(files(&cache), original_cache);
    assert_empty_publication(&fixture, at, rename("Published"), &token);

    let (stale, _) = save(&fixture, at, rename("Unpublished"));
    let foreign = std::fs::read_to_string(&descriptor).unwrap() + "\n<!-- Independent change -->\n";
    std::fs::write(&descriptor, foreign).unwrap();
    let before = files(&fixture.source);
    let before_cache = files(&cache);
    let error = execute(&fixture, &stale).unwrap_err();
    assert_eq!(
        error.kind(),
        ApplyPublicationErrorKind::ConcurrentRevision,
        "{error}"
    );
    assert!(error.to_string().contains("Configuration.xml"), "{error}");
    assert_eq!(files(&fixture.source), before);
    assert_eq!(files(&cache), before_cache);
}

/// rule: INV.SOURCE.BOUND-PREIMAGES
#[test]
fn saved_bsl_and_metadata_apply_refuses_a_foreign_write_to_either_input() {
    for (relative, suffix) in [
        (MODULE, "\r\n// Independent change\r\n"),
        (DESCRIPTOR, "\n<!-- Independent change -->\n"),
    ] {
        let fixture = document_fixture();
        let cache = cache_root(&fixture);
        let original_source = files(&fixture.source).unwrap();
        let original_cache = files(&cache);
        let (token, projected) = save(
            &fixture,
            DOCUMENT,
            json!([comment("Planned"), code("Planned")]),
        );
        assert_eq!(projected.effects().events().len(), 2);
        assert_eq!(files(&fixture.source).as_ref(), Some(&original_source));
        assert_eq!(files(&cache), original_cache);

        let changed = fixture.source.join(relative);
        let mut foreign = original_source[Path::new(relative)].0.clone();
        foreign.extend_from_slice(suffix.as_bytes());
        std::fs::write(&changed, &foreign).unwrap();
        let foreign_source = files(&fixture.source).unwrap();
        assert_ne!(foreign_source, original_source);
        let error = execute(&fixture, &token).unwrap_err();
        assert_eq!(
            error.kind(),
            ApplyPublicationErrorKind::ConcurrentRevision,
            "{error}"
        );
        assert!(error.to_string().contains(relative), "{error}");
        assert_eq!(files(&fixture.source).as_ref(), Some(&foreign_source));
        assert_eq!(files(&cache), original_cache);
    }
}
