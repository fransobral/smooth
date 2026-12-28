//! An optional read through the user's existing GitHub CLI sign-in.
use smooth_core::github::{self, Answer, Error};
use std::io::{ErrorKind, Read};
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

const QUERY: &str = "query { viewer { id login contributionsCollection { contributionCalendar { weeks { contributionDays { date contributionCount contributionLevel } } } } } }";
const LIMIT: u64 = 256 * 1024;

pub fn calendar() -> Answer {
    let mut child = match Command::new("gh")
        .args(["api", "graphql", "--hostname", "github.com", "--include", "-f", &format!("query={QUERY}")])
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GH_NO_EXTENSION_UPDATE_NOTIFIER", "1")
        .env_remove("GH_DEBUG")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn()
    {
        Ok(child) => child,
        Err(e) if e.kind() == ErrorKind::NotFound => return Answer::failed(Error::MissingCli),
        Err(_) => return Answer::failed(Error::Unavailable),
    };
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let (stdout, stderr) = std::thread::scope(|scope| {
        let out = scope.spawn(|| read(stdout, LIMIT));
        let err = scope.spawn(|| read(stderr, 8 * 1024));
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(50)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return (None, None);
                }
            }
        }
        (out.join().ok().flatten(), err.join().ok().flatten())
    });
    match stdout.as_deref() {
        Some(text) if text.starts_with("HTTP/") => github::authenticated(text, crate::util::now()),
        _ if stderr.as_deref().is_some_and(|s| s.contains("gh auth login") || s.contains("GH_TOKEN environment variable")) => Answer::failed(Error::SignIn),
        _ => Answer::failed(Error::Unavailable),
    }
}

fn read(stream: impl Read, limit: u64) -> Option<String> {
    let mut text = String::new();
    (stream.take(limit + 1).read_to_string(&mut text).ok()? as u64 <= limit).then_some(text)
}
