//! Calendars from GitHub. One authoritative count per date, regardless of repository visibility.
use crate::date::Date;
use serde_json::Value;

pub type Day = (Date, u8, u32);

#[derive(Debug, Default, PartialEq)]
pub struct Calendar {
    pub account: Option<String>,
    pub login: String,
    pub days: Vec<Day>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    MissingCli,
    SignIn,
    Permission,
    RateLimit,
    Unavailable,
}

pub struct Answer {
    pub account: Option<String>,
    pub calendar: Result<Calendar, Error>,
    pub retry_after: Option<u64>,
}

#[derive(Default)]
pub struct Sync {
    pub calendar: Calendar,
    pub at: Option<i64>,
    pub refreshing: bool,
    pub error: Option<Error>,
}

impl Sync {
    pub fn received(&mut self, answer: Answer, at: i64) {
        self.refreshing = false;
        self.error = answer.calendar.as_ref().err().copied();
        match answer.calendar {
            Ok(calendar) => {
                self.calendar = calendar;
                self.at = Some(at);
            }
            Err(error) => {
                let changed = answer.account.is_some() && answer.account != self.calendar.account;
                if changed || matches!(error, Error::SignIn | Error::MissingCli | Error::Permission) {
                    self.calendar = Calendar::default();
                    self.at = None;
                }
            }
        }
    }
}

impl Answer {
    pub fn failed(error: Error) -> Self {
        Self { account: None, calendar: Err(error), retry_after: None }
    }
}

pub fn username(name: &str) -> bool {
    !name.is_empty() && name.len() <= 39 && name.bytes().all(|ch| ch.is_ascii_alphanumeric() || ch == b'-')
}

/// The signed-in viewer's calendar is authoritative. Restricted contributions are not added again.
pub fn authenticated(output: &str, now: i64) -> Answer {
    let output = output.replace("\r\n", "\n");
    let Some((headers, body)) = output.split_once("\n\n") else {
        return Answer::failed(Error::Unavailable);
    };
    let Some(code) = headers.lines().next().and_then(|line| line.split_whitespace().nth(1)).and_then(|code| code.parse::<u16>().ok()) else {
        return Answer::failed(Error::Unavailable);
    };
    let header = |name: &str| headers.lines().filter_map(|line| line.split_once(':')).find_map(|(k, v)| k.eq_ignore_ascii_case(name).then(|| v.trim()));
    let json = serde_json::from_str::<Value>(body).unwrap_or_default();
    let viewer = &json["data"]["viewer"];
    let account = viewer["id"].as_str().filter(|id| !id.is_empty()).map(str::to_owned);
    let errors = json["errors"].as_array().map(Vec::as_slice).unwrap_or_default();
    let has_error = |kind| errors.iter().any(|error| error["type"].as_str() == Some(kind) || error["extensions"]["type"].as_str() == Some(kind));
    let retry = header("retry-after").and_then(|v| v.parse::<u64>().ok());
    let reset = header("x-ratelimit-reset").and_then(|v| v.parse::<i64>().ok()).map(|v| v.saturating_sub(now).max(0) as u64);
    let exhausted = header("x-ratelimit-remaining") == Some("0");
    let secondary = json["message"].as_str().is_some_and(|message| message.to_ascii_lowercase().contains("rate limit"));
    let rate_limited = code == 429 || has_error("RATE_LIMITED") || code == 403 && (retry.is_some() || exhausted || secondary);
    let retry_after = if exhausted || rate_limited { Some(retry.or(reset).unwrap_or(3600).max(60)) } else { None };
    let calendar = match code {
        _ if rate_limited => Err(Error::RateLimit),
        401 => Err(Error::SignIn),
        _ if header("x-github-sso").is_some() || code == 403 || has_error("FORBIDDEN") => Err(Error::Permission),
        200 if errors.is_empty() => days(viewer, &account).ok_or(Error::Unavailable),
        _ => Err(Error::Unavailable),
    };
    Answer { account, calendar, retry_after }
}

