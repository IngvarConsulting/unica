use super::*;

#[test]
fn an_object_descriptor_gives_its_attributes_and_sections_with_columns() {
    let descriptor = r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Catalog uuid="1"><Properties><Name>Items</Name></Properties><ChildObjects><Attribute uuid="2"><Properties><Name>Article</Name></Properties></Attribute><TabularSection uuid="3"><Properties><Name>Barcodes</Name></Properties><ChildObjects><Attribute uuid="4"><Properties><Name>Barcode</Name></Properties></Attribute></ChildObjects></TabularSection></ChildObjects></Catalog></MetaDataObject>"#;
    assert_eq!(
        object_members(descriptor.as_bytes()),
        Some(ObjectMembers {
            attribute_types: Default::default(),
            tabular_column_types: Default::default(),
            attributes: vec!["Article".to_owned()],
            tabular_sections: vec![("Barcodes".to_owned(), vec!["Barcode".to_owned()])],
        })
    );
}

#[test]
fn an_object_or_form_module_names_its_owner_and_another_module_none() {
    assert_eq!(
        module_owner("main:Catalog.Items.Module.Object"),
        Some(ModuleOwner {
            kind: "Catalog".to_owned(),
            name: "Items".to_owned(),
            form: false,
        })
    );
    assert!(
        module_owner("main:Catalog.Items.Form.Item.Module.Form").is_some_and(|owner| owner.form)
    );
    assert_eq!(module_owner("main:CommonModule.Main"), None);
}

#[test]
fn only_a_common_module_document_supplies_the_caller_name() {
    assert_eq!(
        caller_common_module_name("main:CommonModule.Service").as_deref(),
        Some("Service")
    );
    for at in [
        "main:Catalog.Service.Module.Object",
        "main:CommonForm.Service.Module.Form",
        "main:CommonModule.Service.Method.Run",
    ] {
        assert_eq!(caller_common_module_name(at), None, "{at}");
    }
}

#[test]
fn common_module_flags_preserve_absence_false_and_independent_facts() {
    let descriptor = br#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><CommonModule uuid="11111111-1111-4111-8111-111111111111"><Properties><Name>Shared</Name><Server>true</Server><ClientManagedApplication>false</ClientManagedApplication><ServerCall>false</ServerCall></Properties></CommonModule></MetaDataObject>"#;
    let missed = Cell::new(false);
    let flags = read_common_module_flags("sHaReD", descriptor, &missed).unwrap();
    assert_eq!(flags.server, Some(true));
    assert_eq!(flags.server_call, Some(false));
    assert_eq!(flags.client_managed_application, Some(false));
    assert_eq!(flags.client_ordinary_application, None);
    assert_eq!(flags.external_connection, None);
    assert!(!missed.get());
    let damaged = std::str::from_utf8(descriptor)
        .unwrap()
        .replace("<ServerCall>false", "<ServerCall>broken");
    let partial = read_common_module_flags("Shared", damaged.as_bytes(), &missed).unwrap();
    assert_eq!(partial.server, Some(true));
    assert_eq!(partial.server_call, None);
    assert!(missed.replace(false));
    assert!(read_common_module_flags("Other", descriptor, &missed).is_none());
    assert!(missed.get());
}
