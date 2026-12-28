//! Bounded discovery under folders deliberately selected in Settings.
use crate::util::{local_now, now, to_local};
use smooth_core::date::{Date, DAY};
use smooth_core::local_git::{read_log, Activity, Repo, Settings};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::Read;
use std::os::windows::fs::MetadataExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

const MAX_DIRS: usize = 4096;
const MAX_REPOS: usize = 32;
const MAX_COMMITS: usize = 2000;

fn git(path: &Path, args: &[&str], end: Instant) -> Option<String> {
    if Instant::now() >= end {
        return None;
    }
    let mut cmd = Command::new("git");
    // Ignore inherited repository overrides. Each command is scoped to the checkout it was given.
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().to_ascii_uppercase().starts_with("GIT_") {
            cmd.env_remove(name);
        }
    }
    let mut child = cmd
        .current_dir(path)
        .args(["--no-pager", "--no-optional-locks", "--git-dir=.git", "--work-tree=.", "-c", "core.fsmonitor=false", "-c", "core.hooksPath=NUL"])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?.take(256 * 1024 + 1);
    std::thread::scope(|s| {
        let reader = s.spawn(move || {
            let mut text = String::new();
            (stdout.read_to_string(&mut text).ok()? <= 256 * 1024).then_some(text)
        });
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return status.success().then(|| reader.join().ok().flatten()).flatten(),
                Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(15)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        }
    })
}

fn find(folders: &[String], end: Instant) -> (Vec<PathBuf>, bool) {
    let mut todo: VecDeque<_> = folders.iter().take(16).filter(|path| Path::new(path).is_absolute()).filter_map(|path| fs::canonicalize(path).ok()).map(|path| (path, 0)).collect();
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    let mut limited = false;
    while let Some((path, depth)) = todo.pop_front() {
        if seen.len() >= MAX_DIRS || found.len() >= MAX_REPOS || Instant::now() >= end {
            limited = true;
            break;
        }
        if !seen.insert(path.clone()) {
            continue;
        }
        if path.join(".git").exists() {
            found.push(path);
            continue;
        }
        if let Ok(entries) = fs::read_dir(path) {
            for entry in entries.flatten() {
                if seen.len() + todo.len() >= MAX_DIRS || Instant::now() >= end {
                    limited = true;
                    break;
                }
                if entry.file_name().to_string_lossy().starts_with('.') || !entry.file_type().is_ok_and(|ty| ty.is_dir()) {
                    continue;
                }
                if depth < 6 && entry.metadata().is_ok_and(|meta| meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0) {
                    todo.push_back((entry.path(), depth + 1));
                }
            }
        }
    }
    (found, limited)
}

pub fn activity(settings: &Settings) -> Activity {
    let end = Instant::now() + Duration::from_secs(12);
    let current = Date::of(local_now());
    let mut result = Activity { day: Some(current), ..Default::default() };
    if git(&std::env::temp_dir(), &["--version"], end).is_none() {
        result.missing_git = true;
        return result;
    }
    let (paths, limited) = find(&settings.folders, end);
    result.limited = limited;
    let since = format!("--since-as-filter=@{}", now().saturating_sub(8 * DAY));
    let max_commits = format!("--max-count={MAX_COMMITS}");
    let emails: Vec<_> = settings.emails.split([',', ';']).map(str::trim).filter(|s| !s.is_empty()).collect();
    let mut repos = HashMap::<String, Repo>::new();
    for path in paths {
        if Instant::now() >= end {
            result.limited = true;
            break;
        }
        let Some(common) = git(&path, &["rev-parse", "--path-format=absolute", "--git-common-dir"], end) else { continue };
        let key = common.trim().to_ascii_lowercase();
        let first = !repos.contains_key(&key);
        let repo = repos.entry(key).or_insert_with(|| Repo { name: path.file_name().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(), ..Default::default() });
        let email = emails.is_empty().then(|| git(&path, &["config", "--get", "user.email"], end)).flatten();
        let configured = email.as_deref().map(str::trim);
        let emails = if configured.is_some() { configured.as_slice() } else { &emails };
        let args = ["log", &max_commits, &since, "--format=%H%x00%ae%x00%ct", "--branches", "HEAD", "--"];
        let log = git(&path, &args, end).or_else(|| git(&path, &args[..5], end));
        if let Some(log) = log {
            result.limited |= log.lines().count() == MAX_COMMITS;
            read_log(repo, &log, emails, current, to_local);
        } else {
            result.limited = true;
        }
        // Name-only diffs use the index and file metadata. They do not need patches or clean filters.
        let changed = git(&path, &["diff-index", "--name-only", "--no-ext-diff", "--ignore-submodules=all", "HEAD", "--"], end).or_else(|| git(&path, &["ls-files", "--cached"], end));
        let untracked = git(&path, &["ls-files", "--others", "--exclude-standard", "--directory", "--no-empty-directory"], end);
        let status = changed.zip(untracked).map(|(changed, untracked)| !changed.is_empty() || !untracked.is_empty());
        repo.changes = match (repo.changes, status) {
            (Some(true), _) | (_, Some(true)) => Some(true),
            (Some(false), Some(false)) => Some(false),
            (None, Some(false)) if first => Some(false),
            _ => None,
        };
        if let Some(ahead) = git(&path, &["rev-list", "--count", "@{upstream}..HEAD", "--"], end).and_then(|n| n.trim().parse().ok()) {
            repo.ahead = Some(repo.ahead.unwrap_or_default().max(ahead));
        }
    }
    result.limited |= Instant::now() >= end;
    result.repos = repos.into_values().collect();
    result.repos.sort_by(|a, b| b.last.cmp(&a.last).then_with(|| a.name.cmp(&b.name)));
    result.finish();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_two_linked_checkouts_as_one_repository() {
        let end = Instant::now() + Duration::from_secs(15);
        if git(&std::env::temp_dir(), &["--version"], end).is_none() {
            return;
        }
        let root = std::env::temp_dir().join(format!("smooth-local-git-{}-{}", std::process::id(), now()));
        fs::create_dir(&root).unwrap();
        struct Temp(PathBuf);
        impl Drop for Temp {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _temp = Temp(root.clone());
        let repo = root.join("repository");
        let linked = root.join("linked");
        fs::create_dir(&repo).unwrap();
        assert!(Command::new("git").current_dir(&repo).args(["init", "-q", "-b", "main"]).status().unwrap().success());
        git(&repo, &["-c", "user.name=Fixture", "-c", "user.email=fixture@example.test", "-c", "commit.gpgsign=false", "commit", "-q", "--allow-empty", "-m", "Fixture"], end).unwrap();
        git(&repo, &["worktree", "add", "-q", "-b", "other", linked.to_str().unwrap()], end).unwrap();
        fs::write(linked.join("untracked.txt"), b"fixture").unwrap();

        let result = activity(&Settings { folders: vec![root.to_string_lossy().into_owned()], emails: "fixture@example.test".into() });
        assert_eq!(result.repos.len(), 1);
        assert_eq!(result.repos[0].changes, Some(true));
        assert_eq!(result.today(Date::of(local_now())), Some(1));
    }
}
