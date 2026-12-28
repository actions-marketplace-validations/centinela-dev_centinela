//! Child-process capture with a hard timeout, so a stuck tool never hangs the CLI or the MCP server.

use std::collections::HashMap;
use std::io::{self, Read};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(1);
const KILL_GRACE: Duration = Duration::from_millis(100);

pub struct Captured {
    /// `None` when the process was killed at the timeout.
    pub status: Option<ExitStatus>,
    pub stdout: String,
    pub stderr: String,
}

impl Captured {
    pub fn success(&self) -> bool {
        self.status.is_some_and(|s| s.success())
    }
}

struct Pipe {
    bytes: Arc<Mutex<Vec<u8>>>,
    done: Receiver<()>,
}

impl Pipe {
    fn drain(mut source: impl Read + Send + 'static) -> Self {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let (tx, done) = channel();
        let sink = Arc::clone(&bytes);
        thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = source.read(&mut buf) {
                if n == 0 {
                    break;
                }
                sink.lock().unwrap().extend_from_slice(&buf[..n]);
            }
            let _ = tx.send(());
        });
        Self { bytes, done }
    }

    // A grandchild can keep the pipe open after the child is gone, so the wait is bounded.
    fn text(self, wait: Duration) -> String {
        let _ = self.done.recv_timeout(wait);
        String::from_utf8_lossy(&self.bytes.lock().unwrap()).into_owned()
    }
}

/// Runs `cmd` without stdin; at `timeout` it is killed and the output read so far is returned.
pub fn capture(cmd: &mut Command, timeout: Duration) -> io::Result<Captured> {
    let deadline = Instant::now() + timeout;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = Pipe::drain(child.stdout.take().expect("stdout is piped"));
    let stderr = Pipe::drain(child.stderr.take().expect("stderr is piped"));

    // Output normally ends when the child does; the poll covers one that closes stdout and keeps running.
    let _ = stdout.done.recv_timeout(timeout);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        thread::sleep(POLL);
    };
    let wait = || {
        deadline
            .saturating_duration_since(Instant::now())
            .max(KILL_GRACE)
    };
    Ok(Captured {
        status,
        stdout: stdout.text(wait()),
        stderr: stderr.text(wait()),
    })
}

/// The process environment without entries that are not valid Unicode, on which `env::vars` panics.
pub fn unicode_env() -> HashMap<String, String> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn timeout_kills_the_child_and_keeps_partial_output() {
        let started = Instant::now();
        // `sleep` outlives the killed shell and still holds its stdout.
        let out = capture(
            Command::new("sh").args(["-c", "echo partial; sleep 10; true"]),
            Duration::from_millis(500),
        )
        .unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(out.status.is_none());
        assert_eq!(out.stdout, "partial\n");
    }
}
