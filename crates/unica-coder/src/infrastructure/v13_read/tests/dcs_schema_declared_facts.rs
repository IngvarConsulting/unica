use super::*;
use serde_json::Value;

const SCHEMA: &str = "main:Report.ParityReport.Template.MainSchema";

fn schema(fields: &str, members: &str) -> RealReaderFixture {
    let fixture = RealReaderFixture::new();
    let path = fixture
        .source
        .join("Reports/ParityReport/Templates/MainSchema/Ext/Template.xml");
    write(
        &path,
        &format!(
            r#"<DataCompositionSchema xmlns="http://v8.1c.ru/8.1/data-composition-system/schema"
      xmlns:c="http://v8.1c.ru/8.1/data-composition-system/common"
      xmlns:k="http://v8.1c.ru/8.1/data-composition-system/core"
      xmlns:d="http://v8.1c.ru/8.1/data/core" xmlns:bad="urn:foreign"
      xmlns:x="http://www.w3.org/2001/XMLSchema-instance" xmlns:n="http://www.w3.org/2001/XMLSchema">
      <dataSet x:type="DataSetQuery"><name>MainData</name>{fields}</dataSet>{members}
    </DataCompositionSchema>"#
        ),
    );
    fixture
}

fn read(fixture: &RealReaderFixture, at: &str) -> Value {
    let response = fixture.view_service().view(ViewRequest::new(at).unwrap());
    assert!(response.ok, "{at}: {:?}", refusal_codes(&response));
    response.data.unwrap()
}

fn both(fixture: &RealReaderFixture, suffix: &str) -> [Value; 2] {
    let page = read(fixture, &format!("{SCHEMA}.{suffix}"));
    let item = &page["items"][0];
    let detail = read(fixture, item["at"].as_str().unwrap());
    assert_eq!(item["props"], detail["props"]);
    [item.clone(), detail]
}

#[test]
fn broken_declarations_are_local_and_never_introduce_foreign_keys() {
    let fixture = schema(
        r#"<field><dataPath>A.B</dataPath><field>A</field>
         <role><c:dimension>wrong</c:dimension><c:ignoreNullValues>false</c:ignoreNullValues>
         <bad:periodType>Main</bad:periodType><c:extra>unexpected</c:extra></role>
         <valueType><d:Type>bad:CatalogRef.Segments</d:Type></valueType>
         <attributeUseRestriction><field>true</field><field>false</field></attributeUseRestriction>
         <inputParameters><k:item><k:parameter>P</k:parameter><k:value x:type="bad:ChoiceParameters"/></k:item></inputParameters>
        </field>"#,
        r#"<calculatedField><dataPath>C</dataPath><expression>E</expression>
         <useRestriction><bad:field>true</bad:field><condition>false</condition></useRestriction></calculatedField>
         <parameter><name>P</name><use>Always</use><use>Auto</use>
           <availableValue><value x:type="bad:boolean">false</value></availableValue>
           <availableValue><value x:type="n:decimal">1.123456789012345678901234</value></availableValue>
           <availableValue><value x:type="n:boolean">true</value></availableValue>
         </parameter>"#,
    );
    for node in both(&fixture, "DataSet.MainData.Field") {
        assert!(node["at"].as_str().unwrap().ends_with(r".A\.B"));
        assert_eq!(
            node["props"],
            json!({"field":"A","role":{"ignoreNullValues":false}})
        );
        for key in ["role", "type", "attributeUseRestriction", "inputParameters"] {
            assert!(node["limits"].to_string().contains(key), "{node}");
        }
    }
    for node in both(&fixture, "CalculatedField") {
        assert_eq!(
            node["props"],
            json!({"expression":"E","useRestriction":{"condition":false}})
        );
        assert!(node["limits"].to_string().contains("useRestriction"));
    }
    for suffix in ["Parameter", "DataSet.MainData.Parameter"] {
        for node in both(&fixture, suffix) {
            assert!(node["props"].get("use").is_none());
            assert_eq!(
                node["props"]["availableValues"],
                json!([{"value":true,"valueType":"xs:boolean"}])
            );
            for key in ["use", "availableValues"] {
                assert!(node["limits"].to_string().contains(key), "{node}");
            }
        }
    }
}

#[test]
fn compound_properties_obey_the_byte_limit_and_offer_whole_reads() {
    let field_value = |text: &str| {
        json!([{"parameter":"P","choiceParameters":[{"choiceParameter":"Filter",
        "values":[{"valueType":"DesignTimeValue","value":text}]}]}])
    };
    let variants = |text: &str| json!([{"presentation":format!("ru = '{text}'")}]);
    for size in [2048, 2049] {
        let design = "x".repeat(size - field_value("").to_string().len());
        let label = "y".repeat(size - variants("").to_string().len());
        let fixture = schema(
            &format!(
                r#"<field><dataPath>F</dataPath><field>F</field><inputParameters>
          <k:item><k:parameter>P</k:parameter><k:value x:type="k:ChoiceParameters">
          <k:item><k:choiceParameter>Filter</k:choiceParameter><k:value x:type="k:DesignTimeValue">{design}</k:value></k:item>
          </k:value></k:item></inputParameters></field>"#
            ),
            &format!(
                r#"<parameter><name>P</name><use>Always</use>
          <availableValue><presentation x:type="d:LocalStringType"><d:item><d:lang>ru</d:lang><d:content>{label}</d:content></d:item>
          </presentation></availableValue></parameter>"#
            ),
        );
        for (suffix, key, expected) in [
            (
                "DataSet.MainData.Field",
                "inputParameters",
                field_value(&design),
            ),
            ("Parameter", "availableValues", variants(&label)),
            (
                "DataSet.MainData.Parameter",
                "availableValues",
                variants(&label),
            ),
        ] {
            assert_eq!(expected.to_string().len(), size);
            for node in both(&fixture, suffix) {
                if size == 2048 {
                    assert_eq!(node["props"][key], expected);
                    assert!(node.get("limits").is_none());
                    continue;
                }
                assert!(node["props"].get(key).is_none());
                let at = format!("{}.Props.{key}", node["at"].as_str().unwrap());
                assert!(node["limits"].to_string().contains(&at), "{node}");
                let whole =
                    crate::infrastructure::v13_read_projection::with_whole_prop(key, || {
                        read(&fixture, node["at"].as_str().unwrap())
                    });
                assert_eq!(whole["props"][key], expected);
            }
        }
    }
}

#[test]
fn available_values_survive_empty_and_broken_presentations_in_both_views() {
    for (presentation, damaged) in [
        (r#"<presentation x:type="d:LocalStringType"/>"#, false),
        ("<presentation/>", false),
        ("<presentation><d:item/></presentation>", true),
        ("<presentation/><presentation/>", true),
        (r#"<presentation x:type="bad:LocalStringType"/>"#, true),
    ] {
        let fixture = schema(
            "",
            &format!(
                r#"<parameter><name>P</name>
            <availableValue><value x:type="n:boolean">false</value>{presentation}</availableValue>
            <availableValue><value x:type="n:boolean">true</value></availableValue>
        </parameter>"#
            ),
        );
        for suffix in ["Parameter", "DataSet.MainData.Parameter"] {
            for node in both(&fixture, suffix) {
                assert_eq!(
                    node["props"]["availableValues"],
                    json!([
                        {"value":false,"valueType":"xs:boolean"},
                        {"value":true,"valueType":"xs:boolean"}
                    ]),
                    "{presentation}"
                );
                assert_eq!(
                    node["limits"].to_string().contains("availableValues"),
                    damaged,
                    "{presentation}"
                );
            }
        }
    }
}
