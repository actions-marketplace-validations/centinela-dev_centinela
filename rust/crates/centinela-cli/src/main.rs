mod engine;

use centinela_ai::dispatch_ai;
use centinela_core::bridge::{BridgeRequest, BridgeResponse, dispatch_core};
use clap::{Parser, Subcommand};
use engine::{EngineMode, delegate_to_node, resolve_engine_mode};
use std::env;
use std::io::{self, Read, Write};
use std::process::ExitCode;

#[derive(Debug, Parser)]
#[command(
    name = "centinela",
    version = env!("CARGO_PKG_VERSION"),
    disable_version_flag = true,
    about = "Zero-checkout GitHub Action and BYOK AI code reviewer (Strangler front-door CLI)"
)]
struct Cli {
    /// Print version and exit
    #[arg(short = 'v', long = "version")]
    version: bool,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Print version and exit
    Version,
    /// Scaffold .github/centinela.json and workflow (delegated to Node in Wave 0)
    #[command(disable_help_flag = true)]
    Init {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Review local git changes (delegated to Node in Wave 0)
    #[command(disable_help_flag = true)]
    Review {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Diagnose config, provider credentials, binaries, and workflow (delegated to Node in Wave 0)
    #[command(disable_help_flag = true)]
    Doctor {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Validate a Centinela config file locally (delegated to Node in Wave 0, native in Wave 1)
    #[command(name = "check-config", disable_help_flag = true)]
    CheckConfig {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// JSON parity bridge reading a single request from stdin and writing a JSON response to stdout
    Bridge,
}

fn run_bridge() -> ExitCode {
    let mut raw = String::new();
    if let Err(err) = io::stdin().read_to_string(&mut raw) {
        let resp = BridgeResponse::err(format!("failed to read stdin: {err}"));
        let _ = writeln!(io::stdout(), "{}", serde_json::to_string(&resp).unwrap());
        return ExitCode::from(1);
    }

    let req: BridgeRequest = match serde_json::from_str(&raw) {
        Ok(req) => req,
        Err(err) => {
            let resp = BridgeResponse::err(format!("invalid bridge request JSON: {err}"));
            let _ = writeln!(io::stdout(), "{}", serde_json::to_string(&resp).unwrap());
            return ExitCode::from(1);
        }
    };

    let response = dispatch_core(&req)
        .or_else(|| dispatch_ai(&req))
        .unwrap_or_else(|| BridgeResponse::err(format!("unknown bridge operation: {}", req.op)));

    let ok = response.ok;
    if let Ok(line) = serde_json::to_string(&response) {
        let _ = writeln!(io::stdout(), "{line}");
    }
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

fn main() -> ExitCode {
    let raw_args: Vec<String> = env::args().skip(1).collect();

    // `bridge` is always native so the parity harness can invoke it regardless of CENTINELA_ENGINE.
    if raw_args.first().map(String::as_str) == Some("bridge") && raw_args.len() == 1 {
        return run_bridge();
    }

    let mode = match resolve_engine_mode(env::var("CENTINELA_ENGINE").ok().as_deref()) {
        Ok(mode) => mode,
        Err(msg) => {
            eprintln!("{msg}");
            return ExitCode::from(2);
        }
    };

    if mode == EngineMode::Node {
        return delegate_to_node(&raw_args);
    }

    let cli = Cli::parse();
    if cli.version {
        println!("{}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }

    match cli.command {
        None => {
            let _ = Cli::try_parse_from(["centinela", "--help"]).err().map(|e| e.print());
            ExitCode::SUCCESS
        }
        Some(Commands::Version) => {
            println!("{}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some(Commands::Bridge) => run_bridge(),
        Some(Commands::Init { args }) => {
            let mut full = Vec::with_capacity(args.len() + 1);
            full.push("init".to_owned());
            full.extend(args);
            delegate_to_node(&full)
        }
        Some(Commands::Review { args }) => {
            let mut full = Vec::with_capacity(args.len() + 1);
            full.push("review".to_owned());
            full.extend(args);
            delegate_to_node(&full)
        }
        Some(Commands::Doctor { args }) => {
            let mut full = Vec::with_capacity(args.len() + 1);
            full.push("doctor".to_owned());
            full.extend(args);
            delegate_to_node(&full)
        }
        Some(Commands::CheckConfig { args }) => {
            let mut full = Vec::with_capacity(args.len() + 1);
            full.push("check-config".to_owned());
            full.extend(args);
            delegate_to_node(&full)
        }
    }
}
