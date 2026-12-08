use super::*;

/// rule: INV.SOURCE.TEMPLATE-CREATION-KINDS
/// rule: INV.SOURCE.BOUND-PREIMAGES
#[test]
fn external_template_operations_keep_the_registered_owner_and_resources() {
    let kinds = [
        ("NewSheet", "SpreadsheetDocument"),
        ("NewHtml", "HTMLDocument"),
        ("NewText", "TextDocument"),
        ("NewBinary", "BinaryData"),
        ("NewSchema", "DataCompositionSchema"),
    ];
    for (source_kind, tag, extension, owner) in EXTERNAL_ATTRIBUTE_CASES {
        let (directory, _) = external_attribute_fixture(source_kind, extension, owner);
        let root = directory.path().join("source");
        let before = files(&root);
        let mut mcp = McpProcess::start(directory.path());
        initialize_body_mcp(&mut mcp);
        let at = format!("seed:{tag}.{owner}");
        let can = view(&mut mcp, 2, &format!("{at}.Can.template.add"));
        assert_eq!(can["data"]["props"]["op"], "template.add", "{can:#}");
        let items: Vec<_> = kinds
            .iter()
            .map(|(name, kind)| json!({"name":name,"templateType":kind}))
            .collect();
        let add = json!({"at":at,"ops":[{"op":"template.add","args":{"items":items}}]});
        let preview = apply(&mut mcp, 3, add);
        let token = preview_token(&preview);
        let diff = mcp.completed_tool_call(call_tool(4, "unica.diff", token.clone()));
        assert_eq!(diff["ok"], true, "{diff:#}");
        assert_eq!(files(&root), before);
        let published = apply(&mut mcp, 5, token);
        assert_eq!(published["ok"], true, "{published:#}");
        let added = files(&root);
        assert_preview_files(&preview, &before, &added);
        for (path, bytes) in &before {
            if path != Path::new("alias.xml") {
                assert_eq!(&added[path], bytes, "{path:?}");
            }
        }
        for (i, (name, _)) in kinds.iter().enumerate() {
            let at = format!("{at}.Template.{name}");
            let id = 10 + i as u64 * 8;
            let node = view(&mut mcp, id, &at);
            assert_eq!(node["ok"], true, "{node:#}");
            let can = view(&mut mcp, id + 1, &format!("{at}.Can.template.set"));
            assert_eq!(can["data"]["props"]["op"], "template.set", "{can:#}");
            let snapshot = files(&root);
            let preview = apply(
                &mut mcp,
                id + 2,
                request(
                    &at,
                    "template.set",
                    json!({"comment":"new comment","synonym":"ru = 'Макет'"}),
                ),
            );
            let token = preview_token(&preview);
            assert_eq!(files(&root), snapshot);
            let published = apply(&mut mcp, id + 3, token);
            assert_eq!(published["ok"], true, "{published:#}");
            assert_preview_files(&preview, &snapshot, &files(&root));
            let mut expected = snapshot;
            let path = PathBuf::from(format!("alias/Templates/{name}.xml"));
            let edited = std::fs::read(root.join(&path)).unwrap();
            let text = std::str::from_utf8(&edited).unwrap();
            assert!(text.contains("<Comment>new comment</Comment>") && text.contains("Макет"));
            expected.insert(path, edited);
            assert_eq!(files(&root), expected);
            let can = view(&mut mcp, id + 4, &format!("{at}.Can.template.remove"));
            assert_eq!(can["data"]["props"]["op"], "template.remove", "{can:#}");
            let remove = json!({"at":at,"ops":[{"op":"template.remove","args":{}}]});
            let removal = apply(&mut mcp, id + 5, remove);
            let token = preview_token(&removal);
            assert_eq!(files(&root), expected);
            let published = apply(&mut mcp, id + 6, token);
            assert_eq!(published["ok"], true, "{published:#}");
            assert_preview_files(&removal, &expected, &files(&root));
            assert!(!root.join("alias/Templates").join(name).exists());
        }
        assert_eq!(files(&root), before);
    }
}

