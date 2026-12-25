//! A run's jobs as a tree: GitHub names the jobs of a reusable workflow `caller / job`, which makes `caller` a group.

use crate::model::{Job, State, parse_time};

/// What stands between a group and what is in it.
const SEPARATOR: &str = " / ";

/// A line of the tree, from top to bottom.
pub struct Row<'a> {
    pub depth: usize,
    /// In a group that is folded.
    pub hidden: bool,
    pub title: &'a str,
    pub item: Item<'a>,
}

pub enum Item<'a> {
    Job(&'a Job),
    Group {
        /// The names of the groups around it and its own.
        path: String,
        open: bool,
        summary: Summary,
    },
}

/// The jobs of a group taken together.
#[derive(Debug, PartialEq, Eq)]
pub struct Summary {
    pub state: State,
    pub detail: String,
}

struct Group<'a> {
    path: String,
    title: &'a str,
    nodes: Vec<Node<'a>>,
}

enum Node<'a> {
    Job(&'a str, &'a Job),
    Group(Group<'a>),
}

/// The tree's lines. `opened` says whether the user opened or folded a group, or `None`. Without that, those
/// that need a look are open.
pub fn rows<'a>(
    jobs: &'a [Job],
    by_status: bool,
    opened: impl Fn(&str) -> Option<bool>,
) -> Vec<Row<'a>> {
    let mut root = Group {
        path: String::new(),
        title: "",
        nodes: Vec::new(),
    };
    for job in ordered(jobs, by_status) {
        root.insert(&parts(&job.name), job);
    }
    let mut rows = Vec::new();
    root.add_rows(0, false, &opened, &mut rows);
    rows
}

/// The jobs in the group at `path`, at any depth, each with its name in there. `None` if there is no such group.
pub fn members<'a>(jobs: &'a [Job], by_status: bool, path: &str) -> Option<Vec<(String, &'a Job)>> {
    let depth = path.split(SEPARATOR).count();
    let inside: Vec<_> = ordered(jobs, by_status)
        .into_iter()
        .filter(|job| groups_of(&job.name).iter().any(|p| p == path))
        .map(|job| (parts(&job.name)[depth..].join(SEPARATOR), job))
        .collect();
    (!inside.is_empty()).then_some(inside)
}

/// The paths of the groups that a job with this name is in, the outermost first.
pub fn groups_of(name: &str) -> Vec<String> {
    let parts = parts(name);
    (1..parts.len())
        .map(|n| parts[..n].join(SEPARATOR))
        .collect()
}

fn parts(name: &str) -> Vec<&str> {
    let parts: Vec<_> = name.split(SEPARATOR).map(str::trim).collect();
    if parts.iter().any(|p| p.is_empty()) {
        return vec![name];
    }
    parts
}

/// By creation time, then name. By status, those to look at come first.
fn ordered(jobs: &[Job], by_status: bool) -> Vec<&Job> {
    let mut jobs: Vec<_> = jobs.iter().collect();
    jobs.sort_by_cached_key(|job| {
        let created = job.created_at.as_deref().and_then(parse_time);
        (
            if by_status { rank(job.state()) } else { 0 },
            created.is_none(),
            created,
            job.name.clone(),
        )
    });
    jobs
}

fn rank(state: State) -> u8 {
    match state {
        State::Running => 0,
        State::Waiting | State::Queued => 1,
        State::Failure => 2,
        State::Cancelled => 3,
        State::Success => 4,
        State::Skipped => 5,
    }
}

fn summary(jobs: &[&Job]) -> Summary {
    let count = |states: &[State]| jobs.iter().filter(|j| states.contains(&j.state())).count();
    let all = jobs.len();
    let failed = count(&[State::Failure]);
    let unfinished = count(&[State::Running, State::Queued, State::Waiting]);
    let cancelled = count(&[State::Cancelled]);
    let (state, detail) = if failed > 0 {
        (State::Failure, format!("{failed} of {all} failed"))
    } else if unfinished > 0 {
        (
            State::Running,
            format!("{} of {all} done", all - unfinished),
        )
    } else if cancelled > 0 {
        (State::Cancelled, format!("{cancelled} of {all} cancelled"))
    } else {
        let state = if count(&[State::Skipped]) == all {
            State::Skipped
        } else {
            State::Success
        };
        let jobs = if all == 1 { "job" } else { "jobs" };
        (state, format!("{all} {jobs}"))
    };
    Summary { state, detail }
}

