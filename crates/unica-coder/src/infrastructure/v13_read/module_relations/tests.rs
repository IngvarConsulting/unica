use super::*;
use std::{fs, path::Path};

/// The UUID proof must cover the visit that reads the target method.
/// rule: INV.SOURCE.RETAINED-LOGICAL-PUBLICATION
/// rule: INV.SOURCE.MODULE-EXTENSION-BINDING
#[test]
fn replacing_the_owner_directory_during_the_visit_invalidates_the_link() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/acceptance/workspace-module-relations");
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    for dir in ["src", "ext"] {
        fs::create_dir_all(root.join(dir).join("CommonModules")).unwrap();
        for file in ["Configuration.xml", "CommonModules/Calc.xml"] {
            let path = Path::new(dir).join(file);
            fs::copy(fixture.join(&path), root.join(&path)).unwrap();
        }
    }
    fs::copy(fixture.join("v8project.yaml"), root.join("v8project.yaml")).unwrap();
    let descriptor = root.join("ext/CommonModules/Calc.xml");
    let xml = fs::read_to_string(&descriptor).unwrap().replace("</Properties>",
        "<ExtendedConfigurationObject>eeeeeeee-eeee-4eee-8eee-eeeeeeeeeee1</ExtendedConfigurationObject></Properties>");
    fs::write(descriptor, xml).unwrap();
    let map = crate::infrastructure::project_sources::discover_project_source_map(&root).unwrap();
    let cancellation = CancellationToken::new();
    let reader = |dir: &str, name: &str, kind| {
        LogicalViewReadAuthority::new(
            &cancellation,
            name,
            format!("actor-{name}"),
            kind,
            Arc::new(unica_workspace::read::open_source_directory(&root.join(dir)).unwrap()),
            PlatformProfile::v8_3_27(),
        )
    };
    let main = reader("src", "main", SourceSetKind::Configuration);
    let ext = reader("ext", "ext", SourceSetKind::Extension);
    let mut proof = Evidence::for_target();
    let sources = BTreeMap::from([
        ("main", Source::load(&main, &mut proof).unwrap()),
        ("ext", Source::load(&ext, &mut proof).unwrap()),
    ]);
    assert!(proof.complete);
    let from = QualifiedAddress::parse("ext:CommonModule.Calc").unwrap();
    let mut visited = false;
    visit_counterparts(
        &sources,
        &map,
        &sources["ext"],
        &from,
        &mut proof,
        |other, at, ev| {
            assert!(ev.complete);
            let modules = root.join("src/CommonModules");
            fs::rename(&modules, root.join("original")).unwrap();
            fs::create_dir_all(modules.join("Calc/Ext")).unwrap();
            fs::copy(root.join("original/Calc.xml"), modules.join("Calc.xml")).unwrap();
            fs::write(
                modules.join("Calc/Ext/Module.bsl"),
                "Procedure Target() Export\nEndProcedure\n",
            )
            .unwrap();
            let target = other.module(&at, ev).unwrap();
            assert!(unique_method(&target.projection, "Target").is_some());
            visited = true;
        },
    )
    .unwrap();
    assert!(visited);
    assert!(!proof.complete);
}
