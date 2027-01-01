use std::{env, fs, path::Path};

fn main() {
    let args: Vec<_> = env::args().skip(1).collect();
    assert_eq!(args.len(), 9);
    assert_eq!(
        (&args[0][..], &args[2][..], &args[3][..]),
        ("--config", "--json-message", "convert")
    );
    assert_eq!(
        (&args[5][..], &args[6][..], &args[7][..]),
        ("--to", "xml", "--output")
    );
    let config = fs::read_to_string(&args[1]).unwrap();
    assert!(config.contains("8.5.4") && !config.contains("private-fixture"));
    let copy = Path::new(&args[4]);
    assert_eq!(copy.file_name().unwrap(), "input.cfe");
    let tree = Path::new(&args[8]);
    let package = fs::read_to_string(copy).unwrap();
    if package.trim_end() == "no-platform" {
        println!(
            r#"{{"ok":false,"command":"convert","data":{{"ok":false,"direction":"PACKAGE_TO_DESIGNER","provider_dispatched":false}},"error":{{"code":"environment_unavailable","kind":"environment","layer":"platform","message":"no matching platform {{\"password\":\"private-probe-value\"}}"}}}}"#
        );
        std::process::exit(1);
    }
    if package == "broken-package" {
        fs::create_dir(tree).unwrap();
    } else {
        let (name, id, version) = match package.trim_end() {
            "package-one" => ("First", "21f61fdb-a41d-49c3-8dc7-2486c7204b4e", "1.2.3"),
            "package-one-v2" | "package-one-supported" => {
                ("First", "21f61fdb-a41d-49c3-8dc7-2486c7204b4e", "2.0.0")
            }
            "package-one-legacy" => ("First", "21f61fdb-a41d-49c3-8dc7-2486c7204b4e", "3.0.0"),
            "package-two" => ("Second", "c6baf1fa-a9a4-48e0-b892-b5db2353328d", "7.0.0"),
            "unowned-picture" => ("Third", "091f531e-069e-4efd-aa4a-518f97161841", "3.0.0"),
            other => panic!("unexpected fixture input {other}"),
        };
        let module = if matches!(package.trim_end(), "package-one-v2" | "package-one-legacy") {
            "Fresh"
        } else {
            "Probe"
        };
        let mode = if package.trim_end() == "package-one-legacy" {
            "Version8_2_13"
        } else {
            "Version8_3_10"
        };
        fs::create_dir_all(tree.join(format!("CommonModules/{module}/Ext"))).unwrap();
        let picture = if name == "Third" {
            "<CommonPicture>Missing</CommonPicture>"
        } else {
            "<CommonPicture>Mark</CommonPicture>"
        };
        let descriptor = format!(
            r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.22"><Configuration uuid="{id}"><Properties><Name>{name}</Name><Version>{version}</Version><ConfigurationExtensionPurpose>Customization</ConfigurationExtensionPurpose><ConfigurationExtensionCompatibilityMode>{mode}</ConfigurationExtensionCompatibilityMode></Properties><ChildObjects><CommonModule>{module}</CommonModule>{picture}</ChildObjects></Configuration></MetaDataObject>"#
        );
        fs::write(tree.join("Configuration.xml"), descriptor).unwrap();
        fs::write(
            tree.join(format!("CommonModules/{module}.xml")),
            format!(r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.22"><CommonModule uuid="1a599a20-a0b4-42e5-affa-36e67404bcbb"><Properties><Name>{module}</Name></Properties></CommonModule></MetaDataObject>"#),
        ).unwrap();
        fs::write(
            tree.join(format!("CommonModules/{module}/Ext/Module.bsl")),
            b"\xef\xbb\xbf// fixture\r\n",
        )
        .unwrap();
        if package.trim_end() == "package-one-supported" {
            fs::create_dir_all(tree.join("Ext")).unwrap();
            fs::write(
                tree.join("Ext/ParentConfigurations.bin"),
                b"\xef\xbb\xbf{6,0,0,0,1,0}",
            )
            .unwrap();
        }
        let picture_name = if name == "Third" { "Missing" } else { "Mark" };
        let picture_descriptor = format!(
            r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.22"><CommonPicture uuid="2c091c12-8db8-4b67-aec4-b0896bdfdc37"><Properties><Name>{picture_name}</Name></Properties></CommonPicture></MetaDataObject>"#
        );
        fs::create_dir_all(tree.join("CommonPictures/Mark/Ext/Picture")).unwrap();
        fs::write(
            tree.join(format!("CommonPictures/{picture_name}.xml")),
            picture_descriptor,
        )
        .unwrap();
        fs::write(
            tree.join("CommonPictures/Mark/Ext/Picture/Picture.svg"),
            b"<svg xmlns=\"http://www.w3.org/2000/svg\">\n  <path fill=\"red\"/>\n</svg>\n",
        )
        .unwrap();
    }
    println!(
        r#"{{"ok":true,"command":"convert","data":{{"direction":"PACKAGE_TO_DESIGNER","provider_dispatched":true}}}}"#
    );
}
