// Controlled protocol faults for acceptance. This is not bsl-analyzer.
use std::{env, fs, path::PathBuf};

fn main() {
    let args: Vec<_> = env::args().collect();
    if args.iter().any(|arg| arg == "--version") {
        println!("bsl-analyzer 0.0.0-test-fixture");
        return;
    }
    assert!(args.iter().any(|arg| arg == "analyze"), "unexpected fixture invocation");
    let root = PathBuf::from(env::var("UNICA_PLUGIN_ROOT").expect("private fixture root"));
    let case = fs::read_to_string(root.join("jsonl-fault-case")).expect("known private case file");
    match case.as_str() {
        "form-findings" => {
            let events = [
                r#"{"type":"start","total_files":1,"version":"0.0.0-test-fixture"}"#,
                concat!(
                    r#"{"type":"file","path":"CommonForms/RuntimeAttributes/Ext/Form/Module.bsl","diagnostics":["#,
                    r#"{"code":"UnresolvedName","message":"Имя 'RuntimeCode' не определено","severity":"Major","start_line":18,"start_column":40,"end_line":18,"end_column":51,"tags":[]},"#,
                    r#"{"code":"UnresolvedName","message":"Имя 'RuntimeFlag' не определено","severity":"Major","start_line":18,"start_column":53,"end_line":18,"end_column":64,"tags":[]}]}"#
                ),
                r#"{"type":"done","elapsed_secs":0.1,"total_files":1,"total_diagnostics":2,"failed_files":0}"#,
            ];
            for event in events {
                println!("{event}");
            }
        }
        "empty" => {}
        "invalid-event" => println!("{{ private-severity-token-1064 /private/fault-source-1064"),
        "unknown-severity" => {
            println!(r#"{{"type":"start","total_files":1,"version":"0.0.0-test-fixture"}}"#);
            println!(r#"{{"type":"file","path":"CommonModules/Пример/Ext/Module.bsl","diagnostics":[{{"code":"X","message":"private-severity-token-1064 /private/fault-source-1064","severity":"private-severity-token-1064 /private/fault-source-1064","start_line":0,"start_column":0,"end_line":0,"end_column":1,"tags":[]}}]}}"#);
        }
        "exit-failure" => {
            eprintln!("private-severity-token-1064 /private/fault-source-1064");
            std::process::exit(2);
        }
        _ => panic!("unknown closed fixture case"),
    }
}
