//! Splits a job's raw log into its steps. Ported from dsoftwareinc/gh-actions-manager (`internal/runs/joblog.go`).
//!
//! The log is one stream of timestamped lines and GitHub doesn't say where a step starts, so a line that may start one
//! (a group, or the post-job cleanup) is matched by its time against the times of the steps.

use std::ops::Range;

use serde::{Serialize, Serializer};

use crate::model::{Job, Millis, Step, parse_time};

/// How much of a log the tool window shows. A message to the page may have 8 MiB, and quotes and line breaks take two
/// bytes there.
const MAX_SHOWN_BYTES: usize = 3_000_000;
/// Minified files and progress output can make huge lines.
const MAX_LINE_BYTES: usize = 10_000;
/// The log viewer gets the log in parts of this size, so that a part fits a message even if every byte is escaped.
const PART_BYTES: usize = 1 << 20;
const PART_LINES: usize = 50_000;
/// `2026-12-19T21:20:07.1234567Z ` with the space after it.
const TIMESTAMP_LEN: usize = 29;

/// GitHub's text of a job's log, and where its steps are in there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobLog {
    raw: String,
    /// It was too long to read to its end.
    pub cut: bool,
    pub steps: Vec<StepLog>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepLog {
    pub step: Step,
    range: Range<usize>,
    /// How many of its lines are marked as an error.
    pub errors: usize,
}

impl StepLog {
    pub fn is_empty(&self) -> bool {
        self.range.is_empty()
    }
}

/// Some lines of a step for the log viewer.
#[derive(Debug, PartialEq, Serialize)]
pub struct Part {
    pub lines: Vec<Line>,
    /// Where the next part starts, if there is one.
    pub next: Option<usize>,
}

/// Goes to the page as `[time, kind, text, spans]`.
#[derive(Debug, PartialEq)]
pub struct Line {
    at: Option<Millis>,
    kind: Kind,
    text: String,
    spans: Vec<Span>,
}

/// What GitHub's marker at the start of a line says about it. The page knows them by their numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Plain,
    Group,
    EndGroup,
    Error,
    Warning,
    Notice,
    Command,
    Debug,
}

const MARKERS: [(&str, Kind); 8] = [
    ("##[group]", Kind::Group),
    ("##[endgroup]", Kind::EndGroup),
    ("##[error]", Kind::Error),
    ("##[warning]", Kind::Warning),
    ("##[notice]", Kind::Notice),
    ("##[command]", Kind::Command),
    ("[command]", Kind::Command),
    ("##[debug]", Kind::Debug),
];

impl Kind {
    /// With the length of the marker.
    fn of(line: &str) -> (Self, usize) {
        MARKERS
            .iter()
            .find(|(marker, _)| line.starts_with(marker))
            .map_or((Self::Plain, 0), |(marker, kind)| (*kind, marker.len()))
    }
}

impl Serialize for Line {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let kind = self.kind as u8;
        if self.spans.is_empty() {
            (self.at, kind, &self.text).serialize(serializer)
        } else {
            (self.at, kind, &self.text, &self.spans).serialize(serializer)
        }
    }
}

impl JobLog {
    pub fn parse(raw: String, job: &Job, cut: bool) -> Self {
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
        let mut offset = raw.len() - raw.trim_start_matches('\u{feff}').len();
        let mut steps: Vec<StepLog> = steps
            .into_iter()
            .map(|step| StepLog {
                step,
                range: offset..offset,
                errors: 0,
            })
            .collect();

        // Steps only follow each other, so each has one piece of the text.
        let mut current = 0;
        for line in raw[offset..].split_inclusive('\n') {
            let (at, text) = split_timestamp(line);
            let may_start_step = [
                "##[group]",
                "Post job cleanup",
                "Cleaning up orphan processes",
            ];
            if let Some(at) = at
                && may_start_step.iter().any(|m| text.contains(m))
            {
                let next = step_at(&steps, &times, current, at);
                if next != current {
                    current = next;
                    steps[current].range = offset..offset;
                }
            }
            offset += line.len();
            let step = &mut steps[current];
            step.range.end = offset;
            if text.contains("##[error]") && Kind::of(&plain(text)).0 == Kind::Error {
                step.errors += 1;
            }
        }
        Self { raw, cut, steps }
    }

    pub fn bytes(&self) -> usize {
        self.raw.len()
    }

    pub fn is_empty(&self) -> bool {
        self.steps.iter().all(StepLog::is_empty)
    }

