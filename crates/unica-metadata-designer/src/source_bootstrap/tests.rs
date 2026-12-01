use super::*;
use roxmltree::Document;
use std::collections::BTreeMap;
use unica_source_designer::owner::MD_CLASSES_NS;

const CF: &str = include_str!("../../../../tests/fixtures/formats/platform_xml/2.20/empty_configuration/src/Configuration.xml");
const LANGUAGE: &str = include_str!("../../../../tests/fixtures/formats/platform_xml/2.20/empty_configuration/src/Languages/Русский.xml");
const INTERFACE: &str = include_str!("../../../../tests/fixtures/formats/platform_xml/2.20/empty_configuration/src/Ext/ClientApplicationInterface.xml");
const CFE: &str = include_str!(
    "../../../../tests/fixtures/acceptance/native-cfe-ownership-2.20/own/Configuration.xml"
);
const ADOPTED: &str = include_str!(
    "../../../../tests/fixtures/acceptance/native-cfe-ownership-2.20/own/Languages/Русский.xml"
);
const PROCESSOR: &str = include_str!("../../../../tests/fixtures/formats/platform_xml/2.20/external_artifacts/epf/SyntheticProcessor.xml");
const REPORT: &str = include_str!("../../../../tests/fixtures/formats/platform_xml/2.20/external_artifacts/erf/SyntheticReport.xml");
const XR: &str = "http://v8.1c.ru/8.3/xcf/readable";

/// rule: INV.SOURCE.WRITABLE-PROFILE
#[test]
fn configuration_matches_all_three_files_of_the_native_empty_configuration() {
    let mut ids = std::iter::once(Uuid::parse_str("829019ad-9973-4df8-bd04-63ec82ad0830").unwrap())
        .chain((1..=10).map(Uuid::from_u128));
    let files = emit("CorpusConfiguration", SourceRoot::Configuration, || {
        ids.next().unwrap()
    })
    .unwrap();
    assert_eq!(
        files,
        [
            ("Configuration.xml".to_owned(), CF.as_bytes().to_vec()),
            (
                "Languages/Русский.xml".to_owned(),
                LANGUAGE.as_bytes().to_vec()
            ),
            (
                "Ext/ClientApplicationInterface.xml".to_owned(),
                INTERFACE.as_bytes().to_vec()
            )
        ]
    );
    assert!(ids.next().is_none());
}

fn extension<'a>(
    configuration: &'a str,
    language: &'a str,
    purpose: ExtensionPurpose,
) -> SourceRoot<'a> {
    SourceRoot::Extension {
        base_configuration: configuration.as_bytes(),
        base_language: language.as_bytes(),
        name_prefix: "CorpusExtension_",
        purpose,
    }
}

#[test]
fn extension_matches_the_native_configuration_and_adopted_language() {
    let doc = Document::parse(CFE).unwrap();
    let owner = doc
        .descendants()
        .find(|n| n.has_tag_name((MD_CLASSES_NS, "Configuration")))
        .unwrap();
    let language = Document::parse(ADOPTED).unwrap();
    let language = language
        .descendants()
        .find(|n| n.has_tag_name((MD_CLASSES_NS, "Language")))
        .unwrap();
    let mut ids = owner
        .attribute("uuid")
        .into_iter()
        .chain(
            owner
                .descendants()
                .filter(|n| n.has_tag_name((XR, "ObjectId")))
                .map(|n| n.text().unwrap()),
        )
        .chain(language.attribute("uuid"))
        .map(|s| Uuid::parse_str(s).unwrap());
    let files: BTreeMap<_, _> = emit(
        "CorpusExtension",
        extension(CF, LANGUAGE, ExtensionPurpose::Customization),
        || ids.next().unwrap(),
    )
    .unwrap()
    .into_iter()
    .collect();
    let empty = CFE.replace("Corpus extension", "CorpusExtension").replace(
        "\r\n\t\t\t<CommonModule>CorpusExtension_OwnProbe</CommonModule>",
        "",
    );
    assert_eq!(files.len(), 2);
    assert_eq!(files["Configuration.xml"], empty.as_bytes());
    assert_eq!(files["Languages/Русский.xml"], ADOPTED.as_bytes());
    assert!(ids.next().is_none());
}

#[test]
fn extension_inherits_the_selected_main_configuration_and_language() {
    // A parent's own CompatibilityMode may differ from its extension mode.
    let cf = CF
        .replace("Русский", "English")
        .replace(
            "<CompatibilityMode>Version8_3_27",
            "<CompatibilityMode>Version8_3_16",
        )
        .replace("TaxiEnableVersion8_2", "Taxi");
    let language = LANGUAGE
        .replace("Русский", "English")
        .replace(">ru<", ">en<");
    assert_eq!(base_language_name(cf.as_bytes()).unwrap(), "English");
    for (purpose, expected) in [
        (ExtensionPurpose::Patch, "Patch"),
        (ExtensionPurpose::AddOn, "AddOn"),
    ] {
        let files: BTreeMap<_, _> = emit("Patch", extension(&cf, &language, purpose), Uuid::new_v4)
            .unwrap()
            .into_iter()
            .collect();
        let root = std::str::from_utf8(&files["Configuration.xml"]).unwrap();
        let doc = Document::parse(root).unwrap();
        let property = |key| {
            doc.descendants()
                .find(|n| n.has_tag_name((MD_CLASSES_NS, key)))
                .unwrap()
                .text()
                .unwrap()
        };
        assert_eq!(property("ConfigurationExtensionPurpose"), expected);
        assert_eq!(
            property("ConfigurationExtensionCompatibilityMode"),
            "Version8_3_16"
        );
        assert_eq!(property("InterfaceCompatibilityMode"), "Taxi");
        assert_eq!(property("DefaultLanguage"), "Language.English");
        let adopted = std::str::from_utf8(&files["Languages/English.xml"]).unwrap();
        assert!(adopted.contains("<LanguageCode>en</LanguageCode>"));
    }
}

