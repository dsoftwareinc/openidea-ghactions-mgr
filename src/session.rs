//! What the tool window knows about one project's repository, and how it shows it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use openidea_plugin::details::{Pane, Tab};
use openidea_plugin::views::{Body, Button, TreeItem, View};

use crate::gh::{Request, Running};
use crate::joblog::{JobLog, tail};
use crate::model::{Job, Millis, Repo, Run, State, Step, ago};

/// Logs kept in memory, oldest dropped first.
const MAX_LOG_BYTES: usize = 32 << 20;

/// A tree item's key: `run:<run>`, `job:<run>:<job>` or `step:<run>:<job>:<number>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Run(u64),
    Job(u64, u64),
    Step(u64, u64, u32),
}

impl Key {
    pub fn parse(key: &str) -> Option<Self> {
        let mut parts = key.split(':');
        let kind = parts.next()?;
        let ids: Vec<u64> = parts.map(|p| p.parse().ok()).collect::<Option<_>>()?;
        match (kind, ids.as_slice()) {
            ("run", &[run]) => Some(Self::Run(run)),
            ("job", &[run, job]) => Some(Self::Job(run, job)),
            ("step", &[run, job, step]) => Some(Self::Step(run, job, step.try_into().ok()?)),
            _ => None,
        }
    }
}

impl std::fmt::Display for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Run(run) => write!(f, "run:{run}"),
            Self::Job(run, job) => write!(f, "job:{run}:{job}"),
            Self::Step(run, job, step) => write!(f, "step:{run}:{job}:{step}"),
        }
    }
}

struct Jobs {
    /// The run's `updated_at` when they were asked for: they are outdated once it changes.
    updated_at: String,
    jobs: Result<Vec<Job>, String>,
}

pub struct Session {
    pub root: String,
    repo: Option<Repo>,
    runs: Option<Vec<Run>>,
    /// Why the last load of the repository or its runs failed.
    error: Option<String>,
    jobs: BTreeMap<u64, Jobs>,
    logs: VecDeque<(u64, Result<JobLog, String>)>,
    expanded: BTreeSet<String>,
    pub queue: VecDeque<Request>,
    pub running: Vec<Running>,
    /// When the timer that reads the answers fires, while one is set.
    pub poll_due: Option<Millis>,
    /// The view was drawn since the last automatic refresh, so someone may be looking at it.
    pub drawn: bool,
    /// Automatic refresh stopped, because the view is hidden.
    pub asleep: bool,
    pub runs_shown: u32,
}

impl Session {
    pub fn new(root: String, runs_shown: u32) -> Self {
        let mut session = Self {
            root,
            repo: None,
            runs: None,
            error: None,
            jobs: BTreeMap::new(),
            logs: VecDeque::new(),
            expanded: BTreeSet::new(),
            queue: VecDeque::new(),
            running: Vec::new(),
            poll_due: None,
            drawn: true,
            asleep: false,
            runs_shown,
        };
        session.refresh(false);
        session
    }

    pub fn repo(&self) -> Option<&Repo> {
        self.repo.as_ref()
    }

    pub fn busy(&self) -> bool {
        !self.queue.is_empty() || !self.running.is_empty()
    }

    /// Asks for something, unless it is already being asked for.
    fn request(&mut self, request: Request) {
        let mut pending = self
            .queue
            .iter()
            .chain(self.running.iter().map(|r| &r.request));
        if !pending.any(|r| r.same_target(&request)) {
            self.queue.push_back(request);
        }
    }

    /// Asks for the runs again. By hand, what failed before is tried again too.
    pub fn refresh(&mut self, by_hand: bool) {
        if by_hand {
            self.jobs.retain(|_, j| j.jobs.is_ok());
            self.logs.retain(|(_, log)| log.is_ok());
        }
        self.request(match self.repo {
            Some(_) => Request::Runs {
                count: self.runs_shown,
            },
            None => Request::Repo,
        });
    }

