//! Strict flag parsing shared by the ported subcommands, matching Node `util.parseArgs`.

use std::collections::{HashMap, HashSet};

#[derive(Debug, Default)]
pub struct ParsedArgs {
    values: HashMap<&'static str, String>,
    flags: HashSet<&'static str>,
}

impl ParsedArgs {
    pub fn value(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    /// Like `value`, but an empty string counts as absent.
    pub fn non_empty(&self, name: &str) -> Option<&str> {
        self.value(name).filter(|s| !s.is_empty())
    }

    pub fn flag(&self, name: &str) -> bool {
        self.flags.contains(name)
    }
}

/// Parses `--name value`, `--name=value` and boolean flags; `-h`/`--help` is always accepted.
pub fn parse_args(
    command: &str,
    args: &[String],
    values: &[&'static str],
    flags: &[&'static str],
) -> Result<ParsedArgs, String> {
    let fail = |msg: String| Err(format!("centinela {command}: {msg}"));
    let mut parsed = ParsedArgs::default();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "-h" {
            parsed.flags.insert("help");
            continue;
        }
        if !arg.starts_with('-') || arg == "-" {
            return fail(format!(
                "Unexpected argument '{arg}'. This command does not take positional arguments"
            ));
        }
        let (key, inline) = match arg.split_once('=') {
            Some((key, value)) => (key, Some(value)),
            None => (arg.as_str(), None),
        };
        let name = key.strip_prefix("--").unwrap_or("");
        if let Some(&flag) = flags.iter().chain(&["help"]).find(|f| **f == name) {
            if inline.is_some() {
                let shown = if flag == "help" { "-h, --help" } else { key };
                return fail(format!("Option '{shown}' does not take an argument"));
            }
            parsed.flags.insert(flag);
        } else if let Some(&value_name) = values.iter().find(|v| **v == name) {
            let value = match inline {
                Some(value) => value.to_owned(),
                None => match rest.next() {
                    None => return fail(format!("Option '{key} <value>' argument missing")),
                    Some(next) if next.len() > 1 && next.starts_with('-') => {
                        return fail(format!(
                            "Option '{key}' argument is ambiguous.\nDid you forget to specify the option argument for '{key}'?\nTo specify an option argument starting with a dash use '{key}=-XYZ'."
                        ));
                    }
                    Some(next) => next.clone(),
                },
            };
            parsed.values.insert(value_name, value);
        } else {
            return fail(format!("Unknown option '{key}'"));
        }
    }
    Ok(parsed)
}
