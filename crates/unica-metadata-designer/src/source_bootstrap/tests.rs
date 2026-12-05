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
    let empty = CFE.replace(
        "\r\n\t\t\t<CommonModule>CorpusExtension_OwnProbe</CommonModule>",
        "",
    );
    assert_native_extension(CF, LANGUAGE, &empty, ADOPTED);
}

/// rule: INV.SOURCE.WRITABLE-PROFILE
#[test]
fn extension_matches_the_native_descriptors_of_each_newer_writable_dialect() {
    for (base, language, configuration, adopted) in [
        (
            include_str!("../../../../tests/fixtures/formats/platform_xml/2.21/empty_configuration/src/Configuration.xml"),
            include_str!("../../../../tests/fixtures/formats/platform_xml/2.21/empty_configuration/src/Languages/Русский.xml"),
            include_str!("../../../../tests/fixtures/formats/platform_xml/2.21/empty_extension/ext/Configuration.xml"),
            include_str!("../../../../tests/fixtures/formats/platform_xml/2.21/empty_extension/ext/Languages/Русский.xml"),
        ),
        (
            include_str!("../../../../tests/fixtures/formats/platform_xml/2.22/empty_configuration/src/Configuration.xml"),
            include_str!("../../../../tests/fixtures/formats/platform_xml/2.22/empty_configuration/src/Languages/Русский.xml"),
            include_str!("../../../../tests/fixtures/formats/platform_xml/2.22/empty_extension/ext/Configuration.xml"),
            include_str!("../../../../tests/fixtures/formats/platform_xml/2.22/empty_extension/ext/Languages/Русский.xml"),
        ),
    ] {
        assert_native_extension(base, language, configuration, adopted);
    }
}

fn assert_native_extension(base: &str, base_language: &str, configuration: &str, adopted: &str) {
    let doc = Document::parse(configuration).unwrap();
    let owner = doc
        .descendants()
        .find(|n| n.has_tag_name((MD_CLASSES_NS, "Configuration")))
        .unwrap();
    let language = Document::parse(adopted).unwrap();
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
        extension(base, base_language, ExtensionPurpose::Customization),
        || ids.next().unwrap(),
    )
    .unwrap()
    .into_iter()
    .collect();
    assert_eq!(files.len(), 2);
    let configuration = configuration.replace("Corpus extension", "CorpusExtension");
    assert_eq!(
        std::str::from_utf8(&files["Configuration.xml"]).unwrap(),
        configuration
    );
    assert_eq!(
        std::str::from_utf8(&files["Languages/Русский.xml"]).unwrap(),
        adopted
    );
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
        CF.replace("version=\"2.20\"", "version=\"2.19\""),
        CF.replace("version=\"2.20\"", "version=\"2.23\""),
        CF.replace("version=\"2.20\"", "version=\"2.20.0\""),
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
        LANGUAGE.replace("version=\"2.20\"", "version=\"2.&#50;0\""),
        LANGUAGE.replace(MD_CLASSES_NS, "http://example.org/foreign"),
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
fn extension_inherits_the_modes_of_its_base_dialect() {
    let base = CF
        .replace("version=\"2.20\"", "version=\"2.22\"")
        .replace(
            "<CompatibilityMode>Version8_3_27",
            "<CompatibilityMode>Version8_5_4",
        )
        .replace("TaxiEnableVersion8_2", "Version8_5");
    let language = LANGUAGE.replace("version=\"2.20\"", "version=\"2.22\"");
    let files = emit(
        "Ext",
        extension(&base, &language, ExtensionPurpose::Patch),
        Uuid::new_v4,
    )
    .unwrap();
    let configuration = std::str::from_utf8(&files[0].1).unwrap();
    assert!(configuration.contains(
        "<ConfigurationExtensionCompatibilityMode>Version8_5_4</ConfigurationExtensionCompatibilityMode>"
    ));
    assert!(configuration
        .contains("<InterfaceCompatibilityMode>Version8_5</InterfaceCompatibilityMode>"));
    assert!(emit(
        "Ext",
        extension(
            &base.replace("version=\"2.22\"", "version=\"2.21\""),
            &language.replace("version=\"2.22\"", "version=\"2.21\""),
            ExtensionPurpose::Patch,
        ),
        Uuid::new_v4,
    )
    .is_err());
}

/// rule: INV.SOURCE.PROFILE-CAPABILITIES
#[test]
fn extension_preserves_the_taxi_transition_mode_on_8_5_and_refuses_it_on_8_3() {
    for (format, supported) in [("2.20", false), ("2.21", true), ("2.22", true)] {
        let version = format!("version=\"{format}\"");
        let base = CF
            .replace("version=\"2.20\"", &version)
            .replace("TaxiEnableVersion8_2", "TaxiEnableVersion8_5");
        let language = LANGUAGE.replace("version=\"2.20\"", &version);
        let result = emit(
            "Ext",
            extension(&base, &language, ExtensionPurpose::Patch),
            Uuid::new_v4,
        );
        if supported {
            let files = result.unwrap();
            let configuration = std::str::from_utf8(&files[0].1).unwrap();
            assert!(configuration.contains(
                "<InterfaceCompatibilityMode>TaxiEnableVersion8_5</InterfaceCompatibilityMode>"
            ));
        } else {
            assert_eq!(
                result.unwrap_err(),
                "unsupported InterfaceCompatibilityMode in the base configuration"
            );
        }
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
        let files = emit(name, SourceRoot::External(kind), || ids.next().unwrap()).unwrap();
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
            SourceRoot::External(ExternalSourceKind::Report),
            Uuid::new_v4
        )
        .is_err());
    }
}
