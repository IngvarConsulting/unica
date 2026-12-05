use super::{write, RealReaderFixture, ViewRequest};
use serde_json::json;
use unica_workspace::test_support::tree_snapshot;

const MODULE_AT: &str = "main:HTTPService.ExternalAPI.Module.HTTPService";
const OPERATION: &str = "main:HTTPService.ExternalAPI.URLTemplate.Metrics.Method.Get";

fn assert_no_reverse_http_binding(fixture: &RealReaderFixture, name: &str) {
    let result = fixture
        .view_service()
        .view(ViewRequest::new(&format!("{MODULE_AT}.Method.{name}")).unwrap());
    assert!(result.ok, "{result:?}");
    assert!(result.data.unwrap()["props"].get("handles").is_none());
}

/// rule: INV.SOURCE.SERVICE-SEQUENCES-ARE-BRANCHES
#[test]
fn http_service_handler_collection_and_detail_open_the_bound_procedure() {
    let fixture = RealReaderFixture::new();
    write(
        &fixture
            .source
            .join("HTTPServices/ExternalAPI/Ext/Module.bsl"),
        "Procedure MetricsGet(Payload) Export\nEndProcedure\n",
    );
    let before = tree_snapshot(&fixture.source);
    let service = fixture.view_service();
    let collection = service
        .view(ViewRequest::new("main:HTTPService.ExternalAPI.URLTemplate.Metrics.Method").unwrap());
    assert!(collection.ok, "{collection:?}");
    let item = &collection.data.as_ref().unwrap()["items"][0];
    let detail = service.view(
        ViewRequest::new("main:HTTPService.ExternalAPI.URLTemplate.Metrics.Method.Get").unwrap(),
    );
    assert!(detail.ok, "{detail:?}");
    let detail = detail.data.unwrap();
    let target = detail["props"]["implementationAt"]
        .as_str()
        .expect("HTTP method needs an openable procedure address");
    assert_eq!(
        target,
        "main:HTTPService.ExternalAPI.Module.HTTPService.Method.MetricsGet"
    );
    assert_eq!(item["props"]["implementationAt"], target);
    let method = service.view(ViewRequest::new(target).unwrap());
    assert!(method.ok, "{method:?}");
    let method = method.data.unwrap();
    assert_eq!(method["kind"], "Method");
    let handle = json!({
        "owner": "httpMethod",
        "event": "Request",
        "at": OPERATION,
        "binding": "property",
    });
    assert_eq!(method["props"]["handles"], json!([handle]));
    let binding_at = method["branches"][1]["at"].as_str().unwrap();
    assert_eq!(binding_at, format!("{target}.Binding"));
    assert_eq!(method["branches"][1]["count"], 1);
    let binding = service.view(ViewRequest::new(binding_at).unwrap());
    assert!(binding.ok, "{binding:?}");
    assert_eq!(
        binding.data.unwrap()["items"],
        json!([{
            "at": OPERATION, "kind": "Method", "owner": "httpMethod",
            "event": "Request", "binding": "property"
        }])
    );
    assert_eq!(detail["props"]["handler"], "MetricsGet");
    assert_eq!(tree_snapshot(&fixture.source), before);
}

#[test]
fn http_service_handler_does_not_link_missing_or_ambiguous_methods() {
    for (text, ambiguous) in [
        ("", false),
        (
            "Procedure Other()
EndProcedure
",
            false,
        ),
        (
            "Procedure MetricsGet(
",
            false,
        ),
        (
            "Procedure MetricsGet()
EndProcedure
Procedure metricsget()
EndProcedure
",
            true,
        ),
    ] {
        let fixture = RealReaderFixture::new();
        write(
            &fixture
                .source
                .join("HTTPServices/ExternalAPI/Ext/Module.bsl"),
            text,
        );
        let result = fixture.view_service().view(
            ViewRequest::new("main:HTTPService.ExternalAPI.URLTemplate.Metrics.Method.Get")
                .unwrap(),
        );
        assert!(result.ok, "{result:?}");
        assert!(result.data.unwrap()["props"]["implementationAt"].is_null());
        if ambiguous {
            assert_no_reverse_http_binding(&fixture, "MetricsGet");
            assert_no_reverse_http_binding(&fixture, "metricsget");
        }
    }
}

