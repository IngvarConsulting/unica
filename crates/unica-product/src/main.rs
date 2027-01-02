fn main() {
    let _reporting = unica_error_reporting::init(unica_error_reporting::Component::Core);
    unica_daemon::run_platform_main(run);
}

fn exit(code: i32) -> ! {
    unica_error_reporting::flush_before_exit();
    std::process::exit(code);
}

fn run() {
    let args = std::env::args().collect::<Vec<_>>();
    // A subcommand is the first argument that is not a flag. MCP is started
    // without one; an unknown subcommand is refused at once instead of
    // starting MCP, whose silence a client would only notice by its timeout.
    // `unica mcp` names the default explicitly; tooling starts it that way.
    match args.get(1).map(String::as_str) {
        Some("lsp") => exit(unica_lsp::run_stdio(
            unica_daemon::interfaces::daemon::connect_user_daemon,
        )),
        Some("dap") => exit(unica_dap::run_stdio(
            unica_daemon::interfaces::workspace_debug_resolver,
            &args[2..],
        )),
        Some("mcp") => {}
        Some(command) if !command.starts_with('-') => {
            eprintln!("unica: unknown command `{command}`; supported commands: mcp, lsp, dap");
            exit(2);
        }
        _ => {}
    }
    if args.iter().any(|arg| arg == "--daemon") {
        if let Err(error) = unica_daemon::interfaces::daemon::run_from_args(&args) {
            eprintln!("{error}");
            exit(1);
        }
        return;
    }
    if args.iter().any(|arg| arg == "--print-core-identity") {
        if let Err(error) = unica_daemon::interfaces::daemon::print_core_identity() {
            eprintln!("{error}");
            exit(1);
        }
        return;
    }
    if args.iter().any(|arg| arg == "--capacity-report") {
        if let Err(error) = unica_daemon::interfaces::daemon::print_capacity_report_from_args(&args)
        {
            eprintln!("{error}");
            exit(1);
        }
        return;
    }
    if args.iter().any(|arg| arg == "--workspace-service") {
        if let Err(error) = unica_daemon::interfaces::workspace_service::run_from_args(&args) {
            eprintln!("{error}");
            exit(1);
        }
        return;
    }
    if args.iter().any(|arg| arg == "--runtime-job-worker") {
        if let Err(error) = unica_daemon::interfaces::runtime_job_worker::run_from_args(&args) {
            eprintln!("{error}");
            exit(1);
        }
        return;
    }

    let mut show_help = false;
    let mut show_version = false;
    for arg in args.iter().skip(1) {
        match arg.as_str() {
            "--help" | "-h" => show_help = true,
            "--version" | "-V" => show_version = true,
            option if option.starts_with('-') => {
                eprintln!("unica: unknown option `{option}`. See --help.");
                exit(2);
            }
            _ => {}
        }
    }

    if show_help || show_version {
        println!("unica {}", env!("CARGO_PKG_VERSION"));
        if show_help {
            println!("stdio MCP orchestrator for Unica workflows");
            println!("Supported MCP methods: initialize, tools/list, tools/call");
            println!("Agent MCP over stdio: unica [mcp]");
            println!("Editor LSP over stdio: unica lsp");
            println!(
                "Debugger DAP over stdio: unica dap [--debug-server-url http://<host>:<port>]"
            );
            println!("Local capacity observations: --capacity-report");
        }
        return;
    }

    unica_mcp::run_stdio(unica_daemon::interfaces::daemon::connect_user_daemon);
}