    /// Each step and its text for the tool window. The end is kept when it is too long to show: that's where a job
    /// fails.
    pub fn shown(&self) -> Vec<(&Step, String)> {
        let mut room = MAX_SHOWN_BYTES;
        let mut steps: Vec<_> = self
            .steps
            .iter()
            .rev()
            .map(|s| {
                let text = self.readable(s);
                let shown = tail(&text, room);
                room = room.saturating_sub(text.len());
                (&s.step, shown)
            })
            .collect();
        steps.reverse();
        if self.cut
            && let Some((_, text)) = steps.iter_mut().rfind(|(_, text)| !text.is_empty())
        {
            text.push_str(
                "… the rest of this log is left out: open it on GitHub to read all of it\n",
            );
        }
        steps
    }

    /// No timestamps, escape sequences or workflow command markers.
    fn readable(&self, step: &StepLog) -> String {
        let mut text = String::new();
        for line in self.raw[step.range.clone()].lines() {
            if let Some(line) = readable(split_timestamp(line).1) {
                text.push_str(&line);
                text.push('\n');
            }
        }
        text
    }

    /// The lines of a step from this place on, as many as fit a message.
    pub fn part(&self, step: u32, from: usize) -> Option<Part> {
        let step = self.steps.iter().find(|s| s.step.number == step)?;
        let text = &self.raw[step.range.clone()];
        let (before, rest) = (text.get(..from)?, text.get(from..)?);
        // A color goes on until it is changed, also over lines.
        let mut style = Style::default();
        for line in before.lines().filter(|l| l.contains('\x1b')) {
            styled(line, &mut style);
        }
        let mut lines = Vec::new();
        let mut end = from;
        for line in rest.split_inclusive('\n') {
            if end - from >= PART_BYTES || lines.len() >= PART_LINES {
                break;
            }
            end += line.len();
            lines.push(viewed(line.trim_end_matches('\n'), &mut style));
        }
        Some(Part {
            lines,
            next: (end < text.len()).then_some(end),
        })
    }

    /// GitHub's own text from this place on, as much as fits a message, and where the next part starts.
    pub fn raw_part(&self, from: usize) -> Option<(&str, Option<usize>)> {
        let rest = self.raw.get(from..)?;
        let end = rest.floor_char_boundary(PART_BYTES);
        Some((&rest[..end], (end < rest.len()).then_some(from + end)))
    }

    /// What the log viewer shows of a step or of the whole log, without colors, to paste it elsewhere.
    pub fn copied(&self, step: Option<u32>) -> String {
        let mut text = String::new();
        for s in &self.steps {
            if step.is_some_and(|n| n != s.step.number) {
                continue;
            }
            for line in self.raw[s.range.clone()].lines() {
                let line = plain(split_timestamp(line).1);
                match Kind::of(&line) {
                    (Kind::EndGroup, _) => continue,
                    (Kind::Group, marker) => text.push_str(&line[marker..]),
                    _ => text.push_str(&line),
                }
                text.push('\n');
            }
        }
        text
    }
}

/// A line of the log viewer. Its marker stays, but for groups: the page shows those its own way.
fn viewed(line: &str, style: &mut Style) -> Line {
    let (at, line) = split_timestamp(line);
    let (mut text, mut spans) = styled(line, style);
    let (kind, marker) = Kind::of(&text);
    if matches!(kind, Kind::Group | Kind::EndGroup) {
        text.drain(..marker);
        spans.retain_mut(|s| {
            // Markers are ASCII, so their length is the same in the page's units.
            s.from = s.from.saturating_sub(marker as u32);
            s.to = s.to.saturating_sub(marker as u32);
            s.from < s.to
        });
    }
    if text.len() > MAX_LINE_BYTES {
        let end = text.floor_char_boundary(MAX_LINE_BYTES);
        let left = text.len() - end;
        text.truncate(end);
        let units = text.encode_utf16().count() as u32;
        spans.retain_mut(|s| {
            s.to = s.to.min(units);
            s.from < s.to
        });
        text.push_str(&format!(" … {left} more bytes: save the log to read them"));
    }
    Line {
        at,
        kind,
        text,
        spans,
    }
}

/// The last lines of `text` that fit in `max` bytes, saying so when some are left out.
fn tail(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let from = text.ceil_char_boundary(text.len() - max);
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
    let end = text.floor_char_boundary(MAX_LINE_BYTES);
    Some(format!("{} …", &text[..end]))
}