#[test]
fn http_service_handler_refuses_ambiguous_raw_method_names() {
    for second_name in ["Get", "get"] {
        let fixture = RealReaderFixture::new();
        let path = fixture.source.join("HTTPServices/ExternalAPI.xml");
        let xml = std::fs::read_to_string(&path)
            .unwrap()
            .replace("MetricsGet", "First");
        let start = xml.find("<Method ").unwrap();
        let end = xml[start..].find("</Method>").unwrap() + start + "</Method>".len();
        let second = xml[start..end]
            .replace("First", "Second")
            .replace("<Name>Get</Name>", &format!("<Name>{second_name}</Name>"))
            .replace("555555555557", "555555555559");
        write(&path, &format!("{}{}{}", &xml[..end], second, &xml[end..]));
        write(
            &fixture
                .source
                .join("HTTPServices/ExternalAPI/Ext/Module.bsl"),
            "Procedure First() Export\nEndProcedure\nProcedure Second() Export\nEndProcedure\n",
        );
        let service = fixture.view_service();
        for at in [
            "main:HTTPService.ExternalAPI.URLTemplate.Metrics.Method",
            "main:HTTPService.ExternalAPI.URLTemplate.Metrics.Method.Get",
        ] {
            let result = service.view(ViewRequest::new(at).unwrap());
            assert!(result.ok, "{result:?}");
            let data = result.data.unwrap();
            let rows = data
                .get("items")
                .and_then(|items| items.as_array())
                .cloned()
                .unwrap_or_else(|| vec![data]);
            for row in rows {
                assert!(row["props"]["implementationAt"].is_null(), "{row}");
                assert!(!row["limits"].as_array().unwrap().is_empty());
            }
        }
        assert_no_reverse_http_binding(&fixture, "First");
        assert_no_reverse_http_binding(&fixture, "Second");
    }
}

#[test]
fn http_service_handler_refuses_ambiguous_raw_template_names() {
    for second_name in ["Metrics", "metrics"] {
        let fixture = RealReaderFixture::new();
        let path = fixture.source.join("HTTPServices/ExternalAPI.xml");
        let xml = std::fs::read_to_string(&path)
            .unwrap()
            .replace("MetricsGet", "First");
        let start = xml.find("<URLTemplate ").unwrap();
        let end = xml[start..].find("</URLTemplate>").unwrap() + start + "</URLTemplate>".len();
        let second = xml[start..end]
            .replace(
                "<Name>Metrics</Name>",
                &format!("<Name>{second_name}</Name>"),
            )
            .replace("<Name>Get</Name>", "<Name>Post</Name>")
            .replace("First", "Second")
            .replace("555555555556", "555555555558")
            .replace("555555555557", "555555555559");
        write(&path, &format!("{}{}{}", &xml[..end], second, &xml[end..]));
        write(
            &fixture
                .source
                .join("HTTPServices/ExternalAPI/Ext/Module.bsl"),
            "Procedure First() Export\nEndProcedure\nProcedure Second() Export\nEndProcedure\n",
        );
        let service = fixture.view_service();
        for at in [
            "main:HTTPService.ExternalAPI.URLTemplate.Metrics.Method",
            "main:HTTPService.ExternalAPI.URLTemplate.Metrics.Method.Get",
        ] {
            let result = service.view(ViewRequest::new(at).unwrap());
            assert!(result.ok, "{result:?}");
            let data = result.data.unwrap();
            let rows = data
                .get("items")
                .and_then(|items| items.as_array())
                .cloned()
                .unwrap_or_else(|| vec![data]);
            assert!(!rows.is_empty());
            for row in rows {
                assert!(row["props"]["implementationAt"].is_null(), "{row}");
                assert!(!row["limits"].as_array().unwrap().is_empty());
            }
        }
        assert_no_reverse_http_binding(&fixture, "First");
        assert_no_reverse_http_binding(&fixture, "Second");
    }
}

#[test]
fn http_routes_sharing_a_handler_open_the_same_method() {
    let fixture = RealReaderFixture::new();
    let path = fixture.source.join("HTTPServices/ExternalAPI.xml");
    let xml = std::fs::read_to_string(&path).unwrap();
    let start = xml.find("<URLTemplate ").unwrap();
    let end = xml.find("</URLTemplate>").unwrap() + "</URLTemplate>".len();
    let second = xml[start..end]
        .replace("<Name>Metrics</Name>", "<Name>Second</Name>")
        .replace("555555555556", "555555555558")
        .replace("555555555557", "555555555559");
    write(&path, &format!("{}{}{}", &xml[..end], second, &xml[end..]));
    write(
        &fixture
            .source
            .join("HTTPServices/ExternalAPI/Ext/Module.bsl"),
        "Procedure MetricsGet(Request) Export\nEndProcedure\n",
    );
    let service = fixture.view_service();
    let targets = ["Metrics", "Second"].map(|name| {
        let result = service.view(
            ViewRequest::new(&format!(
                "main:HTTPService.ExternalAPI.URLTemplate.{name}.Method.Get"
            ))
            .unwrap(),
        );
        assert!(result.ok, "{result:?}");
        result.data.unwrap()["props"]["implementationAt"].clone()
    });
    assert_eq!(
        targets[0],
        "main:HTTPService.ExternalAPI.Module.HTTPService.Method.MetricsGet"
    );
    assert_eq!(targets[0], targets[1]);
}

