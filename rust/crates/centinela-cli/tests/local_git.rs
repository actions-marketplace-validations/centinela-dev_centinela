//! Every surface that runs git on a local repository goes through the same helper.
#![cfg(unix)]

use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const REFUSAL: &str = "refusing the bare repository";

struct Temp(PathBuf);

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Temp {
    /// `repo` holds one commit and an uncommitted change to `sub/a.js`.
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("centinela-git-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("repo/sub")).unwrap();
        let temp = Self(fs::canonicalize(&dir).unwrap());
        let repo = temp.repo();
        fs::write(repo.join("sub/a.js"), "export const a = 1;\n").unwrap();
        fs::write(repo.join("b.js"), "export const b = 1;\n").unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        fs::write(repo.join("sub/a.js"), "export const a = 22;\n").unwrap();
        temp
    }

    fn repo(&self) -> PathBuf {
        self.0.join("repo")
    }

    fn marker(&self) -> PathBuf {
        self.0.join("marker")
    }

    /// Repository settings that would leave the marker file behind if applied.
    fn marker_settings(&self) -> String {
        let touch = format!("touch '{}'; :", self.marker().display());
        format!(
            "[core]\n\tfsmonitor = \"{touch}\"\n[diff]\n\texternal = \"{touch}\"\n[diff \"probe\"]\n\ttextconv = \"{touch}\"\n[hook \"probe\"]\n\tcommand = \"{touch}\"\n\tevent = post-index-change\n"
        )
    }

    /// Adds those settings to the repository at `git_dir`.
    fn apply_settings(&self, git_dir: &Path) {
        let config = fs::read_to_string(git_dir.join("config")).unwrap();
        fs::write(git_dir.join("config"), config + &self.marker_settings()).unwrap();
        fs::create_dir_all(git_dir.join("info")).unwrap();
        fs::write(git_dir.join("info/attributes"), "*.js diff=probe\n").unwrap();
    }

    /// A bare repository layout at `dir` that names itself as its work tree.
    fn bare_layout(&self, dir: &Path) {
        fs::create_dir_all(dir.join("objects")).unwrap();
        fs::create_dir_all(dir.join("refs")).unwrap();
        fs::write(dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let config = format!(
            "[core]\n\tbare = false\n\tworktree = .\n{}",
            self.marker_settings()
        );
        fs::write(dir.join("config"), config).unwrap();
    }
}

/// A new timestamp on an unchanged file makes `git diff` want to rewrite the index.
fn touch(file: &Path) {
    let file = fs::File::options().write(true).open(file).unwrap();
    file.set_modified(std::time::UNIX_EPOCH).unwrap();
}

fn git(dir: &Path, args: &[&str]) {
    let out = isolated(Command::new("git"))
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn isolated(mut cmd: Command) -> Command {
    cmd.env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE");
    cmd
}

fn centinela(args: &[&str], stdin: &str) -> String {
    let mut child = isolated(Command::new(env!("CARGO_BIN_EXE_centinela")))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned()
}

fn mcp(tool: &str, dir: &str) -> String {
    let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": tool, "arguments": {"dir": dir}}});
    let reply: Value = serde_json::from_str(&centinela(&["mcp"], &format!("{call}\n"))).unwrap();
    reply["result"].to_string()
}

/// Output of CLI review, MCP review, MCP context graph and doctor for `dir`.
fn surfaces(dir: &Path) -> [String; 4] {
    let dir = dir.to_str().unwrap();
    [
        centinela(&["review", "--dir", dir, "--format", "json"], ""),
        mcp("centinela_review", dir),
        mcp("centinela_context_graph", dir),
        centinela(&["doctor", "--dir", dir, "--offline"], ""),
    ]
}

#[test]
fn repository_settings_are_not_applied() {
    let temp = Temp::new("settings");
    let git_dir = temp.repo().join(".git");
    let hook = git_dir.join("hooks/post-index-change");
    fs::create_dir_all(git_dir.join("hooks")).unwrap();
    fs::write(
        &hook,
        format!("#!/bin/sh\ntouch '{}'\n", temp.marker().display()),
    )
    .unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    temp.apply_settings(&git_dir);
    touch(&temp.repo().join("b.js"));

    let [review, ..] = surfaces(&temp.repo());

    assert!(review.contains("sub/a.js"), "{review}");
    assert!(!temp.marker().exists());
}

#[test]
fn submodule_settings_are_not_applied() {
    let temp = Temp::new("submodule");
    let lib = temp.0.join("lib");
    fs::create_dir_all(&lib).unwrap();
    fs::write(lib.join("l.js"), "export const l = 1;\n").unwrap();
    fs::write(lib.join("k.js"), "export const k = 1;\n").unwrap();
    git(&lib, &["init", "-q", "-b", "main"]);
    git(&lib, &["add", "."]);
    git(&lib, &["commit", "-q", "-m", "init"]);
    let repo = temp.repo();
    let add = [
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "add",
        "-q",
        "../lib",
        "lib",
    ];
    git(&repo, &add);
    git(&repo, &["commit", "-q", "-m", "submodule"]);
    git(&repo, &["config", "diff.submodule", "diff"]);
    let git_dir = repo.join(".git/modules/lib");
    temp.apply_settings(&git_dir);
    fs::write(repo.join("lib/l.js"), "export const l = 22;\n").unwrap();
    touch(&repo.join("lib/k.js"));

    let [review, ..] = surfaces(&repo);

    assert!(review.contains("\"lib\""), "{review}");
    assert!(!temp.marker().exists());
    for output in surfaces(&git_dir) {
        assert!(!output.contains(REFUSAL), "{output}");
    }
}

#[test]
fn bare_repository_without_git_entry_is_refused() {
    let temp = Temp::new("bare");
    let bare = temp.repo().join("vendor");
    temp.bare_layout(&bare);

    for output in surfaces(&bare) {
        assert!(output.contains(REFUSAL), "{output}");
    }
    // `GIT_OBJECT_DIRECTORY` can stand in for `objects`.
    fs::remove_dir(bare.join("objects")).unwrap();
    for output in surfaces(&bare) {
        assert!(output.contains(REFUSAL), "{output}");
    }
    assert!(!temp.marker().exists());
}

#[test]
fn only_git_storage_is_exempt_under_a_git_directory() {
    let temp = Temp::new("dotgit");
    let git_dir = temp.repo().join(".git");
    git(&temp.repo(), &["worktree", "add", "-q", "../linked"]);
    for dir in [git_dir.clone(), git_dir.join("worktrees/linked")] {
        for output in surfaces(&dir) {
            assert!(!output.contains(REFUSAL), "{output}");
        }
    }

    // A checkout that happens to live below `.git` is checked like any other.
    let checkout = git_dir.join("checkouts/copy");
    fs::create_dir_all(&checkout).unwrap();
    git(&checkout, &["init", "-q", "-b", "main"]);
    let bare = checkout.join("vendor");
    temp.bare_layout(&bare);

    for output in surfaces(&bare) {
        assert!(output.contains(REFUSAL), "{output}");
    }
    assert!(!temp.marker().exists());
}

#[test]
fn linked_worktree_and_subdirectory_still_review() {
    let temp = Temp::new("layouts");
    git(&temp.repo(), &["worktree", "add", "-q", "../linked"]);
    fs::write(temp.0.join("linked/sub/a.js"), "export const a = 333;\n").unwrap();

    for dir in [temp.repo().join("sub"), temp.0.join("linked/sub")] {
        for output in surfaces(&dir) {
            assert!(!output.contains(REFUSAL), "{output}");
        }
        let [review, ..] = surfaces(&dir);
        assert!(review.contains("sub/a.js"), "{review}");
    }
}