/// A line without escape sequences and control characters.
fn plain(line: &str) -> String {
    styled(line, &mut Style::default()).0
}

/// The text of a line and the colors in it, starting from the style of what came before. Like a terminal, it keeps what
/// follows the last carriage return, which progress bars use to redraw a line.
fn styled(line: &str, style: &mut Style) -> (String, Vec<Span>) {
    let mut out = String::with_capacity(line.len());
    let mut spans = Vec::new();
    // Where the current style began and where the text ends, in the page's units.
    let (mut from, mut at) = (0, 0);
    let mut chars = line.trim_end_matches('\r').chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.next() {
                // CSI: up to a final byte.
                Some('[') => {
                    let mut parameters = String::new();
                    let end = chars.by_ref().find(|c| {
                        let end = ('\x40'..='\x7e').contains(c);
                        if !end {
                            parameters.push(*c);
                        }
                        end
                    });
                    if end == Some('m') {
                        style.add_span(from, at, &mut spans);
                        from = at;
                        style.change(&parameters);
                    }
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
            '\r' => {
                out.clear();
                spans.clear();
                (from, at) = (0, 0);
            }
            c if c.is_control() && c != '\t' => {}
            c => {
                out.push(c);
                at += c.len_utf16() as u32;
            }
        }
    }
    style.add_span(from, at, &mut spans);
    (out, spans)
}

/// What escape sequences set for the text after them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Style {
    foreground: Option<Color>,
    background: Option<Color>,
    bold: bool,
    italic: bool,
    underline: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Color {
    /// One of the 16 that a theme defines.
    Theme(u8),
    Rgb(u8, u8, u8),
}

/// A piece of a line with one style. Goes to the page as `[from, to, foreground, background, flags]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Span {
    /// In UTF-16 code units, as JavaScript counts.
    from: u32,
    to: u32,
    style: Style,
}

impl Style {
    fn add_span(&self, from: u32, to: u32, spans: &mut Vec<Span>) {
        if from < to && *self != Self::default() {
            spans.push(Span {
                from,
                to,
                style: *self,
            });
        }
    }

    /// Follows a `CSI … m` sequence. What it doesn't know is left out.
    fn change(&mut self, parameters: &str) {
        // `38:2::1:2:3` is another way to write `38;2;1;2;3`, with an empty color space.
        let mut codes = parameters.split(';');
        while let Some(code) = codes.next() {
            if let Some((ground @ ("38" | "48"), color)) = code.split_once(':') {
                let color: Vec<&str> = color.split(':').collect();
                let color = match color[..] {
                    ["2", _, r, g, b, ..] | ["2", r, g, b] => Color::rgb(r, g, b),
                    ["5", n, ..] => Color::indexed(n),
                    _ => None,
                };
                self.paint(ground, color);
                continue;
            }
            // `4:3` is an underline too, a curly one.
            let code = code.split(':').next().unwrap_or_default();
            let number = if code.is_empty() {
                0
            } else {
                let Ok(number) = code.parse::<u16>() else {
                    continue;
                };
                number
            };
            match number {
                0 => *self = Self::default(),
                1 => self.bold = true,
                3 => self.italic = true,
                4 | 21 => self.underline = true,
                22 => self.bold = false,
                23 => self.italic = false,
                24 => self.underline = false,
                30..=37 => self.foreground = Some(Color::Theme(number as u8 - 30)),
                90..=97 => self.foreground = Some(Color::Theme(number as u8 - 90 + 8)),
                40..=47 => self.background = Some(Color::Theme(number as u8 - 40)),
                100..=107 => self.background = Some(Color::Theme(number as u8 - 100 + 8)),
                39 => self.foreground = None,
                49 => self.background = None,
                38 | 48 => {
                    let mut next = || codes.next().unwrap_or_default();
                    let color = match next() {
                        "2" => {
                            let (r, g, b) = (next(), next(), next());
                            Color::rgb(r, g, b)
                        }
                        "5" => Color::indexed(next()),
                        _ => None,
                    };
                    self.paint(code, color);
                }
                _ => {}
            }
        }
    }

    fn paint(&mut self, ground: &str, color: Option<Color>) {
        if color.is_some() {
            if ground == "38" {
                self.foreground = color;
            } else {
                self.background = color;
            }
        }
    }
}

impl Color {
    fn rgb(r: &str, g: &str, b: &str) -> Option<Self> {
        Some(Self::Rgb(r.parse().ok()?, g.parse().ok()?, b.parse().ok()?))
    }

