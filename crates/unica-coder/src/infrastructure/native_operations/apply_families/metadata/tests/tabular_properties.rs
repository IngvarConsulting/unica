use super::{plan_all_with_effects, MetadataFixture, RU_CONFIGURATION_XML};
use serde_json::json;
use std::path::Path;

const CATALOG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/fixtures/acceptance/workspace-catalog-tabular-properties/src/Catalogs/Items.xml"
));

#[test]
fn tabular_properties_refuse_an_extension_declared_as_configuration() {
    let config = RU_CONFIGURATION_XML
        .replace("<Document>Order</Document>", "<Catalog>Items</Catalog>")
        .replace("<Name>Main</Name>", "<Name>Main</Name><ConfigurationExtensionPurpose>Customization</ConfigurationExtensionPurpose>");
    let fixture = MetadataFixture::with_files(&[
        ("Configuration.xml", &config),
        ("Catalogs/Items.xml", CATALOG),
    ]);
    for values in [json!({"Use":"ForFolder"}), json!({"required":false})] {
        let args = json!({"at":"main:Catalog.Items.TabularSection.Lines","values":values});
        let error = plan_all_with_effects(&fixture, &[("tabularSection.set", args)])
            .err()
            .expect("extension must be refused");
        assert_eq!(error.kind(), super::ApplyPlanErrorKind::InvalidSource);
    }
}

/// rule: INV.SOURCE.EMPTY-APPLY-PUBLICATION
#[test]
fn repeated_tabular_properties_preserve_character_references_without_events() {
    let config =
        RU_CONFIGURATION_XML.replace("<Document>Order</Document>", "<Catalog>Items</Catalog>");
    let original = CATALOG
        .replacen("<Use>ForItem</Use>", "<Use>For&#73;tem</Use>", 1)
        .replacen(
            "<FillChecking>ShowError</FillChecking>",
            "<FillChecking>Show&#69;rror</FillChecking>",
            1,
        );
    assert!(original.contains("For&#73;tem") && original.contains("Show&#69;rror"));
    let fixture = MetadataFixture::with_files(&[
        ("Configuration.xml", &config),
        ("Catalogs/Items.xml", &original),
    ]);
    for values in [
        json!({"Use": "ForItem"}),
        json!({"required": true}),
        json!({"Use": "ForItem", "required": true}),
    ] {
        let args = json!({"at": "main:Catalog.Items.TabularSection.Lines", "values": values});
        let (mut staged, effects) =
            plan_all_with_effects(&fixture, &[("tabularSection.set", args)]).unwrap();
        assert!(
            effects.events().is_empty(),
            "{values}: {:?}",
            effects.events()
        );
        assert!(staged.planned_changes().is_empty(), "{values}");
        let bytes = staged
            .read(Path::new("Catalogs/Items.xml"))
            .unwrap()
            .unwrap();
        assert_eq!(bytes, original.as_bytes(), "{values}");
    }
}