/// rule: INV.SOURCE.SERVICE-SEQUENCES-ARE-BRANCHES
#[test]
fn reverse_http_binding_tracks_the_descriptor_without_a_change_to_bsl() {
    let fixture = RealReaderFixture::new();
    let descriptor = fixture.source.join("HTTPServices/ExternalAPI.xml");
    let xml = std::fs::read_to_string(&descriptor)
        .unwrap()
        .replace("MetricsGet", "metricsget");
    let module = fixture
        .source
        .join("HTTPServices/ExternalAPI/Ext/Module.bsl");
    let text = "Procedure MetricsGet()
EndProcedure
Procedure SecondGet()
EndProcedure
";
    write(&module, text);
    write(&descriptor, &xml);
    let method_at = |name| format!("{MODULE_AT}.Method.{name}");
    let find_handle = |name| {
        let reply = fixture
            .view_service()
            .view(ViewRequest::new(&method_at(name)).unwrap());
        assert!(reply.ok, "{reply:?}");
        reply.data.unwrap()["props"]["handles"][0]["at"].clone()
    };
    assert_eq!(find_handle("MetricsGet"), OPERATION);
    assert_no_reverse_http_binding(&fixture, "SecondGet");

    let new_handler = xml.replace(
        "<Handler>metricsget</Handler>",
        "<Handler>SecondGet</Handler>",
    );
    assert_ne!(new_handler, xml);
    write(&descriptor, &new_handler);
    assert_eq!(find_handle("SecondGet"), OPERATION);
    assert_no_reverse_http_binding(&fixture, "MetricsGet");
    let new_target = fixture
        .view_service()
        .view(ViewRequest::new(OPERATION).unwrap());
    assert!(new_target.ok, "{new_target:?}");
    assert_eq!(
        new_target.data.unwrap()["props"]["implementationAt"],
        method_at("SecondGet")
    );

    let invalid_verb = new_handler.replace(
        "<HTTPMethod>GET</HTTPMethod>",
        "<HTTPMethod>Typo</HTTPMethod>",
    );
    assert_ne!(invalid_verb, new_handler);
    write(&descriptor, &invalid_verb);
    assert_no_reverse_http_binding(&fixture, "SecondGet");
    let body_at = format!("{}.Body", method_at("SecondGet"));
    let body = fixture
        .view_service()
        .view(ViewRequest::new(&body_at).unwrap());
    assert!(body.ok, "{body:?}");
    assert_eq!(
        body.source_text.as_deref(),
        Some(
            "Procedure SecondGet()
EndProcedure
"
        )
    );
    assert_eq!(std::fs::read_to_string(module).unwrap(), text);
}

/// rule: INV.SOURCE.SERVICE-SEQUENCES-ARE-BRANCHES
#[test]
fn http_handler_with_many_routes_keeps_a_pageable_binding_branch() {
    let fixture = RealReaderFixture::new();
    let resource = fixture.source.join("HTTPServices/ExternalAPI.xml");
    let xml = std::fs::read_to_string(&resource).unwrap();
    let start = xml.find("<URLTemplate ").unwrap();
    let end = xml[start..].find("</URLTemplate>").unwrap() + start + "</URLTemplate>".len();
    let names = (1..=24).map(|i| format!("Route{i:02}")).collect::<Vec<_>>();
    let templates = names
        .iter()
        .enumerate()
        .fold(String::new(), |mut list, (i, name)| {
            let template = xml[start..end]
                .replace("<Name>Metrics</Name>", &format!("<Name>{name}</Name>"))
                .replace("/v1/kpi/", &format!("/v1/{name}/"))
                .replace("555555555556", &format!("{:012x}", 2 * i + 1))
                .replace("555555555557", &format!("{:012x}", 2 * i + 2));
            list.push_str(&template);
            list
        });
    write(
        &resource,
        &format!("{}{}{}", &xml[..start], templates, &xml[end..]),
    );
    write(
        &fixture
            .source
            .join("HTTPServices/ExternalAPI/Ext/Module.bsl"),
        "Procedure MetricsGet(Request)
EndProcedure
",
    );

    let service = fixture.view_service();
    let handler =
        service.view(ViewRequest::new(&format!("{MODULE_AT}.Method.MetricsGet")).unwrap());
    assert!(handler.ok, "{handler:?}");
    let data = handler.data.unwrap();
    let binding = data["branches"][1]["at"].as_str().unwrap();
    assert_eq!(binding, format!("{MODULE_AT}.Method.MetricsGet.Binding"));
    assert_eq!(data["branches"][1]["count"], 24);
    assert!(data["props"].get("handles").is_none());
    assert!(data["limits"][0].as_str().unwrap().contains(binding));

    let mut request = ViewRequest::new(binding).unwrap().with_limit(5).unwrap();
    let mut targets = Vec::new();
    for page_size in [5, 5, 5, 5, 4] {
        let page = service.view(request.clone());
        assert!(page.ok, "{page:?}");
        let data = page.data.unwrap();
        assert_eq!(data["total"], 24);
        let items = data["items"].as_array().unwrap();
        assert_eq!(items.len(), page_size);
        targets.extend(
            items
                .iter()
                .map(|row| row["at"].as_str().unwrap().to_string()),
        );
        match page.cursor {
            Some(cursor) => {
                assert_eq!(page_size, 5);
                request = request.with_cursor(cursor);
            }
            None => {
                assert_eq!(page_size, 4);
                break;
            }
        }
    }
    assert_eq!(
        targets,
        names
            .iter()
            .map(|name| format!("main:HTTPService.ExternalAPI.URLTemplate.{name}.Method.Get"))
            .collect::<Vec<_>>()
    );
}