    /// Takes the answer to a request. True when automatic refresh should count from now.
    pub fn answer(&mut self, request: Request, answer: Result<String, String>) -> bool {
        match request {
            Request::Repo => {
                match answer.and_then(|a| serde_json::from_str(&a).map_err(unexpected)) {
                    Ok(repo) => {
                        self.repo = Some(repo);
                        self.request(Request::Runs {
                            count: self.runs_shown,
                        });
                        return false;
                    }
                    Err(e) => self.error = Some(e),
                }
                true
            }
            Request::Runs { .. } => {
                match answer.and_then(|a| lines(&a)) {
                    Ok(runs) => self.set_runs(runs),
                    Err(e) => self.error = Some(e),
                }
                true
            }
            Request::Jobs { run, updated_at } => {
                let jobs = answer.and_then(|a| lines(&a));
                // Keep showing the jobs already there when only an update of them failed.
                let had = self.jobs.get(&run).is_some_and(|j| j.jobs.is_ok());
                if jobs.is_ok() || !had {
                    self.jobs.insert(run, Jobs { updated_at, jobs });
                }
                false
            }
            Request::Log { job } => {
                if let Some(of) = self.find_job(job) {
                    let log = answer.map(|raw| JobLog::parse(&raw, of));
                    self.logs.push_back((job, log));
                    self.trim_logs();
                }
                false
            }
        }
    }

    fn set_runs(&mut self, runs: Vec<Run>) {
        self.error = None;
        self.jobs.retain(|id, _| runs.iter().any(|r| r.id == *id));
        self.expanded.retain(|key| match Key::parse(key) {
            Some(Key::Run(run) | Key::Job(run, _) | Key::Step(run, ..)) => {
                runs.iter().any(|r| r.id == run)
            }
            None => false,
        });
        self.runs = Some(runs);
        let open: Vec<_> = self
            .runs
            .iter()
            .flatten()
            .map(|r| r.id)
            .filter(|&id| self.is_open(Key::Run(id)))
            .collect();
        for run in open {
            self.need_jobs(run);
        }
    }

    fn trim_logs(&mut self) {
        let size = |log: &Result<JobLog, String>| log.as_ref().map_or(0, JobLog::bytes);
        let mut total: usize = self.logs.iter().map(|(_, l)| size(l)).sum();
        while total > MAX_LOG_BYTES && self.logs.len() > 1 {
            total -= self.logs.pop_front().map_or(0, |(_, l)| size(&l));
        }
    }

    fn is_open(&self, key: Key) -> bool {
        self.expanded.contains(&key.to_string())
    }

    /// Asks for the jobs of a run, unless the ones there are still right.
    fn need_jobs(&mut self, run: u64) {
        let Some(run) = self.find_run(run) else {
            return;
        };
        let current = self
            .jobs
            .get(&run.id)
            .is_some_and(|j| run.completed() && j.updated_at == run.updated_at);
        if !current {
            let request = Request::Jobs {
                run: run.id,
                updated_at: run.updated_at.clone(),
            };
            self.request(request);
        }
    }

    pub fn expand(&mut self, key: &str) {
        self.expanded.insert(key.to_owned());
        if let Some(Key::Run(run)) = Key::parse(key) {
            self.need_jobs(run);
        }
    }

    pub fn collapse(&mut self, key: &str) {
        self.expanded.remove(key);
    }

    /// Asks for what the detail pane of an item needs.
    pub fn select(&mut self, key: &str) {
        let (Some(Key::Job(run, job)) | Some(Key::Step(run, job, _))) = Key::parse(key) else {
            return;
        };
        let finished = self.job(run, job).is_some_and(Job::completed);
        if finished && self.log(job).is_none() {
            self.request(Request::Log { job });
        }
    }

    fn find_run(&self, id: u64) -> Option<&Run> {
        self.runs.iter().flatten().find(|r| r.id == id)
    }

    fn find_job(&self, id: u64) -> Option<&Job> {
        self.jobs
            .values()
            .filter_map(|j| j.jobs.as_ref().ok())
            .flatten()
            .find(|j| j.id == id)
    }

    fn job(&self, run: u64, id: u64) -> Option<&Job> {
        self.jobs
            .get(&run)?
            .jobs
            .as_ref()
            .ok()?
            .iter()
            .find(|j| j.id == id)
    }

    fn log(&self, job: u64) -> Option<&Result<JobLog, String>> {
        self.logs
            .iter()
            .find(|(id, _)| *id == job)
            .map(|(_, log)| log)
    }

