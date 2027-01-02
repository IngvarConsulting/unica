//! A closed test command for the MCP task test. No platform or infobase.
use std::{env, fmt::Write, fs};

fn main() {
    let args: Vec<_> = env::args().skip(1).collect();
    let events = args.starts_with(&["--events".into(), "-".into()]);
    let args = if events { &args[2..] } else { &args[..] };
    let root = env::current_dir().unwrap();
    assert_eq!(args[0], "--config");
    assert_eq!(std::path::Path::new(&args[1]), root.join("v8project.yaml"));
    assert_eq!(
        args[2..10],
        [
            "--infobase",
            "qa",
            "--json-message",
            "test",
            "yaxunit",
            "--full",
            "--source-set",
            "Tests"
        ]
    );
    let (target, total, sample) = match &args[10..] {
        [mode, name] if mode == "module" => {
            assert!(matches!(
                name.as_str(),
                "Suite" | "Counts" | "Mismatch" | "TooLarge"
            ));
            let count = if name == "TooLarge" { 1100 } else { 86 };
            (
                format!(r#"{{"module":{{"name":"{name}"}}}}"#),
                count,
                name.as_str(),
            )
        }
        [mode] if mode == "all" => (r#""all""#.to_owned(), 1100, "all"),
        _ => panic!("unexpected YAxUnit selection"),
    };

    let run = root
        .join(".build/runner-tests/temp/yaxunit/runs")
        .join(if sample == "Suite" { "module" } else { sample });
    fs::create_dir_all(run.parent().unwrap()).unwrap();
    fs::create_dir(&run).unwrap();
    let file = run.join("report.xml");

    // The full envelope carries two reports. Only the module exceeds 1 MiB in JSON.
    let passed = total - 67;
    let trace = "Suite.Run line 12 ".repeat(if total == 86 { 250 } else { 1 });
    let mut cases = Vec::new();
    let mut xml = format!(r#"<testsuite name="Suite" tests="{total}" errors="64" skipped="3">"#);
    for index in 1..=total {
        write!(xml, r#"<testcase name="Test{index}">"#).unwrap();
        let fields = if index <= passed {
            r#""status":"PASSED""#.to_owned()
        } else if index <= passed + 64 {
            write!(xml, r#"<error message="fail">{trace}</error>"#).unwrap();
            format!(
                r#""status":"ERROR","failure_message":"fail","stack_trace":"{trace}","problems":[{{"status":"ERROR","message":"fail","stack_trace":"{trace}"}}]"#
            )
        } else {
            xml.push_str("<skipped/>");
            r#""status":"SKIPPED","problems":[{"status":"SKIPPED"}]"#.to_owned()
        };
        cases.push(format!(
            r#"{{"name":"Test{index}","duration_ms":0,{fields}}}"#
        ));
        xml.push_str("</testcase>");
    }

    if total == 1100 {
        // Only the retained JUnit exceeds 1 MiB in this run.
        write!(
            xml,
            "<system-out>{}</system-out>",
            "log ".repeat(if sample == "TooLarge" {
                2_080_000
            } else {
                264_000
            })
        )
        .unwrap();
    }
    xml.push_str("</testsuite>");
    if sample == "Mismatch" {
        xml = xml.replacen("Test1\"", "Other\"", 1);
    }
    assert!(xml.len() < 8 * 1024 * 1024);
    fs::write(&file, xml).unwrap();
    let errors = if sample == "Counts" { 0 } else { 64 };

    let summary = format!(
        r#"{{"total":{total},"passed":{passed},"failed":0,"errors":{errors},"skipped":3}}"#
    );
    let cases = cases.join(",");
    let report = format!(
        r#"{{"summary":{summary},"suites":[{{"name":"Suite","cases":[{cases}],"duration_ms":0}}],"extracted_errors":[]}}"#
    );
    let step =
        r#"{"name":"test","ok":true,"status":"succeeded","kind":"parse_output","duration_ms":25}"#;
    let paths = format!(r#"{{"run_dir":{run:?},"junit_xml":{file:?}}}"#);
    let directory = format!(r#"{{"kind":"run_directory","path":{run:?},"role":"run_dir"}}"#);
    let artifact = format!(r#"{{"kind":"report","path":{file:?},"role":"report"}}"#);
    let artifacts = format!(r#"{{"root_dir":{run:?},"items":[{directory},{artifact}]}}"#);
    let failure = r#"{"code":"test_failures","message":"mixed run"}"#;
    let execution = format!(
        r#"{{"status":"failed","errors":[{failure}],"metrics":{summary},"artifacts":{artifacts},"payload":{report}}}"#
    );
    let data = format!(
        r#"{{"ok":false,"target":{target},"mode":"full","error_kind":"test_failures","diagnostics":[],"retained_paths":{paths},"report":{report},"execution":{execution}}}"#
    );

    if events {
        println!(
            r#"{{"version":2,"event":"step","command":"test","phase":"test","step_index":1,"step_count":1}}"#
        );
    }
    println!(
        r#"{{"command":"test","ok":false,"duration_ms":25,"steps":[{step}],"warnings":["mixed run"],"data":{data}}}"#
    );
    std::process::exit(3);
}