/// rule: INV.SOURCE.BOUND-PREIMAGES
#[test]
fn external_template_mutations_require_the_child_descriptor_and_an_unoccupied_payload() {
    let (kind, tag, extension, owner) = EXTERNAL_ATTRIBUTE_CASES[0];
    let (directory, _) = external_attribute_fixture(kind, extension, owner);
    let source = directory.path().join("source");
    let templates = source.join("alias/Templates");
    let occupied = templates.join("Occupied");
    std::fs::create_dir_all(&occupied).unwrap();
    std::fs::write(occupied.join("keep.bin"), b"unregistered resource").unwrap();
    let at = format!("seed:{tag}.{owner}");
    let mut mcp = McpProcess::start(directory.path());
    initialize_body_mcp(&mut mcp);
    let add = |name| json!({"at":at,"ops":[{"op":"template.add","args":{"items":[{"name":name,"templateType":"TextDocument"}]}}]});
    let before = files(&source);
    let denied = apply(&mut mcp, 2, add("Occupied"));
    assert_eq!(denied["ok"], false, "{denied:#}");
    assert!(denied["data"].get("executionToken").is_none());
    assert_eq!(files(&source), before);
    let preview = apply(&mut mcp, 3, add("Editable"));
    assert_eq!(apply(&mut mcp, 4, preview_token(&preview))["ok"], true);
    let child = format!("{at}.Template.Editable");
    let path = templates.join("Editable.xml");
    let original = std::fs::read_to_string(&path).unwrap();
    let decoy =
        "<!-- <Properties><Comment/></Properties> --><extra:Comment xmlns:extra=\"urn:keep\"/>";
    let annotated = original.replace("<Comment/>", &format!("{decoy}<Comment/>"));
    std::fs::write(&path, &annotated).unwrap();
    let preview = apply(
        &mut mcp,
        5,
        request(&child, "template.set", json!({"comment":"saved"})),
    );
    let token = preview_token(&preview);
    assert_eq!(apply(&mut mcp, 6, token)["ok"], true);
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        annotated.replace(
            &format!("{decoy}<Comment/>"),
            &format!("{decoy}<Comment>saved</Comment>")
        )
    );
    let snapshot = files(&source);
    let switch = |at: &str, kind: &str| request(at, "template.set", json!({"templateType":kind}));
    let denied = apply(
        &mut mcp,
        50,
        switch(&format!("{at}.Template.Notes"), "BinaryData"),
    );
    assert_eq!(denied["ok"], false, "{denied:#}");
    assert_eq!(files(&source), snapshot);
    let changed = apply(&mut mcp, 51, switch(&child, "BinaryData"));
    let token = preview_token(&changed);
    assert_eq!(apply(&mut mcp, 52, token)["ok"], true);
    let converted = std::fs::read_to_string(&path).unwrap();
    assert!(converted.contains("<TemplateType>BinaryData</TemplateType>"));
    assert!(converted.contains(decoy));
    for (index, damaged) in [
        original.replace("version=\"2.20\"", "version=\"2.19\""),
        original.replace("<Name>Editable</Name>", "<Name>Another</Name>"),
    ]
    .into_iter()
    .enumerate()
    {
        assert_ne!(damaged, original);
        std::fs::write(&path, damaged).unwrap();
        let snapshot = files(&source);
        let id = 7 + index as u64 * 4;
        for (offset, op, args) in [
            (0, "template.set", json!({"values":{"comment":"denied"}})),
            (2, "template.remove", json!({})),
        ] {
            let can = view(&mut mcp, id + offset, &format!("{child}.Can.{op}"));
            assert_eq!(can["ok"], false, "{can:#}");
            let result = apply(
                &mut mcp,
                id + offset + 1,
                json!({"at":child,"ops":[{"op":op,"args":args}]}),
            );
            assert_eq!(result["ok"], false, "{result:#}");
            assert!(result["data"].get("executionToken").is_none());
        }
        assert_eq!(files(&source), snapshot);
    }
}
/// rule: INV.SOURCE.EXTERNAL-ARTIFACT-WRITE
#[test]
fn external_template_add_uses_the_namespace_of_the_registration_container() {
    for (id, container) in [
        (2, "<md:ChildObjects/>"),
        (
            8,
            "<md:ChildObjects xmlns=\"urn:other\"><Template>Keep</Template></md:ChildObjects>",
        ),
    ] {
        let directory = source_fixture("EXTERNAL_DATA_PROCESSORS", true);
        let root = directory.path().join("source");
        let mut source = external_processor_descriptor().replace(
            "<MetaDataObject ",
            "<MetaDataObject xmlns:md=\"http://v8.1c.ru/8.3/MDClasses\" ",
        );
        source = source.replace("<ChildObjects/>", container);
        std::fs::write(root.join("alias.xml"), &source).unwrap();
        let at = "seed:ExternalDataProcessor.SyntheticProcessor";
        let mut mcp = McpProcess::start(directory.path());
        initialize_body_mcp(&mut mcp);
        let add = json!({"at":at,"ops":[{"op":"template.add","args":{"items":[{"name":"Registered","templateType":"TextDocument"}]}}]});
        let can = view(&mut mcp, id, &format!("{at}.Can.template.add"));
        assert_eq!(can["data"]["props"]["op"], "template.add", "{can:#}");
        let preview = apply(&mut mcp, id + 1, add);
        let token = preview_token(&preview);
        assert_eq!(
            std::fs::read_to_string(root.join("alias.xml")).unwrap(),
            source
        );
        let published = apply(&mut mcp, id + 2, token);
        assert_eq!(published["ok"], true, "{published:#}");
        let saved = std::fs::read_to_string(root.join("alias.xml")).unwrap();
        assert!(
            saved.contains("<md:Template>Registered</md:Template>")
                && saved.contains("</md:ChildObjects>"),
            "{saved}"
        );
        if container.contains("urn:other") {
            assert!(saved.contains("<Template>Keep</Template>"));
        }
        let node = view(&mut mcp, id + 3, &format!("{at}.Template.Registered"));
        assert_eq!(node["ok"], true, "{node:#}");
    }
}