    /// The page of an item on GitHub, or of the repository's runs.
    pub fn url(&self, key: Option<&str>) -> Option<String> {
        let Some(key) = key else {
            return Some(format!("{}/actions", self.repo.as_ref()?.url));
        };
        match Key::parse(key)? {
            Key::Run(run) => Some(self.find_run(run)?.html_url.clone()),
            Key::Job(run, job) => self.job(run, job)?.html_url.clone(),
            Key::Step(run, job, step) => Some(format!(
                "{}#step:{step}:1",
                self.job(run, job)?.html_url.as_ref()?
            )),
        }
    }

    // --- drawing ---------------------------------------------------------------------

    pub fn view(&self, now: Millis) -> View {
        let body = match (&self.runs, &self.error) {
            (Some(runs), _) if runs.is_empty() => {
                Body::Message("This repository has no workflow runs.".into())
            }
            (Some(runs), _) => Body::Tree(self.tree(runs, now)),
            (None, Some(error)) => Body::Message(error.clone()),
            (None, None) => Body::Message("Loading workflow runs…".into()),
        };
        let mut view = View::new(body)
            .button(Button::new("refresh", "Refresh").icon("refresh"))
            .button(
                Button::new("open-on-github", "Open Actions on GitHub")
                    .icon("web")
                    .enabled(self.repo.is_some()),
            );
        if let Some(repo) = &self.repo {
            view = view.status(&match (&self.error, &self.runs) {
                (Some(error), Some(_)) => format!("{}: could not refresh. {error}", repo.name),
                _ => repo.name.clone(),
            });
        }
        view
    }

    fn tree(&self, runs: &[Run], now: Millis) -> Vec<TreeItem> {
        let mut items = Vec::new();
        for run in runs {
            let key = Key::Run(run.id);
            let open = self.is_open(key);
            let detail = [
                Some(
                    run.name.clone().unwrap_or_else(|| "workflow".into())
                        + &format!(" #{}", run.run_number),
                ),
                run.head_branch.clone(),
                Some(run.event.clone()),
                shown_state(run.state()),
                run.duration(now),
                ago(
                    run.run_started_at.as_deref().unwrap_or(&run.updated_at),
                    now,
                ),
            ];
            items.push(
                TreeItem::new(&key.to_string(), &run.display_title)
                    .icon(run.state().icon())
                    .detail(&dotted(detail))
                    .expandable(open),
            );
            if !open {
                continue;
            }
            let parent = key.to_string();
            let note = |text: &str, icon: &str| {
                TreeItem::new(&format!("note:{parent}"), text)
                    .parent(&parent)
                    .icon(icon)
            };
            match self.jobs.get(&run.id).map(|j| &j.jobs) {
                None => items.push(note("Loading jobs…", "ci-pending")),
                Some(Err(e)) => items.push(note(e, "error")),
                Some(Ok(jobs)) if jobs.is_empty() => items.push(note("No jobs", "ci-skipped")),
                Some(Ok(jobs)) => jobs
                    .iter()
                    .for_each(|job| self.job_items(run.id, job, now, &mut items)),
            }
        }
        items
    }

    fn job_items(&self, run: u64, job: &Job, now: Millis, items: &mut Vec<TreeItem>) {
        let key = Key::Job(run, job.id);
        let open = self.is_open(key);
        let mut item = TreeItem::new(&key.to_string(), &job.name)
            .parent(&Key::Run(run).to_string())
            .icon(job.state().icon())
            .detail(&dotted([shown_state(job.state()), job.duration(now)]));
        if !job.steps.is_empty() {
            item = item.expandable(open);
        }
        items.push(item);
        if open {
            items.extend(job.steps.iter().map(|step| {
                TreeItem::new(&Key::Step(run, job.id, step.number).to_string(), &step.name)
                    .parent(&key.to_string())
                    .icon(step.state().icon())
                    .detail(&dotted([shown_state(step.state()), step.duration(now)]))
            }));
        }
    }

