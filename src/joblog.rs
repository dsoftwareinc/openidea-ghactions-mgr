//! Splits a job's raw log into its steps. Ported from dsoftwareinc/gh-actions-manager (`internal/runs/joblog.go`).
//!
//! The log is one stream of timestamped lines and GitHub doesn't say where a step starts, so a line that may start one
//! (a group, or the post-job cleanup) is matched by its time against the times of the steps.

use crate::model::{Job, Millis, Step, parse_time};

/// The IDE refuses a text pane over 1 MiB.
pub const MAX_PANE_BYTES: usize = 1_000_000;
/// Minified files and progress output can make huge lines.
const MAX_LINE_BYTES: usize = 10_000;
/// `2026-12-19T21:20:07.1234567Z ` with the space after it.
const TIMESTAMP_LEN: usize = 29;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobLog {
    pub steps: Vec<StepLog>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepLog {
    pub step: Step,
    /// Readable text: no timestamps, escape sequences or workflow command markers.
    pub text: String,
}

impl JobLog {
    pub fn parse(raw: &str, job: &Job) -> Self {
        let mut steps = job.steps.clone();
        if steps.is_empty() {
            steps.push(Step {
                number: 1,
                name: job.name.clone(),
                ..Step::default()
            });
        }
        steps.sort_by_key(|s| s.number);
        let times: Vec<_> = steps
            .iter()
            .map(|s| (time(&s.started_at), time(&s.completed_at)))
            .collect();
        let mut log: Vec<StepLog> = steps
            .into_iter()
            .map(|step| StepLog {
                step,
                text: String::new(),
            })
            .collect();

        let mut current = 0;
        for line in raw.trim_start_matches('\u{feff}').lines() {
            let (at, text) = split_timestamp(line);
            let may_start_step = [
                "##[group]",
                "Post job cleanup",
                "Cleaning up orphan processes",
            ];
            if let Some(at) = at
                && may_start_step.iter().any(|m| text.contains(m))
            {
                current = step_at(&log, &times, current, at);
            }
            if let Some(line) = readable(text) {
                log[current].text.push_str(&line);
                log[current].text.push('\n');
            }
        }
        Self { steps: log }
    }

    pub fn step(&self, number: u32) -> Option<&StepLog> {
        self.steps.iter().find(|s| s.step.number == number)
    }

    pub fn bytes(&self) -> usize {
        self.steps.iter().map(|s| s.text.len()).sum()
    }

    /// Every step under a heading. The end is kept when it is too long for a pane: that's where a job fails.
    pub fn full_text(&self) -> String {
        let mut sections = Vec::new();
        let mut size = 0;
        for s in self.steps.iter().rev().filter(|s| !s.text.is_empty()) {
            let section = format!(
                "── {} ({}) ──\n{}\n",
                s.step.name,
                s.step.state().label(),
                s.text
            );
            size += section.len();
            sections.push(section);
            if size > MAX_PANE_BYTES {
                break;
            }
        }
        sections.reverse();
        tail(&sections.concat())
    }
}

/// The last lines of `text` that fit in a pane, saying so when some are left out.
pub fn tail(text: &str) -> String {
    if text.len() <= MAX_PANE_BYTES {
        return text.to_owned();
    }
    let mut from = text.len() - MAX_PANE_BYTES;
    while !text.is_char_boundary(from) {
        from += 1;
    }
    let from = text[from..].find('\n').map_or(from, |i| from + i + 1);
    format!(
        "… the start of this log is left out: open it on GitHub to read all of it\n{}",
        &text[from..]
    )
}

fn time(t: &Option<String>) -> Option<Millis> {
    parse_time(t.as_deref()?)
}

/// The step a line logged at `at`, which may start a step, belongs to: `current`, unless that one completed before
/// `at`; then the next one that wasn't skipped.
fn step_at(
    steps: &[StepLog],
    times: &[(Option<Millis>, Option<Millis>)],
    current: usize,
    at: Millis,
) -> usize {
    let (started, completed) = times[current];
    if started.is_some_and(|s| s > at) || completed.is_none_or(|c| c >= at) {
        return current;
    }
    let last = steps.len() - 1;
    (current + 1..last)
        .find(|&i| steps[i].step.conclusion.as_deref() != Some("skipped"))
        .unwrap_or(last)
}

fn split_timestamp(line: &str) -> (Option<Millis>, &str) {
    if line.is_char_boundary(TIMESTAMP_LEN)
        && line.len() >= TIMESTAMP_LEN
        && line.as_bytes()[TIMESTAMP_LEN - 1] == b' '
        && let Some(at) = parse_time(&line[..TIMESTAMP_LEN - 1])
    {
        return (Some(at), &line[TIMESTAMP_LEN..]);
    }
    (None, line)
}

/// A log line as text, or `None` for one that only closes a group.
fn readable(line: &str) -> Option<String> {
    let line = plain(line);
    let text = if line.starts_with("##[endgroup]") {
        return None;
    } else if let Some(t) = line.strip_prefix("##[group]") {
        format!("▾ {t}")
    } else if let Some(t) = line.strip_prefix("##[error]") {
        format!("Error: {t}")
    } else if let Some(t) = line.strip_prefix("##[warning]") {
        format!("Warning: {t}")
    } else if let Some(t) = line.strip_prefix("##[notice]") {
        format!("Notice: {t}")
    } else if let Some(t) = ["##[command]", "[command]", "##[debug]"]
        .iter()
        .find_map(|m| line.strip_prefix(m))
    {
        t.to_owned()
    } else {
        line
    };
    if text.len() <= MAX_LINE_BYTES {
        return Some(text);
    }
    let mut end = MAX_LINE_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    Some(format!("{} …", &text[..end]))
}

/// Drops escape sequences and control characters; like a terminal, keeps what follows the last carriage return, which
/// progress bars use to redraw a line.
fn plain(line: &str) -> String {
    let line = line.trim_end_matches('\r');
    let line = line.rsplit('\r').next().unwrap_or(line);
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.next() {
                // CSI: up to a final byte.
                Some('[') => {
                    while chars
                        .next()
                        .is_some_and(|c| !('\x40'..='\x7e').contains(&c))
                    {}
                }
                // OSC, DCS, SOS, PM, APC: a string ended by BEL or ESC \.
                Some(']' | 'P' | 'X' | '^' | '_') => {
                    while let Some(c) = chars.next() {
                        if c == '\x07' || (c == '\x1b' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\t' => out.push('\t'),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(number: u32, name: &str, conclusion: &str, start: &str, end: &str) -> Step {
        let at = |clock: &str| (!clock.is_empty()).then(|| format!("2026-12-19T{clock}Z"));
        Step {
            number,
            name: name.into(),
            status: Some("completed".into()),
            conclusion: Some(conclusion.into()),
            started_at: at(start),
            completed_at: at(end),
        }
    }

    /// A job whose third step failed and whose fourth was skipped.
    fn job() -> Job {
        Job {
            id: 7,
            name: "test".into(),
            steps: vec![
                step(1, "Set up job", "success", "10:00:00", "10:00:02"),
                step(
                    2,
                    "Run actions/checkout@v5",
                    "success",
                    "10:00:02",
                    "10:00:05",
                ),
                step(3, "Run go test ./...", "failure", "10:00:05", "10:00:10"),
                step(4, "Run deploy", "skipped", "", ""),
                step(9, "Complete job", "success", "10:00:10", "10:00:11"),
            ],
            ..Job::default()
        }
    }

    const LOG: &str = "\u{feff}2026-12-19T10:00:00.1000000Z Current runner version: '2.330.0'\n\
        2026-12-19T10:00:00.2000000Z ##[group]Operating System\n\
        2026-12-19T10:00:00.3000000Z Ubuntu\n\
        2026-12-19T10:00:00.4000000Z ##[endgroup]\n\
        2026-12-19T10:00:02.5000000Z ##[group]Run actions/checkout@v5\n\
        2026-12-19T10:00:02.6000000Z with:\n\
        2026-12-19T10:00:02.7000000Z ##[endgroup]\n\
        2026-12-19T10:00:04.0000000Z Syncing repository\n\
        2026-12-19T10:00:05.5000000Z ##[group]Run go test ./...\n\
        2026-12-19T10:00:05.6000000Z ##[endgroup]\n\
        2026-12-19T10:00:09.0000000Z --- FAIL: TestX\r\n\
        2026-12-19T10:00:09.5000000Z ##[error]Process completed with exit code 1.\n\
        2026-12-19T10:00:10.5000000Z Cleaning up orphan processes";

    #[test]
    fn splits_a_log_into_steps() {
        let log = JobLog::parse(LOG, &job());
        let texts: Vec<_> = log.steps.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Current runner version: '2.330.0'\n▾ Operating System\nUbuntu\n",
                "▾ Run actions/checkout@v5\nwith:\nSyncing repository\n",
                "▾ Run go test ./...\n--- FAIL: TestX\nError: Process completed with exit code 1.\n",
                "",
                "Cleaning up orphan processes\n",
            ]
        );
        assert_eq!(
            log.step(9).unwrap().step.name,
            "Complete job",
            "steps are found by GitHub's number"
        );
    }

    #[test]
    fn a_job_without_steps_has_one_named_after_it() {
        let log = JobLog::parse(
            "no timestamp\n\nlast",
            &Job {
                name: "build".into(),
                ..Job::default()
            },
        );
        assert_eq!(log.steps.len(), 1);
        assert_eq!(
            (log.steps[0].step.name.as_str(), log.steps[0].text.as_str()),
            ("build", "no timestamp\n\nlast\n")
        );
    }

    #[test]
    fn full_text_names_the_steps_that_logged() {
        let text = JobLog::parse(LOG, &job()).full_text();
        assert!(text.starts_with("── Set up job (passed) ──\n"), "{text}");
        assert!(
            text.contains("── Run go test ./... (failed) ──\n▾ Run go test"),
            "{text}"
        );
        assert!(!text.contains("Run deploy"), "{text}");
    }

    #[test]
    fn a_long_log_keeps_its_end_and_fits_the_pane() {
        let mut raw = "é filler line\n".repeat(120_000);
        raw.push_str("the end");
        let log = JobLog::parse(
            &raw,
            &Job {
                name: "j".into(),
                ..Job::default()
            },
        );
        for text in [log.full_text(), tail(&log.steps[0].text)] {
            assert!(text.len() < 1 << 20, "{}", text.len());
            assert!(text.starts_with("… the start of this log is left out"));
            assert!(text.trim_end().ends_with("the end"));
        }
    }

    #[test]
    fn long_lines_are_cut() {
        let line = readable(&"é".repeat(MAX_LINE_BYTES)).unwrap();
        assert!(line.len() < MAX_LINE_BYTES + 10 && line.ends_with("é …"));
    }

    #[test]
    fn lines_become_plain_text() {
        for (raw, want) in [
            ("\x1b[36;1mcolours\x1b[0m go", "colours go"),
            ("a\x1b[2Kb\x1b[1Ac", "abc"),
            ("\x1b]8;;https://x\x07link\x1b]8;;\x1b\\", "link"),
            ("10%\r50%\r100%", "100%"),
            ("done\r", "done"),
            ("bell\x07 nul\0", "bell nul"),
            ("a\x1b[31", "a"),
            ("##[warning]careful", "Warning: careful"),
            ("##[command]/usr/bin/git version", "/usr/bin/git version"),
            ("[INFO] not a marker", "[INFO] not a marker"),
        ] {
            assert_eq!(readable(raw).as_deref(), Some(want), "{raw:?}");
        }
        assert_eq!(readable("##[endgroup]"), None);
    }
}