impl<'a> Group<'a> {
    fn insert(&mut self, parts: &[&'a str], job: &'a Job) {
        let (&title, rest) = parts.split_first().expect("a name has a part");
        if rest.is_empty() {
            self.nodes.push(Node::Job(title, job));
            return;
        }
        let there = self
            .nodes
            .iter()
            .position(|n| matches!(n, Node::Group(g) if g.title == title));
        let at = there.unwrap_or_else(|| {
            // Before a job with the same name.
            let at = self
                .nodes
                .iter()
                .position(|n| matches!(n, Node::Job(name, _) if *name == title))
                .unwrap_or(self.nodes.len());
            let path = if self.path.is_empty() {
                title.to_owned()
            } else {
                [&self.path, title].join(SEPARATOR)
            };
            let group = Group {
                path,
                title,
                nodes: Vec::new(),
            };
            self.nodes.insert(at, Node::Group(group));
            at
        });
        if let Node::Group(group) = &mut self.nodes[at] {
            group.insert(rest, job);
        }
    }

    fn add_jobs(&self, jobs: &mut Vec<&'a Job>) {
        for node in &self.nodes {
            match node {
                Node::Job(_, job) => jobs.push(job),
                Node::Group(group) => group.add_jobs(jobs),
            }
        }
    }

    fn add_rows(
        self,
        depth: usize,
        hidden: bool,
        opened: &impl Fn(&str) -> Option<bool>,
        rows: &mut Vec<Row<'a>>,
    ) {
        for node in self.nodes {
            match node {
                Node::Job(title, job) => rows.push(Row {
                    depth,
                    hidden,
                    title,
                    item: Item::Job(job),
                }),
                Node::Group(group) => {
                    let mut jobs = Vec::new();
                    group.add_jobs(&mut jobs);
                    let summary = summary(&jobs);
                    let open = opened(&group.path)
                        .unwrap_or(matches!(summary.state, State::Failure | State::Running));
                    rows.push(Row {
                        depth,
                        hidden,
                        title: group.title,
                        item: Item::Group {
                            path: group.path.clone(),
                            open,
                            summary,
                        },
                    });
                    group.add_rows(depth + 1, hidden || !open, opened, rows);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A job created at this minute, `passed` or as told.
    fn job(name: &str, state: &str, minute: u32) -> Job {
        let (status, conclusion) = match state {
            "running" => ("in_progress", None),
            "queued" | "waiting" => (state, None),
            _ => ("completed", Some(state.to_owned())),
        };
        Job {
            name: name.into(),
            status: Some(status.into()),
            conclusion,
            created_at: Some(format!("2026-12-19T10:{minute:02}:00Z")),
            ..Job::default()
        }
    }

    /// The tree as text: a line each, indented, `+` for a folded group and `-` for an open one.
    fn drawn(jobs: &[Job], by_status: bool) -> Vec<String> {
        rows(jobs, by_status, |_| None)
            .iter()
            .map(|row| {
                let sign = match &row.item {
                    Item::Job(_) => "",
                    Item::Group { open: true, .. } => "- ",
                    Item::Group { .. } => "+ ",
                };
                format!("{}{sign}{}", "  ".repeat(row.depth), row.title)
            })
            .collect()
    }

    #[test]
    fn groups_jobs_by_their_names() {
        let jobs = [
            job("lint", "success", 0),
            job("build / test (3.12, linux)", "failure", 1),
            job("build /  deploy / eu / push", "success", 2),
            job("build / test (3.13, linux)", "success", 3),
            job("docs: a / b:c", "success", 4),
        ];
        assert_eq!(
            drawn(&jobs, false),
            [
                "lint",
                "- build",
                "  test (3.12, linux)",
                "  + deploy",
                "    + eu",
                "      push",
                "  test (3.13, linux)",
                "+ docs: a",
                "  b:c",
            ]
        );
        let hidden: Vec<_> = rows(&jobs, false, |_| None)
            .iter()
            .filter(|r| r.hidden)
            .map(|r| r.title)
            .collect();
        assert_eq!(hidden, ["eu", "push", "b:c"]);
        assert_eq!(
            groups_of("build /  deploy / eu / push"),
            ["build", "build / deploy", "build / deploy / eu"]
        );
    }

    #[test]
    fn a_name_that_only_looks_like_a_path_is_a_job() {
        for name in ["a/b", " / a", "a / ", "a /  / b", "/"] {
            assert_eq!(drawn(&[job(name, "success", 0)], false), [name]);
        }
    }

    #[test]
    fn a_group_comes_before_the_job_of_the_same_name() {
        let jobs = [
            job("build", "success", 0),
            job("build / test", "failure", 1),
            job("lint", "success", 2),
        ];
        assert_eq!(drawn(&jobs, false), ["- build", "  test", "build", "lint"]);
    }

    #[test]
    fn a_group_has_the_state_that_matters_most() {
        for (states, state, detail) in [
            ("success failure running", State::Failure, "1 of 3 failed"),
            ("timed_out cancelled", State::Failure, "1 of 2 failed"),
            ("cancelled success running", State::Running, "2 of 3 done"),
            ("success queued", State::Running, "1 of 2 done"),
            ("waiting", State::Running, "0 of 1 done"),
            ("success cancelled", State::Cancelled, "1 of 2 cancelled"),
            ("success skipped", State::Success, "2 jobs"),
            ("skipped skipped", State::Skipped, "2 jobs"),
            ("success", State::Success, "1 job"),
        ] {
            let jobs: Vec<_> = states.split(' ').map(|s| job("a / b", s, 0)).collect();
            let summary = summary(&jobs.iter().collect::<Vec<_>>());
            assert_eq!(
                (summary.state, summary.detail.as_str()),
                (state, detail),
                "{states}"
            );
        }
    }

    #[test]
    fn what_the_user_did_wins() {
        let jobs = [
            job("a / b", "failure", 0),
            job("c / d", "success", 1),
            job("e / f", "success", 2),
        ];
        let open: Vec<_> = rows(&jobs, false, |path| match path {
            "a" => Some(false),
            "c" => Some(true),
            _ => None,
        })
        .into_iter()
        .filter_map(|r| match r.item {
            Item::Group { open, .. } => Some(open),
            Item::Job(_) => None,
        })
        .collect();
        assert_eq!(open, [false, true, false]);
    }

    #[test]
    fn sorts_by_creation_or_status() {
        let mut jobs = [
            job("g / passed", "success", 1),
            job("skipped", "skipped", 0),
            job("z", "success", 3),
            job("a", "success", 3),
            job("failed", "failure", 4),
            job("g / waits", "queued", 5),
            job("runs", "running", 6),
            job("unknown", "success", 0),
        ];
        jobs[7].created_at = None;
        assert_eq!(
            drawn(&jobs, false),
            [
                "skipped", "- g", "  passed", "  waits", "a", "z", "failed", "runs", "unknown"
            ]
        );
        assert_eq!(
            drawn(&jobs, true),
            [
                "runs", "- g", "  waits", "  passed", "failed", "a", "z", "unknown", "skipped"
            ]
        );
    }

    #[test]
    fn members_are_named_as_in_their_group() {
        let jobs = [
            job("a / b / c", "success", 0),
            job("a / d", "success", 1),
            job("a", "success", 2),
            job("ab / e", "success", 3),
        ];
        let names = |path| -> Option<Vec<String>> {
            let members = members(&jobs, false, path)?;
            Some(members.into_iter().map(|(name, _)| name).collect())
        };
        assert_eq!(names("a").unwrap(), ["b / c", "d"]);
        assert_eq!(names("a / b").unwrap(), ["c"]);
        assert_eq!(names("a / d"), None);
    }
}