/// rule: INV.SOURCE.EXTERNAL-ARTIFACT-WRITE
#[test]
fn external_report_preserves_or_clears_its_assigned_schema_by_identity() {
    let (kind, tag, ext, owner) = EXTERNAL_ATTRIBUTE_CASES[1];
    let qualified = format!("{tag}.{owner}.Template.MainSchema");
    for spelling in [
        &qualified,
        "Template.MainSchema",
        "4B1EB8C5-9F97-5D79-98F9-BF57AAE40ED1",
    ] {
        let (directory, original) = external_attribute_fixture(kind, ext, owner);
        let root = directory.path().join("source");
        let schema = root.join("alias/Templates/MainSchema/Ext/Template.xml");
        std::fs::remove_file(schema).unwrap();
        let original = original.replace(
            &format!("<MainDataCompositionSchema>{qualified}</MainDataCompositionSchema>"),
            &format!("<MainDataCompositionSchema>{spelling}</MainDataCompositionSchema>"),
        );
        std::fs::write(root.join("alias.xml"), &original).unwrap();
        let at = format!("seed:{qualified}");
        let before = files(&root);
        let mut mcp = McpProcess::start(directory.path());
        initialize_body_mcp(&mut mcp);
        let refused = apply(
            &mut mcp,
            2,
            request(&at, "template.set", json!({"templateType":"BinaryData"})),
        );
        assert_eq!(refused["ok"], false, "{refused:#}");
        assert!(refused["data"].get("executionToken").is_none());
        assert_eq!(files(&root), before);
        let preview = apply(
            &mut mcp,
            3,
            json!({"at":at,"ops":[{"op":"template.remove","args":{}}]}),
        );
        let token = preview_token(&preview);
        assert_eq!(files(&root), before);
        let published = apply(&mut mcp, 4, token);
        assert_eq!(published["ok"], true, "{published:#}");
        let parent = std::fs::read_to_string(root.join("alias.xml")).unwrap();
        assert!(parent.contains("<MainDataCompositionSchema/>"));
        assert!(!parent.contains("<Template>MainSchema</Template>"));
        assert!(!root.join("alias/Templates/MainSchema.xml").exists());
    }
}

fn assert_preview_files(
    preview: &Value,
    before: &BTreeMap<PathBuf, Vec<u8>>,
    after: &BTreeMap<PathBuf, Vec<u8>>,
) {
    let changed = before
        .keys()
        .chain(after.keys())
        .filter(|path| before.get(*path) != after.get(*path))
        .map(|path| {
            path.to_str()
                .unwrap()
                .replace(std::path::MAIN_SEPARATOR, "/")
        })
        .collect::<std::collections::BTreeSet<_>>();
    let expected = changed
        .iter()
        .map(|path| json!({"pathEncoding":"utf8","path":path}))
        .collect::<Vec<_>>();
    let previewed = preview["data"]["changedFiles"].as_array().unwrap();
    assert_eq!(previewed.len(), expected.len());
    for file in expected {
        assert!(
            previewed.contains(&file),
            "{file} missing from {previewed:?}"
        );
    }
}