    /// The tabs beside the tree for the selected item.
    pub fn detail(&self, key: &str, now: Millis) -> Vec<Tab> {
        match Key::parse(key) {
            Some(Key::Run(id)) => self
                .find_run(id)
                .map(|run| vec![Tab::new("info", "Run", run_info(run, now))]),
            Some(Key::Job(run, id)) => self.job(run, id).map(|job| self.job_tabs(job, now)),
            Some(Key::Step(run, id, number)) => self.job(run, id).and_then(|job| {
                let step = job.steps.iter().find(|s| s.number == number)?;
                Some(vec![Tab::new(
                    "log",
                    "Step Log",
                    self.log_pane(job, |log| step_text(log, step)),
                )])
            }),
            None => None,
        }
        .unwrap_or_default()
    }

    fn job_tabs(&self, job: &Job, now: Millis) -> Vec<Tab> {
        let mut tabs = Vec::new();
        if let Some(step) = job.steps.iter().find(|s| s.state() == State::Failure) {
            tabs.push(Tab::new(
                "failed",
                "Failed Step",
                self.log_pane(job, |log| step_text(log, step)),
            ));
        }
        tabs.push(Tab::new(
            "log",
            "Full Log",
            self.log_pane(job, JobLog::full_text),
        ));
        tabs.push(Tab::new("info", "Job", job_info(job, now)));
        tabs
    }

    fn log_pane(&self, job: &Job, text: impl FnOnce(&JobLog) -> String) -> Pane {
        match self.log(job.id) {
            _ if !job.completed() => {
                Pane::Message("GitHub makes the log available when the job finishes.".into())
            }
            None => Pane::Message("Loading the log…".into()),
            Some(Err(e)) if e.contains("HTTP 404") || e.contains("HTTP 410") => Pane::Message(
                "GitHub has no log for this job: it never ran, or its log expired.".into(),
            ),
            Some(Err(e)) => Pane::Message(e.clone()),
            Some(Ok(log)) => match text(log) {
                t if t.is_empty() => Pane::Message("Nothing was logged.".into()),
                t => Pane::Text(t),
            },
        }
    }
}

fn step_text(log: &JobLog, step: &Step) -> String {
    log.step(step.number)
        .map(|s| tail(&s.text))
        .unwrap_or_default()
}

/// `passed` goes without saying: the icon shows it, and most items are.
fn shown_state(state: State) -> Option<String> {
    (state != State::Success).then(|| state.label().to_owned())
}

fn dotted<const N: usize>(parts: [Option<String>; N]) -> String {
    parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

fn run_info(run: &Run, now: Millis) -> Pane {
    info(&[
        ("Title", Some(run.display_title.clone())),
        ("Workflow", run.name.clone()),
        ("Number", Some(format!("#{}", run.run_number))),
        ("Attempt", run.run_attempt.map(|a| a.to_string())),
        ("Status", Some(run.state().label().into())),
        ("Branch", run.head_branch.clone()),
        ("Commit", Some(run.head_sha.clone())),
        ("Event", Some(run.event.clone())),
        ("Actor", run.actor.clone()),
        ("Started", run.run_started_at.clone()),
        ("Duration", run.duration(now)),
        ("Page", Some(run.html_url.clone())),
    ])
}

fn job_info(job: &Job, now: Millis) -> Pane {
    info(&[
        ("Job", Some(job.name.clone())),
        ("Status", Some(job.state().label().into())),
        ("Runner", job.runner_name.clone().filter(|r| !r.is_empty())),
        (
            "Labels",
            (!job.labels.is_empty()).then(|| job.labels.join(", ")),
        ),
        ("Started", job.started_at.clone()),
        ("Completed", job.completed_at.clone()),
        ("Duration", job.duration(now)),
        ("Page", job.html_url.clone()),
    ])
}

fn info(rows: &[(&str, Option<String>)]) -> Pane {
    let shown = rows
        .iter()
        .filter_map(|(name, value)| Some(format!("{name:<11}{}\n", value.as_ref()?)));
    Pane::Text(shown.collect())
}

/// Reads an object per line, as `gh api --jq` prints them.
fn lines<T: serde::de::DeserializeOwned>(text: &str) -> Result<Vec<T>, String> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).map_err(unexpected))
        .collect()
}

fn unexpected(e: serde_json::Error) -> String {
    format!("Unexpected answer from GitHub: {e}")
}
