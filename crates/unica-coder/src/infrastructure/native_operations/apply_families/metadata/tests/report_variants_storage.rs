use super::*;

/// rule: INV.SOURCE.MUTATION-PREVIEW-VALIDATION
#[test]
fn variants_storage_noop_checks_the_analyzed_target_in_the_final_overlay() {
    let configuration = RU_CONFIGURATION_XML.replace(
        "<Document>Order</Document>",
        "<Report>VariantsReport</Report><SettingsStorage>Selected</SettingsStorage>",
    );
    let report = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Report uuid="683d22ae-0f47-4717-9e83-6471010992c0"><Properties><Name>VariantsReport</Name><VariantsStorage>SettingsStorage.<!--keep-->&#83;elected</VariantsStorage></Properties></Report></MetaDataObject>"#;
    let storage = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><SettingsStorage uuid="5b0bec84-9d6d-4cfd-a9bc-794872ec01a0"><Properties><Name>Selected</Name></Properties></SettingsStorage></MetaDataObject>"#;
    let path = Path::new("SettingsStorages/Selected.xml");
    let fixture = MetadataFixture::with_files(&[
        ("Configuration.xml", &configuration),
        ("Reports/VariantsReport.xml", report),
        ("SettingsStorages/Selected.xml", storage),
    ]);
    let before = unica_workspace::test_support::tree_snapshot(fixture.binding.source_root());
    let operation = fixture.parse(
        "props.set",
        json!({
            "at": "main:Report.VariantsReport",
            "values": {"VariantsStorage": "SettingsStorage.Selected"}
        }),
        4,
    );

    for delete in [false, true] {
        let admission = fixture.admission();
        let authority = admission
            .metadata_planning_authority(&fixture.binding)
            .unwrap();
        let (mut staged, effects) = plan_metadata_batch_owned_for_test(
            admission.staged_state().unwrap(),
            authority,
            std::slice::from_ref(&operation),
        )
        .unwrap();
        assert!(staged.planned_changes().is_empty());
        assert!(effects.is_empty());
        let validate = |staged: &mut unica_workspace::apply::ApplyStagedState| {
            unica_metadata_designer::planner::validate_final_report_variants_storage(
                &mut staged.proposal(),
                Some("2.20"),
                [(operation.index(), operation.operation())],
            )
        };
        validate(&mut staged).unwrap();

        let code = if delete {
            staged.remove(path, storage.as_bytes()).unwrap();
            ApplyPlanErrorKind::NotFound
        } else {
            let changed = storage.replace("<Name>Selected</Name>", "<Name>Replacement</Name>");
            staged
                .replace(path, storage.as_bytes(), changed.into_bytes())
                .unwrap();
            ApplyPlanErrorKind::InvalidSource
        };
        let refusal = validate(&mut staged).unwrap_err();
        assert_eq!(refusal.kind(), code);
        assert_eq!(refusal.path(), Some("ops[4].args.values.VariantsStorage"));
    }
    assert_eq!(
        unica_workspace::test_support::tree_snapshot(fixture.binding.source_root()),
        before
    );
}