fn days(viewer: &Value, account: &Option<String>) -> Option<Calendar> {
    let account = account.clone()?;
    let login = viewer["login"].as_str().filter(|name| username(name))?.to_owned();
    let weeks = viewer["contributionsCollection"]["contributionCalendar"]["weeks"].as_array()?;
    let mut days = Vec::new();
    for week in weeks {
        for day in week["contributionDays"].as_array()? {
            let key = day["date"].as_str()?;
            let date = Date::parse(key).filter(|d| d.key() == key)?;
            let level = match day["contributionLevel"].as_str()? {
                "NONE" => 0,
                "FIRST_QUARTILE" => 1,
                "SECOND_QUARTILE" => 2,
                "THIRD_QUARTILE" => 3,
                "FOURTH_QUARTILE" => 4,
                _ => return None,
            };
            days.push((date, level, u32::try_from(day["contributionCount"].as_u64()?).ok()?));
        }
    }
    days.sort_unstable();
    if days.is_empty() || days.len() > 53 * 7 || days.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return None;
    }
    Some(Calendar { account: Some(account), login, days })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SUCCESS: &str = r#"HTTP/2.0 200 OK

{"data":{"viewer":{"id":"viewer-a","login":"test-user","contributionsCollection":{"restrictedContributionsCount":4,"contributionCalendar":{"weeks":[{"contributionDays":[{"date":"2026-12-25","contributionCount":4,"contributionLevel":"THIRD_QUARTILE"},{"date":"2026-12-24","contributionCount":0,"contributionLevel":"NONE"}]}]}}}}}"#;

    #[test]
    fn calendar_counts_each_day_once_and_keeps_real_zeroes() {
        let answer = authenticated(SUCCESS, 0);
        let calendar = answer.calendar.unwrap();
        assert_eq!(calendar.account.as_deref(), Some("viewer-a"));
        assert_eq!(calendar.days, vec![(Date::new(2026, 12, 24), 0, 0), (Date::new(2026, 12, 25), 3, 4)]);
        assert_eq!(authenticated(&SUCCESS.replace("2026-12-24", "2026-12-25"), 0).calendar, Err(Error::Unavailable));
        assert_eq!(authenticated("HTTP/2.0 200 OK\n\n{}", 0).calendar, Err(Error::Unavailable));
    }

    #[test]
    fn rate_limits_and_permissions_are_distinct() {
        assert_eq!(authenticated("HTTP/2.0 401 Unauthorized\n\n{}", 0).calendar, Err(Error::SignIn));
        assert_eq!(authenticated("HTTP/2.0 403 Forbidden\nX-GitHub-SSO: required\n\n{}", 0).calendar, Err(Error::Permission));
        assert_eq!(authenticated("HTTP/2.0 200 OK\n\n{\"errors\":[{\"type\":\"FORBIDDEN\"}]}", 0).calendar, Err(Error::Permission));
        let answer = authenticated("HTTP/2.0 403 Forbidden\r\nX-RateLimit-Remaining: 0\r\nX-RateLimit-Reset: 400\r\n\r\n{}", 100);
        assert_eq!(answer.calendar, Err(Error::RateLimit));
        assert_eq!(answer.retry_after, Some(300));
        let answer = authenticated("HTTP/2.0 429 Too Many Requests\nRetry-After: 120\n\n{}", 0);
        assert_eq!(answer.calendar, Err(Error::RateLimit));
        assert_eq!(answer.retry_after, Some(120));
        let answer = authenticated("HTTP/2.0 403 Forbidden\n\n{\"message\":\"Secondary rate limit exceeded\"}", 0);
        assert_eq!(answer.calendar, Err(Error::RateLimit));
    }

    #[test]
    fn retains_the_last_sync_on_temporary_failure_and_isolates_accounts() {
        let mut sync = Sync::default();
        sync.received(authenticated(SUCCESS, 0), 10);
        sync.received(Answer::failed(Error::Unavailable), 20);
        assert_eq!(sync.at, Some(10));
        assert_eq!(sync.calendar.days.len(), 2);
        let mut changed = Answer::failed(Error::Unavailable);
        changed.account = Some("viewer-b".into());
        sync.received(changed, 30);
        assert!(sync.calendar.days.is_empty());
        assert_eq!(sync.at, None);
        sync.received(authenticated(SUCCESS, 0), 40);
        sync.received(Answer::failed(Error::SignIn), 50);
        assert!(sync.calendar.days.is_empty());
    }
}
