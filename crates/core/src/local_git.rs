//! Local Git activity. Tracking references can be stale and are never fetched here.
use crate::date::Date;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub folders: Vec<String>,
    pub emails: String,
}

#[derive(Debug, Default)]
pub struct Repo {
    pub name: String,
    pub commits: BTreeSet<String>,
    pub today: BTreeSet<String>,
    pub last: Option<i64>,
    pub changes: Option<bool>,
    pub ahead: Option<u64>,
}

#[derive(Debug, Default)]
pub struct Activity {
    pub day: Option<Date>,
    pub count_today: usize,
    pub repos: Vec<Repo>,
    pub missing_git: bool,
    pub limited: bool,
}

impl Activity {
    pub fn today(&self, day: Date) -> Option<usize> {
        (self.day == Some(day)).then_some(self.count_today)
    }

    pub fn finish(&mut self) {
        let mut today = BTreeSet::new();
        for repo in &mut self.repos {
            today.append(&mut repo.today);
            repo.commits.clear();
        }
        self.count_today = today.len();
    }
}

pub fn read_log(repo: &mut Repo, log: &str, emails: &[&str], today: Date, local: impl Fn(i64) -> i64) {
    for line in log.lines() {
        let mut fields = line.split('\0');
        let (Some(hash), Some(email), Some(at)) = (fields.next(), fields.next(), fields.next().and_then(|s| s.parse().ok())) else { continue };
        if !emails.iter().any(|e| e.eq_ignore_ascii_case(email)) || !repo.commits.insert(hash.to_owned()) {
            continue;
        }
        let at = local(at);
        repo.last = repo.last.max(Some(at));
        if Date::of(at) == today {
            repo.today.insert(hash.to_owned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifies_local_days_and_counts_a_hash_once_across_checkouts() {
        let today = Date::new(2026, 12, 28);
        let at = today.at(0) - 60;
        let log = format!("a\0ALICE@example.test\0{at}\na\0alice@example.test\0{at}\nb\0bob@example.test\0{at}\nc\0unlisted@example.test\0{at}");
        let mut activity = Activity { day: Some(today), repos: vec![Repo::default(), Repo::default()], ..Default::default() };
        for repo in &mut activity.repos {
            read_log(repo, &log, &["alice@example.test", "bob@example.test"], today, |t| t + 3600);
            assert_eq!(repo.last, Some(at + 3600));
        }
        activity.finish();
        assert_eq!(activity.today(today), Some(2));
        assert_eq!(activity.today(today.add(1)), None);
    }
}
