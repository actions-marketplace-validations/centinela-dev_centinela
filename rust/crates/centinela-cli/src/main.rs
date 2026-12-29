mod action;
mod args;
mod check_config;
mod doctor;
mod engine;
mod external_tools;
mod git;
mod init;
mod mcp;
mod process;
mod review;
mod rule_sources;

use action::run_action;

use centinela_ai::dispatch_ai;
use centinela_core::bridge::{BridgeRequest, BridgeResponse, dispatch_core};
use check_config::run_check_config;
use doctor::run_doctor;
use init::run_init;
use mcp::run_mcp;
use review::run_review;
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
    /// Scaffold .github/centinela.json and workflow
    #[command(disable_help_flag = true)]
    Init {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Review local git changes (native deterministic and `--ai`)
    #[command(disable_help_flag = true)]
    Review {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Diagnose config, provider credentials, binaries, and workflow
    #[command(disable_help_flag = true)]
    Doctor {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Validate a Centinela config file locally (native in Rust, or Node with CENTINELA_ENGINE=node)
    #[command(name = "check-config", disable_help_flag = true)]
    CheckConfig {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Run GitHub Actions triage, AI review, issue triage, conversation, and lifecycle orchestration
    #[command(disable_help_flag = true)]
    Action {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Run local MCP (Model Context Protocol) JSON-RPC server over stdio
    Mcp,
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

    // `mcp` has no Node version, so the kill-switch must not break MCP clients that inherit it.
    if mode == EngineMode::Node && raw_args.first().map(String::as_str) != Some("mcp") {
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
        Some(Commands::Init { args }) => run_init(&args),
        Some(Commands::Review { args }) => run_review(&args),
        Some(Commands::Doctor { args }) => run_doctor(&args),
        Some(Commands::CheckConfig { args }) => run_check_config(&args),
        Some(Commands::Action { args }) => run_action(&args),
        Some(Commands::Mcp) => run_mcp(),
    }
}