#[test]
fn extension_requires_the_exact_profile_main_owner_and_registered_language() {
    for invalid in [
        CF.replace("version=\"2.20\"", "version=\"2.21\""),
        CF.replace("version=\"2.20\"", "version=\"2.&#50;0\""),
        CF.replace("<Language>Русский</Language>", "<Language>Other</Language>"),
        CF.replace("Language.Русский", "Language.../Outside"),
        CF.replace(
            "<ChildObjects>",
            "<ChildObjects><Language>Русский</Language>",
        ),
        CFE.to_owned(),
    ] {
        assert!(base_language_name(invalid.as_bytes()).is_err());
    }
    for invalid in [
        LANGUAGE.replace("version=\"2.20\"", "version=\"2.21\""),
        LANGUAGE.replace("<Name>Русский", "<Name>Other"),
        ADOPTED.to_owned(),
        LANGUAGE.replace(
            "00000000-0000-0000-0000-000000000001",
            "00000000-0000-0000-0000-000000000000",
        ),
        LANGUAGE.replace(
            "<LanguageCode>",
            "<LanguageCode>unused</LanguageCode><LanguageCode>",
        ),
    ] {
        assert!(emit(
            "Ext",
            extension(CF, &invalid, ExtensionPurpose::Patch),
            Uuid::new_v4
        )
        .is_err());
    }
}

#[test]
fn external_descriptor_preserves_the_native_class_type_and_property_order() {
    for (name, kind, native, tag) in [
        (
            "SyntheticProcessor",
            ExternalSourceKind::Processor,
            PROCESSOR,
            "ExternalDataProcessor",
        ),
        (
            "SyntheticReport",
            ExternalSourceKind::Report,
            REPORT,
            "ExternalReport",
        ),
    ] {
        let expected = Document::parse(native).unwrap();
        let owner = expected
            .descendants()
            .find(|n| n.has_tag_name((MD_CLASSES_NS, tag)))
            .unwrap();
        let mut ids = owner
            .attribute("uuid")
            .into_iter()
            .chain(
                owner
                    .descendants()
                    .filter(|n| {
                        n.tag_name().namespace() == Some(XR)
                            && matches!(n.tag_name().name(), "ObjectId" | "TypeId" | "ValueId")
                    })
                    .map(|n| n.text().unwrap()),
            )
            .map(|s| Uuid::parse_str(s).unwrap());
        let files = emit(
            name,
            SourceRoot::External {
                kind,
                form_name: None,
            },
            || ids.next().unwrap(),
        )
        .unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].0, format!("{name}.xml"));
        let source = std::str::from_utf8(&files[0].1).unwrap();
        let doc = Document::parse(source).unwrap();
        assert_eq!(doc.root_element().attribute("version"), Some("2.20"));
        assert_eq!(
            source.split("<Properties>").next(),
            native.split("<Properties>").next()
        );
        let children = |node: roxmltree::Node<'_, '_>| {
            node.children()
                .filter(roxmltree::Node::is_element)
                .map(|n| n.tag_name().name().to_owned())
                .collect::<Vec<_>>()
        };
        let properties = doc
            .descendants()
            .find(|n| n.has_tag_name((MD_CLASSES_NS, "Properties")))
            .unwrap();
        assert_eq!(
            children(properties),
            children(
                owner
                    .children()
                    .find(|n| n.has_tag_name((MD_CLASSES_NS, "Properties")))
                    .unwrap()
            )
        );
        assert!(properties
            .children()
            .filter(roxmltree::Node::is_element)
            .all(|n| n.has_tag_name((MD_CLASSES_NS, "Name")) || !n.has_children()));
        assert!(doc
            .descendants()
            .any(|n| n.has_tag_name((MD_CLASSES_NS, "ChildObjects")) && !n.has_children()));
    }
}

#[test]
fn invalid_file_names_do_not_produce_descriptors() {
    for name in ["..", "x/y", "NUL", "com2", "Lpt9"] {
        assert!(emit(
            name,
            SourceRoot::External {
                kind: ExternalSourceKind::Report,
                form_name: None
            },
            Uuid::new_v4
        )
        .is_err());
        assert!(emit(
            "TestReport",
            SourceRoot::External {
                kind: ExternalSourceKind::Report,
                form_name: Some(name)
            },
            Uuid::new_v4
        )
        .is_err());
    }
}

#[test]
fn default_form_changes_only_its_reference_and_registration() {
    for kind in [ExternalSourceKind::Processor, ExternalSourceKind::Report] {
        let emit_descriptor = |form_name| {
            let mut ids = (1..=4).map(Uuid::from_u128);
            let files = emit("Corpus", SourceRoot::External { kind, form_name }, || {
                ids.next().unwrap()
            })
            .unwrap();
            String::from_utf8(files.into_iter().next().unwrap().1).unwrap()
        };
        let descriptor = emit_descriptor(None);
        let tag = anchor(kind.source_set()).as_str();
        let expected = descriptor
            .replace(
                "<DefaultForm/>",
                &format!("<DefaultForm>{tag}.Corpus.Form.Первая</DefaultForm>"),
            )
            .replace(
                "<ChildObjects/>",
                "<ChildObjects>\r\n\t\t\t<Form>Первая</Form>\r\n\t\t</ChildObjects>",
            );
        assert_eq!(emit_descriptor(Some("Первая")), expected);
    }
}
