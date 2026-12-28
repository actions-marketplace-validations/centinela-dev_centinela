//! Native `centinela check-config [path]` command matching `src/cli.mjs`.

use centinela_core::config::parse_config_with_warn;
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::ExitCode;

const CHECK_CONFIG_USAGE: &str = "Usage:\n  centinela check-config [path]   Validate .github/centinela.json (or a given file)";

pub fn run_check_config(args: &[String]) -> ExitCode {
    let mut help = false;
    let mut positionals: Vec<&str> = Vec::new();
    let mut after_double_dash = false;

    for arg in args {
        if after_double_dash {
            positionals.push(arg);
            continue;
        }
        if arg == "--" {
            after_double_dash = true;
            continue;
        }
        if arg == "-h" || arg == "--help" {
            help = true;
            continue;
        }
        if arg.starts_with('-') && arg != "-" {
            eprintln!("centinela check-config: Unknown option '{arg}'");
            return ExitCode::from(1);
        }
        positionals.push(arg);
    }

    if help {
        println!("{CHECK_CONFIG_USAGE}");
        return ExitCode::SUCCESS;
    }

    if positionals.len() > 1 {
        eprintln!("centinela check-config: expected at most one config file path");
        return ExitCode::from(1);
    }

    let target = positionals.first().copied().unwrap_or(".github/centinela.json");
    let path = Path::new(target);
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("centinela: config file not found: {target}");
            return ExitCode::from(1);
        }
        Err(err) => {
            eprintln!("centinela: {err}");
            return ExitCode::from(1);
        }
    };
    if !meta.is_file() {
        eprintln!("centinela: not a config file: {target}");
        return ExitCode::from(1);
    }

    let text = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("centinela: {err}");
            return ExitCode::from(1);
        }
    };

    let mut warnings = Vec::new();
    let config = match parse_config_with_warn(&text, &mut |msg| warnings.push(msg)) {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::from(1);
        }
    };

    for warning in warnings {
        println!("{warning}");
    }
    let mode = config.get("mode").and_then(Value::as_str).unwrap_or("");
    let provider = config
        .pointer("/ai/provider")
        .and_then(Value::as_str)
        .unwrap_or("");
    let auto_review = config
        .pointer("/ai/autoReview")
        .and_then(Value::as_str)
        .unwrap_or("");
    println!("OK {target} (mode={mode}, ai.provider={provider}, ai.autoReview={auto_review})");
    ExitCode::SUCCESS
}
