use super::*;

/// rule: INV.APP.APPLY-CHANGE-RESULT
#[test]
fn public_document_copy_keeps_the_original_ordinary_form_and_refuses_a_corrupt_body_before_writing()
{
    let seed = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/formats/platform_xml/2.22/document_copy/ordinary/source");
    let root = document_copy_fixture();
    let source = root.path().join("src");
    let doc = source.join("Documents/Orders");
    std::fs::copy(seed.join("Document.xml"), doc.with_extension("xml")).unwrap();
    let form = doc.join("Forms/ФормаДокумента");
    std::fs::create_dir_all(form.join("Ext")).unwrap();
    std::fs::copy(seed.join("Form.xml"), form.with_extension("xml")).unwrap();
    let body = form.join("Ext/Form.bin");
    let original = std::fs::read(seed.join("Form.bin")).unwrap();
    std::fs::write(&body, &original[..100]).unwrap();
    let mut mcp = McpProcess::start(root.path());
    initialize_body_mcp(&mut mcp);
    let corrupt = snapshot(&source);
    let refusal = plan_document_copy(&mut mcp, 2);
    assert_eq!(refusal["ok"], false, "{refusal:#}");
    assert_eq!(refusal["diagnostics"][0]["code"], "invalid_source");
    assert_eq!(snapshot(&source), corrupt);

    std::fs::write(&body, &original).unwrap();
    let before = snapshot(&source);
    let plan = plan_document_copy(&mut mcp, 3);
    assert_eq!(plan["ok"], true, "{plan:#}");
    assert_eq!(snapshot(&source), before);
    let result = execute(&mut mcp, 4, &plan);
    assert_metadata_event(&result);
    assert_eq!(result["changed"][0]["at"], "main:Document.OrdersCopy");
    assert_eq!(std::fs::read(&body).unwrap(), original);
    let target = source.join("Documents/OrdersCopy/Forms/ФормаДокумента/Ext/Form.bin");
    assert_ne!(std::fs::read(target).unwrap(), original);
    mcp.finish();
}