    /// One of xterm's 256: the theme's, a cube of 6 × 6 × 6, and greys.
    fn indexed(n: &str) -> Option<Self> {
        let n: u8 = n.parse().ok()?;
        Some(match n {
            0..=15 => Self::Theme(n),
            16..=231 => {
                let level = |n: u8| if n == 0 { 0 } else { 55 + 40 * n };
                let n = n - 16;
                Self::Rgb(level(n / 36), level(n / 6 % 6), level(n % 6))
            }
            232..=255 => {
                let grey = 8 + 10 * (n - 232);
                Self::Rgb(grey, grey, grey)
            }
        })
    }
}

impl Serialize for Color {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Theme(n) => serializer.serialize_u8(*n),
            Self::Rgb(r, g, b) => serializer.serialize_str(&format!("#{r:02x}{g:02x}{b:02x}")),
        }
    }
}

impl Serialize for Span {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let style = &self.style;
        let flags =
            u8::from(style.bold) | u8::from(style.italic) << 1 | u8::from(style.underline) << 2;
        (
            self.from,
            self.to,
            style.foreground,
            style.background,
            flags,
        )
            .serialize(serializer)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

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
        let log = JobLog::parse(LOG.into(), &job(), false);
        let texts: Vec<_> = log.steps.iter().map(|s| log.readable(s)).collect();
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
    }

    #[test]
    fn a_job_without_steps_has_one_named_after_it() {
        let log = JobLog::parse(
            "no timestamp\n\nlast".into(),
            &Job {
                name: "build".into(),
                ..Job::default()
            },
            false,
        );
        assert_eq!(log.steps.len(), 1);
        assert_eq!(
            (
                log.steps[0].step.name.as_str(),
                log.readable(&log.steps[0]).as_str()
            ),
            ("build", "no timestamp\n\nlast\n")
        );
    }

    #[test]
    fn a_long_log_keeps_its_end_and_fits_a_message() {
        let long = "é filler line\n".repeat(300_000) + "the end\n";
        let next = "2026-12-19T10:00:05.5000000Z";
        let raw = LOG.replace(next, &(long + next));
        let log = JobLog::parse(raw, &job(), false);
        let shown = log.shown();
        let numbers: Vec<_> = shown.iter().map(|(step, _)| step.number).collect();
        assert_eq!(numbers, [1, 2, 3, 4, 9]);
        assert!(shown[2].1.contains("--- FAIL: TestX"));
        for (_, text) in &shown[..2] {
            assert!(text.starts_with("… the start of this log is left out"));
        }
        assert!(shown[1].1.ends_with("the end\n"));
        let size: usize = shown.iter().map(|(_, text)| text.len()).sum();
        assert!((2_900_000..3_001_000).contains(&size), "{size}");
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

    /// A log of one step with this text.
    fn one_step(raw: &str) -> JobLog {
        JobLog::parse(raw.into(), &Job::default(), false)
    }

    /// What the page gets of the lines of [`one_step`].
    fn seen(raw: &str) -> serde_json::Value {
        serde_json::to_value(one_step(raw).part(1, 0).unwrap().lines).unwrap()
    }

    #[test]
    fn the_viewer_gets_times_kinds_and_text() {
        let log = JobLog::parse(LOG.into(), &job(), false);
        let part = serde_json::to_value(log.part(3, 0).unwrap()).unwrap();
        let at = parse_time("2026-12-19T10:00:05.500Z").unwrap();
        assert_eq!(
            part,
            json!({"next": null, "lines": [
                [at, 1, "Run go test ./..."],
                [at + 100, 2, ""],
                [at + 3500, 0, "--- FAIL: TestX"],
                [at + 4000, 3, "##[error]Process completed with exit code 1."],
            ]})
        );
        let errors: Vec<_> = log.steps.iter().map(|s| s.errors).collect();
        assert_eq!(errors, [0, 0, 1, 0, 0]);
        assert_eq!(log.part(4, 0).unwrap().lines, [], "skipped");
        assert!(log.part(5, 0).is_none() && log.part(3, 1 << 30).is_none());
        assert_eq!(
            seen(
                "##[command]git\n[command]git\n##[debug]x\n##[notice]y\n##[warning]z\n ##[error]no\n"
            ),
            json!([
                [null, 6, "##[command]git"],
                [null, 6, "[command]git"],
                [null, 7, "##[debug]x"],
                [null, 5, "##[notice]y"],
                [null, 4, "##[warning]z"],
                [null, 0, " ##[error]no"],
            ])
        );
    }

    #[test]
    fn the_viewer_gets_colors() {
        for (raw, spans) in [
            ("a\x1b[31mb\x1b[0mc", json!([[1, 2, 1, null, 0]])),
            ("\x1b[1;3;4;92;44mx", json!([[0, 1, 10, 4, 7]])),
            ("\x1b[38;5;196;1mx", json!([[0, 1, "#ff0000", null, 1]])),
            ("\x1b[48;5;244mx", json!([[0, 1, null, "#808080", 0]])),
            ("\x1b[38;2;1;2;255mx", json!([[0, 1, "#0102ff", null, 0]])),
            ("\x1b[38:2::1:2:255mx", json!([[0, 1, "#0102ff", null, 0]])),
            ("\x1b[38;5;3mx\x1b[39my", json!([[0, 1, 3, null, 0]])),
            // 😀 is two units in the page.
            ("😀\x1b[32mé", json!([[2, 3, 2, null, 0]])),
            // What was drawn over is gone, but its color stays.
            ("\x1b[31m10%\r20%", json!([[0, 3, 1, null, 0]])),
            ("\x1b[31m##[group]x", json!([[0, 1, 1, null, 0]])),
        ] {
            assert_eq!(seen(raw)[0][3], spans, "{raw:?}");
        }
        for broken in [
            "\x1b[mx",
            "\x1b[38;5mx",
            "\x1b[38;2;300;0;0mx",
            "\x1b[38mx",
            "\x1b[999;;<mx",
            "\x1b[31Kx",
            "x\x1b[31",
            "x\x1b",
            "\x1b]0;title\x07x",
            "\x1b[99999999999mx",
        ] {
            assert_eq!(seen(broken), json!([[null, 0, "x"]]), "{broken:?}");
        }
    }

    #[test]
    fn a_color_goes_on_over_lines_and_parts() {
        assert_eq!(
            seen("\x1b[31ma\nb\x1b[0m\nc"),
            json!([
                [null, 0, "a", [[0, 1, 1, null, 0]]],
                [null, 0, "b", [[0, 1, 1, null, 0]]],
                [null, 0, "c"]
            ])
        );
        let log = one_step(&format!("\x1b[31m{}", "line\n".repeat(PART_LINES + 1)));
        let first = log.part(1, 0).unwrap();
        let second = log.part(1, first.next.unwrap()).unwrap();
        assert_eq!((second.lines.len(), second.next), (1, None));
        assert_eq!(second.lines[0].spans, first.lines[0].spans);
    }

    #[test]
    fn parts_make_up_the_whole_log() {
        let raw = format!("\u{feff}{LOG}\n{}", "é \x1b[1m\"\n".repeat(150_000));
        let log = JobLog::parse(raw.clone(), &job(), false);
        let (mut all, mut from) = (String::new(), Some(0));
        while let Some(at) = from {
            let (text, next) = log.raw_part(at).unwrap();
            assert!(serde_json::to_string(text).unwrap().len() < 8 << 20);
            all.push_str(text);
            from = next;
        }
        assert!(all == raw);

        let last = log.steps.last().unwrap();
        let (mut lines, mut from) = (0, Some(0));
        while let Some(at) = from {
            let part = log.part(last.step.number, at).unwrap();
            assert!(serde_json::to_string(&part).unwrap().len() < 8 << 20);
            lines += part.lines.len();
            from = part.next;
        }
        assert_eq!(lines, 150_001);
    }

    #[test]
    fn a_huge_line_says_that_it_is_cut() {
        let line = seen(&("\x1b[31m".to_owned() + &"é".repeat(MAX_LINE_BYTES)));
        let text = line[0][2].as_str().unwrap();
        assert!(text.ends_with("é … 10000 more bytes: save the log to read them"));
        assert_eq!(line[0][3], json!([[0, 5000, 1, null, 0]]));
    }

    #[test]
    fn a_log_that_was_cut_says_so() {
        let log = JobLog::parse(LOG.into(), &job(), true);
        let shown = log.shown();
        assert!(shown[4].1.contains("the rest of this log is left out"));
        assert!(!shown[2].1.contains("left out"));
    }

    #[test]
    fn copies_what_is_shown() {
        let log = JobLog::parse(LOG.into(), &job(), false);
        assert_eq!(
            log.copied(Some(3)),
            "Run go test ./...\n--- FAIL: TestX\n##[error]Process completed with exit code 1.\n"
        );
        assert_eq!(log.copied(None).lines().count(), 10);
    }
}
