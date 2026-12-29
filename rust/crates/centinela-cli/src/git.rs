//! The one way this crate runs git on a local repository: settings the repository supplies are
//! overridden, and a bare repository that git would only find by discovery is refused.

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

// The command line outranks repository config. git before 2.38 ignores `safe.bareRepository`.
const OVERRIDES: [&str; 10] = [
    "-c",
    "safe.bareRepository=explicit",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.hooksPath=/dev/null",
    // Reviewing only reads, so a diff must not rewrite the index.
    "-c",
    "diff.autoRefreshIndex=false",
    // Inline submodule diffs would not receive the patch flags below.
    "-c",
    "diff.submodule=short",
];

/// Git's own test of a `.git` directory: a ref or object id in `HEAD`, plus `objects` and `refs`.
fn is_git_dir(git: &Path) -> bool {
    let head = git.join("HEAD");
    let valid_head = match fs::read_link(&head) {
        Ok(target) => target.starts_with("refs"),
        Err(_) => {
            let mut start = Vec::new();
            head.is_file()
                && fs::File::open(&head)
                    .and_then(|file| file.take(256).read_to_end(&mut start))
                    .is_ok()
                && match start.strip_prefix(b"ref:") {
                    Some(name) => name.trim_ascii_start().starts_with(b"refs/"),
                    None => start.len() >= 40 && start[..40].iter().all(u8::is_ascii_hexdigit),
                }
        }
    };
    valid_head && git.join("objects").is_dir() && git.join("refs").is_dir()
}

/// A valid `.git` directory, or a `gitdir:` file, so that a stray `.git` marks no root.
fn has_git_entry(at: &Path) -> bool {
    let git = at.join(".git");
    let Ok(meta) = fs::metadata(&git) else {
        return false;
    };
    if meta.is_dir() {
        return is_git_dir(&git);
    }
    let mut start = [0; 7];
    meta.is_file()
        && fs::File::open(git)
            .and_then(|mut file| file.read_exact(&mut start))
            .is_ok()
        && &start == b"gitdir:"
}

/// Nearest directory at or above `dir` with a git entry. Git is not asked, because repository
/// config and `GIT_DIR` can move the root it reports.
pub fn repo_root_of(dir: &str) -> Option<PathBuf> {
    let dir = fs::canonicalize(dir).ok()?;
    let root = dir.ancestors().find(|at| has_git_entry(at))?;
    Some(root.to_path_buf())
}

// Looser than `is_git_dir`: git can take `objects` from elsewhere (`GIT_OBJECT_DIRECTORY`).
fn looks_bare(at: &Path) -> bool {
    at.join("HEAD").symlink_metadata().is_ok()
        && (at.join("commondir").exists() || at.join("refs").exists())
}

/// Whether `at` is git's own storage: a `.git` directory comes before any work tree above it.
fn inside_git_dir(at: &Path) -> bool {
    let dot_git = |a: &Path| a.ends_with(".git") && is_git_dir(a);
    at.ancestors()
        .find(|a| has_git_entry(a) || dot_git(a))
        .is_some_and(dot_git)
}

/// Why git must not run in `dir`: discovery from there would reach a bare repository before any
/// `.git` entry. A repository named by `GIT_DIR` is the caller's own choice and is not discovered.
pub fn refusal(dir: &Path, git_dir_set: bool) -> Option<String> {
    if git_dir_set {
        return None;
    }
    let dir = fs::canonicalize(dir).ok()?;
    for at in dir.ancestors() {
        if has_git_entry(at) {
            return None;
        }
        if looks_bare(at) && !inside_git_dir(at) {
            return Some(format!(
                "centinela: refusing the bare repository at {}: use a work tree with a .git entry, or set GIT_DIR",
                at.display()
            ));
        }
    }
    None
}

/// `git args` in `dir` with the overrides. `env` replaces the process environment when given.
pub fn command(
    dir: &Path,
    args: &[&str],
    env: Option<&HashMap<String, String>>,
) -> Result<Command, String> {
    let git_dir_set = match env {
        Some(env) => env.contains_key("GIT_DIR"),
        None => std::env::var_os("GIT_DIR").is_some(),
    };
    if let Some(error) = refusal(dir, git_dir_set) {
        return Err(error);
    }
    let mut cmd = Command::new("git");
    cmd.current_dir(dir).args(OVERRIDES);
    if let Some(env) = env {
        cmd.env_clear().envs(env);
    }
    // `git status`, which a diff runs inside each submodule, must not rewrite that index either.
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    // The subcommand is the first argument after any `-c key=value` pairs.
    let mut at = 0;
    while args.get(at) == Some(&"-c") {
        at += 2;
    }
    let split = (at + 1).min(args.len());
    cmd.args(&args[..split]);
    if matches!(args.get(at), Some(&("diff" | "show" | "log"))) {
        cmd.args(["--no-ext-diff", "--no-textconv"]);
    }
    cmd.args(&args[split..]);
    Ok(cmd)
}
