//! What GitHub's REST API says about runs, jobs and steps, and how it reads in the tool window.

use serde::Deserialize;

/// Milliseconds since the Unix epoch.
pub type Millis = i64;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Repo {
    #[serde(rename = "nameWithOwner")]
    pub name: String,
    pub url: String,
}

impl Repo {
    /// The server, for `gh api --hostname`: `github.com`, or a GitHub Enterprise Server.
    pub fn host(&self) -> &str {
        let rest = self
            .url
            .split_once("://")
            .map_or(self.url.as_str(), |(_, r)| r);
        rest.split('/').next().unwrap_or(rest)
    }

    /// GitHub takes names in any case.
    pub fn same(&self, other: &Self) -> bool {
        self.url.eq_ignore_ascii_case(&other.url)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Run {
    pub id: u64,
    /// The workflow's name. GitHub leaves it out for a workflow without one.
    pub name: Option<String>,
    pub display_title: String,
    pub status: Option<String>,
    pub conclusion: Option<String>,
    pub event: String,
    pub head_branch: Option<String>,
    pub head_sha: String,
    pub run_number: u64,
    pub run_attempt: Option<u64>,
    pub run_started_at: Option<String>,
    pub updated_at: String,
    pub html_url: String,
    pub actor: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Job {
    pub id: u64,
    pub name: String,
    pub status: Option<String>,
    pub conclusion: Option<String>,
    pub created_at: Option<String>,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    pub html_url: Option<String>,
    pub runner_name: Option<String>,
    pub runner_group_name: Option<String>,
    pub run_attempt: Option<u64>,
    pub head_branch: Option<String>,
    pub head_sha: Option<String>,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub steps: Vec<Step>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Step {
    pub number: u32,
    pub name: String,
    pub status: Option<String>,
    pub conclusion: Option<String>,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Artifact {
    pub id: u64,
    pub name: String,
    pub size_in_bytes: u64,
    #[serde(default)]
    pub expired: bool,
    pub expires_at: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Annotation {
    /// `failure`, `warning` or `notice`.
    pub annotation_level: Option<String>,
    pub title: Option<String>,
    pub message: Option<String>,
    pub path: Option<String>,
    pub start_line: Option<u32>,
}

/// Where a run, job or step stands, from GitHub's `status` and `conclusion`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Queued,
    Running,
    Waiting,
    Success,
    Failure,
    Cancelled,
    Skipped,
}

impl State {
    pub fn of(status: Option<&str>, conclusion: Option<&str>) -> Self {
        match (status, conclusion) {
            (_, Some("success")) => Self::Success,
            (_, Some("failure" | "timed_out" | "startup_failure")) => Self::Failure,
            (_, Some("cancelled")) => Self::Cancelled,
            (_, Some("action_required")) => Self::Waiting,
            (_, Some(_)) | (Some("completed"), None) => Self::Skipped,
            (Some("in_progress"), None) => Self::Running,
            (Some("waiting"), None) => Self::Waiting,
            _ => Self::Queued,
        }
    }

    /// The file in `icons/`, as in the JetBrains plugin.
    pub fn icon(self) -> &'static str {
        match self {
            Self::Queued => "watch",
            Self::Running => "in-progress",
            Self::Waiting => "review",
            Self::Success => "checkmark",
            Self::Failure => "x",
            Self::Cancelled => "cancelled",
            Self::Skipped => "skipped",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Success => "passed",
            Self::Failure => "failed",
            Self::Cancelled => "cancelled",
            Self::Skipped => "skipped",
        }
    }
}

impl Run {
    pub fn state(&self) -> State {
        State::of(self.status.as_deref(), self.conclusion.as_deref())
    }

    pub fn completed(&self) -> bool {
        self.status.as_deref() == Some("completed")
    }

    pub fn duration(&self, now: Millis) -> Option<String> {
        let start = self.run_started_at.as_deref()?;
        elapsed(
            start,
            self.completed().then_some(self.updated_at.as_str()),
            now,
        )
    }
}

impl Job {
    pub fn state(&self) -> State {
        State::of(self.status.as_deref(), self.conclusion.as_deref())
    }

    pub fn completed(&self) -> bool {
        self.status.as_deref() == Some("completed")
    }

    pub fn duration(&self, now: Millis) -> Option<String> {
        elapsed(
            self.started_at.as_deref()?,
            self.completed_at.as_deref(),
            now,
        )
    }

    /// `main @ 0c8853f`
    pub fn commit(&self) -> Option<String> {
        let sha: String = self.head_sha.as_ref()?.chars().take(7).collect();
        Some(match &self.head_branch {
            Some(branch) => format!("{branch} @ {sha}"),
            None => sha,
        })
    }
}

impl Step {
    pub fn state(&self) -> State {
        State::of(self.status.as_deref(), self.conclusion.as_deref())
    }

    pub fn duration(&self, now: Millis) -> Option<String> {
        elapsed(
            self.started_at.as_deref()?,
            self.completed_at.as_deref(),
            now,
        )
    }
}

impl Artifact {
    pub fn detail(&self, now: Millis) -> String {
        let size = human_size(self.size_in_bytes);
        if self.expired {
            return format!("{size} · expired");
        }
        match self.expires_at.as_deref().and_then(parse_time) {
            Some(end) => match (end - now).max(0) / 86_400_000 {
                0 => format!("{size} · expires today"),
                1 => format!("{size} · expires in 1 day"),
                days => format!("{size} · expires in {days} days"),
            },
            None => size,
        }
    }

    /// `expired on Dec 1`, if it did.
    pub fn expired(&self, now: Millis) -> Option<String> {
        let end = self.expires_at.as_deref();
        if !self.expired && end.and_then(parse_time).is_none_or(|end| end > now) {
            return None;
        }
        Some(
            end.and_then(month_and_day)
                .map_or_else(|| "expired".into(), |day| format!("expired on {day}")),
        )
    }

    /// Whether a folder can be named after it. The name comes from the workflow.
    pub fn has_plain_name(&self) -> bool {
        !matches!(self.name.as_str(), "" | "." | "..")
            && !self.name.contains(['/', '\\', ':'])
            && !self.name.contains(char::is_control)
    }
}

impl Annotation {
    /// Failures first, then warnings, then the rest.
    pub fn rank(&self) -> u8 {
        match self.annotation_level.as_deref() {
            Some("failure") => 0,
            Some("warning") => 1,
            _ => 2,
        }
    }

    pub fn icon(&self) -> &'static str {
        ["error", "warning", "info"][usize::from(self.rank())]
    }

    /// The file and 0-based line it is about. GitHub says `.github` for one about the workflow as a whole.
    pub fn location(&self) -> Option<(&str, u32)> {
        let path = self.path.as_deref().filter(|p| *p != ".github")?;
        let inside = !path.is_empty()
            && !path.contains(['\\', ':'])
            && path.split('/').all(|part| !matches!(part, "" | "." | ".."));
        inside.then(|| (path, self.start_line.unwrap_or(1).saturating_sub(1)))
    }
}

fn human_size(bytes: u64) -> String {
    let mut size = bytes as f64;
    for unit in ["B", "KB", "MB"] {
        if size < 1000.0 {
            return if unit == "B" {
                format!("{bytes} B")
            } else {
                format!("{size:.1} {unit}")
            };
        }
        size /= 1000.0;
    }
    format!("{size:.1} GB")
}

fn elapsed(start: &str, end: Option<&str>, now: Millis) -> Option<String> {
    let start = parse_time(start)?;
    let end = match end {
        Some(e) => parse_time(e)?,
        None => now,
    };
    Some(human_duration((end - start).max(0) / 1000))
}

pub fn human_duration(seconds: i64) -> String {
    match (seconds / 3600, seconds / 60 % 60, seconds % 60) {
        (0, 0, s) => format!("{s}s"),
        (0, m, s) => format!("{m}m {s}s"),
        (h, m, _) => format!("{h}h {m}m"),
    }
}

/// `5m ago`: how long before `now` a GitHub time is.
pub fn ago(time: &str, now: Millis) -> Option<String> {
    let s = (now - parse_time(time)?).max(0) / 1000;
    Some(match s {
        0..60 => "just now".into(),
        60..3600 => format!("{}m ago", s / 60),
        3600..86_400 => format!("{}h ago", s / 3600),
        _ => format!("{}d ago", s / 86_400),
    })
}

/// `Dec 1`, in UTC.
fn month_and_day(time: &str) -> Option<String> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    parse_time(time)?;
    let month: usize = time[5..7].parse().ok()?;
    let day: u32 = time[8..10].parse().ok()?;
    Some(format!("{} {day}", MONTHS[month - 1]))
}

/// Reads GitHub's UTC times: `2026-12-19T21:20:07Z`, with or without a fraction of a second.
pub fn parse_time(s: &str) -> Option<Millis> {
    let b = s.as_bytes();
    if !s.is_ascii() || b.len() < 20 || b[b.len() - 1] != b'Z' {
        return None;
    }
    if (b[4], b[7], b[10], b[13], b[16]) != (b'-', b'-', b'T', b':', b':') {
        return None;
    }
    let digits = |r: std::ops::Range<usize>| {
        let part = &s[r];
        part.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| part.parse::<i64>().ok())
            .flatten()
    };
    let (year, month, day) = (digits(0..4)?, digits(5..7)?, digits(8..10)?);
    let (hour, minute, second) = (digits(11..13)?, digits(14..16)?, digits(17..19)?);
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let millis = match b[19] {
        b'Z' if b.len() == 20 => 0,
        b'.' => {
            let fraction = &s[20..s.len() - 1];
            if fraction.is_empty() || !fraction.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            format!("{fraction:0<3}")[..3].parse().ok()?
        }
        _ => return None,
    };
    // Days since 1970-01-01, counting years from March so that the leap day comes last.
    let y = if month <= 2 { year - 1 } else { year };
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = y * 365 + y / 4 - y / 100 + y / 400 + day_of_year - 719_468;
    Some((((days * 24 + hour) * 60 + minute) * 60 + second) * 1000 + millis)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_github_times() {
        assert_eq!(parse_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_time("2000-02-29T00:00:00Z"), Some(951_782_400_000));
        assert_eq!(parse_time("2024-01-01T00:00:00Z"), Some(1_704_067_200_000));
        assert_eq!(
            parse_time("2024-01-01T00:00:00.1234567Z"),
            Some(1_704_067_200_123)
        );
        assert_eq!(
            parse_time("2024-01-01T00:00:00.5Z"),
            Some(1_704_067_200_500)
        );
        for bad in [
            "",
            "now",
            "2024-01-01 00:00:00Z",
            "2024-13-01T00:00:00Z",
            "2024-01-01T00:00:00.Z",
            "é024-01-01T00:00:0Z",
        ] {
            assert_eq!(parse_time(bad), None, "{bad}");
        }
    }

    #[test]
    fn durations_and_ages() {
        assert_eq!(human_duration(5), "5s");
        assert_eq!(human_duration(125), "2m 5s");
        assert_eq!(human_duration(3725), "1h 2m");
        let now = parse_time("2026-12-19T12:00:00Z").unwrap();
        assert_eq!(ago("2026-12-19T11:59:30Z", now).unwrap(), "just now");
        assert_eq!(ago("2026-12-19T09:00:00Z", now).unwrap(), "3h ago");
        assert_eq!(
            ago("2026-12-19T12:00:09Z", now).unwrap(),
            "just now",
            "the server's clock may be ahead"
        );
    }

    #[test]
    fn a_running_job_counts_up_to_now() {
        let now = parse_time("2026-12-19T12:00:00Z").unwrap();
        let mut job = Job {
            started_at: Some("2026-12-19T11:59:00Z".into()),
            ..Job::default()
        };
        assert_eq!(job.duration(now).unwrap(), "1m 0s");
        job.completed_at = Some("2026-12-19T11:59:10Z".into());
        assert_eq!(job.duration(now).unwrap(), "10s");
    }

    #[test]
    fn states() {
        for (status, conclusion, want) in [
            (Some("queued"), None, State::Queued),
            (Some("pending"), None, State::Queued),
            (Some("in_progress"), None, State::Running),
            (Some("waiting"), None, State::Waiting),
            (Some("completed"), Some("success"), State::Success),
            (Some("completed"), Some("timed_out"), State::Failure),
            (Some("completed"), Some("cancelled"), State::Cancelled),
            (Some("completed"), Some("neutral"), State::Skipped),
            (None, None, State::Queued),
        ] {
            assert_eq!(
                State::of(status, conclusion),
                want,
                "{status:?} {conclusion:?}"
            );
        }
    }

    #[test]
    fn artifacts_say_their_size_and_expiry() {
        let now = parse_time("2026-12-19T12:00:00Z").unwrap();
        let mut a = Artifact {
            size_in_bytes: 12_345_678,
            expires_at: Some("2026-12-21T13:00:00Z".into()),
            ..Artifact::default()
        };
        assert_eq!(a.detail(now), "12.3 MB · expires in 2 days");
        a.expired = true;
        a.size_in_bytes = 512;
        assert_eq!(a.detail(now), "512 B · expired");
        assert_eq!(human_size(3_000_000_000), "3.0 GB");
    }

    #[test]
    fn annotations_only_lead_to_files_of_the_project() {
        let at = |path: &str| {
            Annotation {
                path: Some(path.into()),
                start_line: Some(42),
                ..Annotation::default()
            }
            .location()
            .map(|(path, line)| (path.to_owned(), line))
        };
        assert_eq!(at("src/app.py"), Some(("src/app.py".into(), 41)));
        for bad in [
            "",
            ".github",
            "/etc/passwd",
            "../x",
            "a/../../x",
            "C:\\x",
            "a//b",
        ] {
            assert_eq!(at(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_host_of_a_repository() {
        let repo = |url: &str| Repo {
            name: "o/r".into(),
            url: url.into(),
        };
        assert_eq!(repo("https://github.com/o/r").host(), "github.com");
        assert_eq!(
            repo("https://ghe.example.com:8443/o/r").host(),
            "ghe.example.com:8443"
        );
    }
}
