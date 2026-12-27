//! What the tool window knows about one repository of a project, and how it shows it.

use std::collections::{BTreeMap, VecDeque};

use serde_json::{Value, json};

use crate::filter::{Choice, Field, Filter, Head, Query, Workflow};
use crate::gh::{self, Action, Download, Request, Running};
use crate::joblog::JobLog;
use crate::jobs::{self, Item, Row};
use crate::model::{Annotation, Artifact, Job, Millis, Repo, Run, State, Step, ago, parse_time};
use crate::repos::{self, Found};
use crate::viewer::Preferences;

/// Logs kept in memory, oldest dropped first.
const MAX_LOG_BYTES: usize = 32 << 20;

/// What the page names a thing by: `run:<run>`, `group:<run>:<path>`, `job:<run>:<job>`,
/// `step:<run>:<job>:<number>` or `artifact:<run>:<artifact>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Key {
    Run(u64),
    /// Jobs with the start of their names in common. The path may hold any character.
    Group(u64, String),
    Job(u64, u64),
    Step(u64, u64, u32),
    Artifact(u64, u64),
}

impl Key {
    pub fn parse(key: &str) -> Option<Self> {
        if let Some(group) = key.strip_prefix("group:") {
            let (run, path) = group.split_once(':')?;
            return Some(Self::Group(run.parse().ok()?, path.to_owned()));
        }
        let mut parts = key.split(':');
        let kind = parts.next()?;
        let ids: Vec<u64> = parts.map(|p| p.parse().ok()).collect::<Option<_>>()?;
        match (kind, ids.as_slice()) {
            ("run", &[run]) => Some(Self::Run(run)),
            ("job", &[run, job]) => Some(Self::Job(run, job)),
            ("artifact", &[run, artifact]) => Some(Self::Artifact(run, artifact)),
            ("step", &[run, job, step]) => Some(Self::Step(run, job, step.try_into().ok()?)),
            _ => None,
        }
    }
}

impl std::fmt::Display for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Run(run) => write!(f, "run:{run}"),
            Self::Group(run, path) => write!(f, "group:{run}:{path}"),
            Self::Job(run, job) => write!(f, "job:{run}:{job}"),
            Self::Step(run, job, step) => write!(f, "step:{run}:{job}:{step}"),
            Self::Artifact(run, artifact) => write!(f, "artifact:{run}:{artifact}"),
        }
    }
}

/// The jobs or artifacts of a run.
struct OfRun<T> {
    /// The run's `updated_at` when they were asked for: they are outdated once it changes.
    updated_at: String,
    items: Result<Vec<T>, String>,
}

/// Keeps what is already there when only an update of it failed.
fn store<T>(
    all: &mut BTreeMap<u64, OfRun<T>>,
    run: u64,
    updated_at: String,
    items: Result<Vec<T>, String>,
) {
    if items.is_ok() || all.get(&run).is_none_or(|old| old.items.is_err()) {
        all.insert(run, OfRun { updated_at, items });
    }
}

fn is_current<T>(all: &BTreeMap<u64, OfRun<T>>, run: &Run) -> bool {
    all.get(&run.id)
        .is_some_and(|of| run.completed() && of.updated_at == run.updated_at)
}

/// A job with a log viewer. It stays when its run is no longer listed.
struct Viewed {
    job: Option<Job>,
    /// Why the job could not be loaded.
    error: Option<String>,
    /// The page is to be told about the job.
    news: bool,
}

/// What to tell the log viewer of a job.
pub struct News {
    pub job: u64,
    /// The job's state and name, once they are known.
    pub about: Option<(State, String)>,
    pub message: Value,
}

pub struct Session {
    /// The project's folder.
    pub root: String,
    /// The folder of the repository's clone.
    pub dir: String,
    repo: Option<Repo>,
    /// The repository was known from the remote, without asking `gh`.
    named: bool,
    runs: Option<Vec<Run>>,
    /// What the runs were asked for with.
    listed: Query,
    /// `None` until the stored one was read.
    filter: Option<Filter>,
    head: Head,
    /// The signed-in user's name.
    login: Option<String>,
    values: BTreeMap<Field, Result<Vec<Value>, String>>,
    /// The filter whose values the page waits for.
    asked: Option<Field>,
    /// Why the last load of the repository or its runs failed.
    error: Option<String>,
    jobs: BTreeMap<u64, OfRun<Job>>,
    artifacts: BTreeMap<u64, OfRun<Artifact>>,
    /// By job.
    annotations: BTreeMap<u64, Result<Vec<Annotation>, String>>,
    logs: VecDeque<(u64, Result<JobLog, String>)>,
    viewed: BTreeMap<u64, Viewed>,
    /// The run and job selected in the page.
    run: Option<u64>,
    job: Option<u64>,
    /// The path of the selected group of jobs, instead of a job.
    group: Option<String>,
    /// The groups that the user opened or folded, by run and path.
    opened: BTreeMap<(u64, String), bool>,
    /// The job whose log the page has.
    log_sent: Option<u64>,
    pub queue: VecDeque<Request>,
    pub running: Vec<Running>,
    /// Changes to send, ahead of the `queue`.
    pub actions: VecDeque<Action>,
    pub acting: Vec<Running<Action>>,
    /// Artifacts to download, once others are done.
    pub waiting: VecDeque<Download>,
    pub downloading: Vec<Running<Download>>,
    /// The runs that were changed, until they were looked at for the second time.
    changed: Vec<u64>,
    /// When the timer that reads the answers fires, while one is set.
    pub poll_due: Option<Millis>,
    /// The view was drawn since the last automatic refresh, so someone may be looking at it.
    pub drawn: bool,
    /// Not on screen, so not refreshed. To be refreshed when it is drawn.
    pub asleep: bool,
    pub runs_shown: u32,
}

impl Session {
    pub fn new(root: String, found: Found, runs_shown: u32) -> Self {
        Self {
            root,
            dir: found.dir,
            named: found.repo.is_some(),
            repo: found.repo,
            runs: None,
            listed: Query::default(),
            filter: None,
            head: Head::Unknown,
            login: None,
            values: BTreeMap::new(),
            asked: None,
            error: None,
            jobs: BTreeMap::new(),
            artifacts: BTreeMap::new(),
            annotations: BTreeMap::new(),
            logs: VecDeque::new(),
            viewed: BTreeMap::new(),
            run: None,
            job: None,
            group: None,
            opened: BTreeMap::new(),
            log_sent: None,
            queue: VecDeque::new(),
            running: Vec::new(),
            actions: VecDeque::new(),
            acting: Vec::new(),
            waiting: VecDeque::new(),
            downloading: Vec::new(),
            changed: Vec::new(),
            poll_due: None,
            drawn: false,
            asleep: true,
            runs_shown,
        }
    }

    /// Whether this is the session of a repository that was found.
    pub fn is_of(&self, root: &str, found: &Found) -> bool {
        self.root == root
            && match (&self.repo, &found.repo) {
                (Some(a), Some(b)) => a.same(b),
                // One that `gh` identified is still found without a name.
                (_, None) => self.dir == found.dir && !self.named,
                (None, Some(_)) => false,
            }
    }

    /// Finds out which repository this is, if that is unknown and wasn't tried.
    pub fn identify(&mut self) {
        if self.repo.is_none() && self.error.is_none() {
            self.request(Request::Repo);
        }
    }

    /// Lets a repository that `gh` didn't know be tried again.
    pub fn forget_failure(&mut self) {
        if self.repo.is_none() {
            self.error = None;
        }
    }

    /// Where `gh` has to look for the repository, if not in the project's folder.
    pub fn clone_dir(&self) -> Option<&str> {
        (self.dir != self.root).then_some(self.dir.as_str())
    }

    pub fn repo(&self) -> Option<&Repo> {
        self.repo.as_ref()
    }

    pub fn busy(&self) -> bool {
        !self.queue.is_empty()
            || !self.running.is_empty()
            || !self.actions.is_empty()
            || !self.acting.is_empty()
            || !self.waiting.is_empty()
            || !self.downloading.is_empty()
    }

    /// An artifact, with its run's number.
    pub fn artifact(&self, run: u64, id: u64) -> Option<(&Artifact, u64)> {
        let artifacts = self.artifacts.get(&run)?.items.as_ref().ok()?;
        let artifact = artifacts.iter().find(|a| a.id == id)?;
        Some((artifact, self.find_run(run)?.run_number))
    }

    /// The artifact is being downloaded, or will be.
    pub fn is_downloading(&self, artifact: u64) -> bool {
        let downloading = self.downloading.iter().map(|r| &r.request);
        self.waiting
            .iter()
            .chain(downloading)
            .any(|d| d.artifact == artifact)
    }

    /// Ends a download, and tells whether it had started. Dropping its process ends that.
    pub fn cancel_download(&mut self, artifact: u64) -> Option<(Download, bool)> {
        if let Some(at) = self.waiting.iter().position(|d| d.artifact == artifact) {
            return Some((self.waiting.remove(at)?, false));
        }
        let mut downloading = self.downloading.iter();
        let at = downloading.position(|r| r.request.artifact == artifact)?;
        Some((self.downloading.remove(at).request, true))
    }

    /// Queues a change. False if the same one is still under way.
    pub fn act(&mut self, action: Action) -> bool {
        let acting = self.acting.iter().map(|r| &r.request);
        if self
            .actions
            .iter()
            .chain(acting)
            .any(|a| a.same_target(&action))
        {
            return false;
        }
        self.actions.push_back(action);
        true
    }

    /// Something changed on GitHub: looks at the runs, and then at the jobs of the one that it was about.
    pub fn changed(&mut self, run: Option<u64>) {
        self.changed.extend(run);
        self.look_at_changed();
    }

    /// The second look, as the first may have come too early.
    pub fn look_again(&mut self) {
        self.look_at_changed();
        self.changed.clear();
    }

    fn look_at_changed(&mut self) {
        for run in &self.changed {
            if let Some(jobs) = self.jobs.get_mut(run) {
                // Outdated, but shown until the new ones are there.
                jobs.updated_at.clear();
            }
        }
        // The answer asks for the selected run's jobs. What isn't on screen is loaded when it is drawn.
        if !self.asleep {
            self.request_runs();
        }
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
            self.jobs.retain(|_, j| j.items.is_ok());
            self.artifacts.retain(|_, a| a.items.is_ok());
            self.annotations.retain(|_, a| a.is_ok());
            self.logs.retain(|(_, log)| log.is_ok());
            self.values.clear();
            for job in self.viewed.keys().copied().collect::<Vec<_>>() {
                self.need_viewed(job);
            }
        }
        match self.repo {
            Some(_) => self.request_runs(),
            None => self.request(Request::Repo),
        }
    }

    /// What to list, once the filter and all it stands for are known.
    fn query(&self) -> Option<Query> {
        self.filter
            .as_ref()?
            .query(&self.head, self.login.as_deref())
    }

    fn request_runs(&mut self) {
        // An answer to an older filter would be dropped anyway.
        self.queue.retain(|r| !matches!(r, Request::Runs { .. }));
        match self.query() {
            Some(query) => self.request(Request::Runs {
                count: self.runs_shown,
                query,
            }),
            None if self.filter.is_some() => self.request(Request::Login),
            None => {}
        }
    }

    pub fn head(&self) -> &Head {
        &self.head
    }

    /// Follows a checkout. Hidden runs are loaded once they are drawn.
    pub fn set_head(&mut self, head: Head) {
        let before = self.query();
        self.head = head;
        if !self.asleep && self.query() != before {
            self.request_runs();
        }
    }

    pub fn filter(&self) -> Option<&Filter> {
        self.filter.as_ref()
    }

    pub fn set_filter(&mut self, filter: Filter) {
        self.filter = Some(filter);
        self.error = None;
        self.request_runs();
    }

    /// The runs there are belong to an older filter.
    fn outdated(&self) -> bool {
        self.query().as_ref() != Some(&self.listed)
    }

    /// Runs that don't match the filter aren't kept when the ones that do can't be loaded.
    fn runs_failed(&mut self, error: String) {
        if self.outdated() {
            self.runs = None;
        }
        self.error = Some(error);
    }

    /// The page opened the menu of a filter. What GitHub refused isn't asked for again.
    pub fn need_values(&mut self, field: Field) {
        self.asked = Some(field);
        let settled = |v: &Result<_, String>| v.as_ref().err().is_none_or(|e| refused(e));
        if !self.values.get(&field).is_some_and(settled) {
            self.values.remove(&field);
            self.request(Request::Values { field });
        }
    }

    /// The values that the page waits for, once they are there.
    pub fn take_values(&mut self) -> Option<Value> {
        let field = self.asked?;
        let mut values = self.values.get(&field)?.clone();
        if field == Field::Actor {
            // Listing the collaborators needs push access, and leaves out bots and former ones.
            let listed = self
                .runs
                .iter()
                .flatten()
                .filter_map(|r| r.actor.as_deref())
                .map(named);
            if values.as_ref().is_err_and(|e| refused(e)) {
                values = Ok(Vec::new());
            }
            if let Ok(all) = &mut values {
                all.extend(listed);
                all.sort_by_cached_key(|v| v["label"].as_str().unwrap_or_default().to_lowercase());
                all.dedup();
            }
        }
        self.asked = None;
        let mut message = section(Some(&values), |_, v| v.clone());
        message["type"] = "values".into();
        message["root"] = json!(self.root);
        message["field"] = json!(field);
        Some(message)
    }

    /// Takes the answer to a request. True when automatic refresh should count from now.
    pub fn answer(&mut self, request: Request, answer: Result<String, String>, cut: bool) -> bool {
        match request {
            Request::Repo => {
                match answer.and_then(|a| serde_json::from_str(&a).map_err(unexpected)) {
                    Ok(repo) => {
                        self.repo = Some(repo);
                        // Its runs are loaded when it is drawn.
                        self.error = None;
                        self.asleep = true;
                        return false;
                    }
                    Err(e) => self.error = Some(e),
                }
                true
            }
            // For an older filter: another request is under way.
            Request::Runs { query, .. } if self.query().as_ref() != Some(&query) => false,
            Request::Runs { query, .. } => {
                match answer.and_then(|a| lines(&a)) {
                    Ok(runs) => {
                        self.listed = query;
                        self.set_runs(runs);
                    }
                    Err(e) => self.runs_failed(e),
                }
                true
            }
            Request::Login => {
                match answer {
                    Ok(login) => self.login = Some(login.trim().to_owned()),
                    Err(e) => {
                        self.runs_failed(e);
                        return true;
                    }
                }
                self.request_runs();
                false
            }
            Request::Values { field } => {
                let values = answer.and_then(|a| match field {
                    Field::Workflow => Ok(lines(&a)?.iter().map(workflow).collect()),
                    _ => Ok(a.lines().map(named).collect()),
                });
                self.values.insert(field, values);
                false
            }
            Request::Jobs { run, updated_at } => {
                let jobs = answer.and_then(|a| lines::<Job>(&a));
                for job in jobs.iter().flatten() {
                    if self.viewed.contains_key(&job.id) {
                        self.set_viewed(job.clone());
                    }
                }
                store(&mut self.jobs, run, updated_at, jobs);
                if self.run == Some(run) {
                    self.need_details();
                }
                false
            }
            Request::Artifacts { run, updated_at } => {
                let artifacts = answer.and_then(|a| lines(&a));
                store(&mut self.artifacts, run, updated_at, artifacts);
                false
            }
            Request::Annotations { job } => {
                let annotations = answer.and_then(|a| lines(&a)).map(|mut all| {
                    all.sort_by_key(Annotation::rank);
                    all
                });
                self.annotations.insert(job, annotations);
                false
            }
            Request::Log { job, old_gh: false }
                if answer.as_ref().is_err_and(|e| gh::is_old_gh(e)) =>
            {
                self.request(Request::Log { job, old_gh: true });
                false
            }
            Request::Log { job, .. } => {
                if let Some(of) = self.finished_job(job) {
                    let log = answer.map(|raw| JobLog::parse(raw, of, cut));
                    self.logs.push_back((job, log));
                    self.trim_logs();
                }
                if let Some(viewed) = self.viewed.get_mut(&job) {
                    viewed.news = true;
                }
                false
            }
            Request::Job { job } => {
                match answer.and_then(|a| serde_json::from_str(&a).map_err(unexpected)) {
                    Ok(job) => self.set_viewed(job),
                    Err(e) => {
                        if let Some(viewed) = self.viewed.get_mut(&job) {
                            viewed.error = Some(e);
                            viewed.news = true;
                        }
                    }
                }
                false
            }
        }
    }

    fn set_runs(&mut self, runs: Vec<Run>) {
        self.error = None;
        let listed = |id: &u64| runs.iter().any(|r| r.id == *id);
        self.jobs.retain(|id, _| listed(id));
        self.artifacts.retain(|id, _| listed(id));
        self.opened.retain(|(id, _), _| listed(id));
        self.run = self.run.filter(listed);
        self.runs = Some(runs);
        let known: Vec<u64> = self.known_jobs().map(|j| j.id).collect();
        self.annotations.retain(|job, _| known.contains(job));
        self.need_of_run();
    }

    fn trim_logs(&mut self) {
        let size = |log: &Result<JobLog, String>| log.as_ref().map_or(0, JobLog::bytes);
        let mut total: usize = self.logs.iter().map(|(_, l)| size(l)).sum();
        while total > MAX_LOG_BYTES && self.logs.len() > 1 {
            total -= self.logs.pop_front().map_or(0, |(_, l)| size(&l));
        }
    }

    #[cfg(test)]
    pub fn forget_logs(&mut self) {
        self.logs.clear();
    }

    pub fn select_run(&mut self, run: u64) {
        if self.run != Some(run) {
            self.run = self.find_run(run).map(|r| r.id);
            self.job = None;
            self.group = None;
        }
        self.need_of_run();
    }

    /// Selects a job of the selected run, and opens the groups it is in.
    pub fn select_job(&mut self, job: u64) {
        self.job = Some(job);
        self.group = None;
        if let Some(run) = self.run
            && let Some(job) = self.job(run, job)
        {
            for path in jobs::groups_of(&job.name) {
                self.opened.insert((run, path), true);
            }
        }
        self.need_details();
    }

    pub fn select_group(&mut self, run: u64, path: String) {
        if self.run == Some(run) {
            self.job = None;
            self.group = Some(path);
        }
    }

    pub fn fold(&mut self, run: u64, path: String, open: bool) {
        self.opened.insert((run, path), open);
    }

    /// The page is new, or has another job's log: it needs the log again.
    pub fn forget_page(&mut self) {
        self.log_sent = None;
    }

    /// Asks for the jobs and artifacts of the selected run, unless the ones there are still right.
    fn need_of_run(&mut self) {
        let Some(run) = self.run.and_then(|run| self.find_run(run)) else {
            self.job = None;
            self.group = None;
            return;
        };
        let (id, updated_at) = (run.id, run.updated_at.clone());
        let jobs = is_current(&self.jobs, run);
        let artifacts = is_current(&self.artifacts, run);
        if !jobs {
            self.request(Request::Jobs {
                run: id,
                updated_at: updated_at.clone(),
            });
        }
        if !artifacts {
            self.request(Request::Artifacts {
                run: id,
                updated_at,
            });
        }
        self.need_details();
    }

    /// Asks for the log and annotations of the selected job, once it has finished.
    fn need_details(&mut self) {
        let (Some(run), Some(id)) = (self.run, self.job) else {
            return;
        };
        let Some(job) = self.job(run, id) else {
            // Running a job again gives it another id.
            if self.jobs.get(&run).is_some_and(|j| j.items.is_ok()) {
                self.job = None;
            }
            return;
        };
        if !job.completed() {
            return;
        }
        if self.log(id).is_none() {
            self.request(Request::Log {
                job: id,
                old_gh: false,
            });
        }
        if !self.annotations.contains_key(&id) {
            self.request(Request::Annotations { job: id });
        }
    }

    fn find_run(&self, id: u64) -> Option<&Run> {
        self.runs.iter().flatten().find(|r| r.id == id)
    }

    fn known_jobs(&self) -> impl Iterator<Item = &Job> {
        self.jobs
            .values()
            .filter_map(|j| j.items.as_ref().ok())
            .flatten()
    }

    /// A listed job, or one with a log viewer.
    fn finished_job(&self, id: u64) -> Option<&Job> {
        self.known_jobs()
            .chain(self.viewed.values().filter_map(|v| v.job.as_ref()))
            .find(|j| j.id == id && j.completed())
    }

    pub fn job(&self, run: u64, id: u64) -> Option<&Job> {
        let jobs = self.jobs.get(&run)?.items.as_ref().ok()?;
        jobs.iter().find(|j| j.id == id)
    }

    /// The selected job, or else the selected run.
    pub fn selected(&self) -> Option<Key> {
        let run = self.run?;
        Some(self.job.map_or(Key::Run(run), |job| Key::Job(run, job)))
    }

    /// The file and 0-based line an annotation of the selected job is about.
    pub fn annotation(&self, index: usize) -> Option<(&str, u32)> {
        let annotations = self.annotations.get(&self.job?)?.as_ref().ok()?;
        annotations.get(index)?.location()
    }

    /// The path in the project of a file of the repository.
    pub fn local(&self, path: &str) -> String {
        let absolute = format!("{}/{path}", self.dir.trim_end_matches('/'));
        repos::inside(&absolute, &self.root)
            .unwrap_or(&absolute)
            .to_owned()
    }

    fn log(&self, job: u64) -> Option<&Result<JobLog, String>> {
        self.logs
            .iter()
            .find(|(id, _)| *id == job)
            .map(|(_, log)| log)
    }

    /// The page of an item on GitHub, or of the repository's runs.
    pub fn url(&self, key: Option<Key>) -> Option<String> {
        let Some(key) = key else {
            return Some(format!("{}/actions", self.repo.as_ref()?.url));
        };
        match key {
            // GitHub has no page for a group.
            Key::Run(run) | Key::Group(run, _) => Some(self.find_run(run)?.html_url.clone()),
            Key::Job(run, job) => self.job(run, job)?.html_url.clone(),
            Key::Step(run, job, step) => Some(format!(
                "{}#step:{step}:1",
                self.job(run, job)?.html_url.as_ref()?
            )),
            // The browser, signed in to GitHub, downloads the artifact from there.
            Key::Artifact(run, artifact) => Some(format!(
                "{}/artifacts/{artifact}",
                self.find_run(run)?.html_url
            )),
        }
    }

    // --- log viewers ---------------------------------------------------------------

    /// Tells the log viewer of a job about it, and loads what is missing.
    pub fn view(&mut self, id: u64) {
        let known = self.known_jobs().find(|j| j.id == id).cloned();
        let viewed = self.viewed.entry(id).or_insert(Viewed {
            job: known,
            error: None,
            news: true,
        });
        viewed.news = true;
        self.need_viewed(id);
    }

    /// The log viewer was closed.
    pub fn close(&mut self, job: u64) {
        self.viewed.remove(&job);
    }

    /// Looks whether a job is done.
    pub fn look(&mut self, job: u64) {
        self.view(job);
        if !self.viewed_job(job).is_some_and(Job::completed) {
            self.request(Request::Job { job });
        }
    }

    /// Loads what failed to.
    pub fn view_again(&mut self, job: u64) {
        self.logs.retain(|(id, log)| *id != job || log.is_ok());
        if let Some(viewed) = self.viewed.get_mut(&job) {
            viewed.error = None;
        }
        self.view(job);
    }

    fn set_viewed(&mut self, job: Job) {
        let id = job.id;
        let Some(viewed) = self.viewed.get_mut(&id) else {
            return;
        };
        // A job that is done stays so: this is an older answer.
        if !viewed.job.as_ref().is_some_and(Job::completed) {
            viewed.job = Some(job);
        }
        viewed.error = None;
        viewed.news = true;
        self.need_viewed(id);
    }

    fn need_viewed(&mut self, id: u64) {
        let Some(viewed) = self.viewed.get(&id) else {
            return;
        };
        match &viewed.job {
            None if viewed.error.is_none() => self.request(Request::Job { job: id }),
            Some(job) if job.completed() && self.log(id).is_none() => {
                self.request(Request::Log {
                    job: id,
                    old_gh: false,
                });
            }
            _ => {}
        }
    }

    fn viewed_job(&self, id: u64) -> Option<&Job> {
        self.viewed.get(&id)?.job.as_ref()
    }

    /// The log of a job with a log viewer. One that was dropped is loaded again, and then the page asks again.
    pub fn viewed_log(&mut self, id: u64) -> Option<&JobLog> {
        if !self.viewed.contains_key(&id) || self.log(id).is_none() {
            self.view(id);
        }
        self.log(id)?.as_ref().ok()
    }

    pub fn viewed_url(&self, id: u64, step: Option<u32>) -> Option<String> {
        let url = self.viewed_job(id)?.html_url.as_ref()?;
        Some(step.map_or_else(|| url.clone(), |n| format!("{url}#step:{n}:1")))
    }

    /// What to tell the log viewers.
    pub fn take_news(&mut self, now: Millis, preferences: Preferences) -> Vec<News> {
        let ids: Vec<u64> = self
            .viewed
            .iter_mut()
            .filter_map(|(id, viewed)| std::mem::take(&mut viewed.news).then_some(*id))
            .collect();
        ids.into_iter()
            .map(|id| News {
                job: id,
                about: self.viewed_job(id).map(|j| (j.state(), j.name.clone())),
                message: self.viewed_state(id, now, preferences),
            })
            .collect()
    }

    fn viewed_state(&self, id: u64, now: Millis, preferences: Preferences) -> Value {
        let error = self.viewed.get(&id).and_then(|v| v.error.as_ref());
        let Some(job) = self.viewed_job(id) else {
            return json!({
                "type": "job",
                "message": error.map_or("Loading the job…", |e| e),
                "loading": error.is_none(),
                "failed": error.is_some(),
                "preferences": preferences,
                "steps": [],
            });
        };
        let log = self.log(id).and_then(|log| log.as_ref().ok());
        let steps: Vec<_> = match log {
            Some(log) => log
                .steps
                .iter()
                .map(|s| {
                    let mut row = step_row(&s.step, now);
                    row["errors"] = s.errors.into();
                    row["empty"] = s.is_empty().into();
                    row
                })
                .collect(),
            None => job.steps.iter().map(|s| step_row(s, now)).collect(),
        };
        json!({
            "type": "job",
            "id": job.id,
            "title": job.name,
            "icon": job.state().icon(),
            "detail": dotted([shown_state(job.state()), job.duration(now)]),
            "completed": job.completed(),
            // An older state is shown until it could be loaded again.
            "message": self.log_message(job),
            "loading": job.completed() && self.log(id).is_none(),
            "failed": self.log(id).is_some_and(Result::is_err),
            "loaded": log.is_some_and(|log| !log.is_empty()),
            "cut": log.is_some_and(|log| log.cut),
            "preferences": preferences,
            "steps": steps,
        })
    }

    // --- what the page shows -----------------------------------------------------------

    /// Everything but the log.
    pub fn state(&self, now: Millis, by_status: bool) -> Value {
        let described = self.described();
        let message = match (&self.runs, &self.error) {
            (Some(runs), _) if !runs.is_empty() => None,
            (Some(_), None) if self.outdated() => Some("Loading workflow runs…".into()),
            (Some(_), _) if self.listed.is_all() => {
                Some("This repository has no workflow runs.".into())
            }
            (Some(_), _) => Some(format!("No runs match: {}", described.join(" · "))),
            (None, Some(error)) => Some(error.clone()),
            (None, None) => Some("Loading workflow runs…".into()),
        };
        let runs: Vec<_> = self
            .runs
            .iter()
            .flatten()
            .map(|r| run_row(r, now))
            .collect();
        let run = self.run.and_then(|id| self.find_run(id));
        let job = run.and_then(|run| self.job(run.id, self.job?));
        let of_run = run.and_then(|run| self.jobs.get(&run.id));
        let group = self.group.as_ref().and_then(|path| {
            let jobs = of_run?.items.as_ref().ok()?;
            Some((path, jobs::members(jobs, by_status, path)?))
        });
        json!({
            "type": "state",
            "root": self.root,
            "message": message,
            "filter": self.filter,
            "branch": self.head.branch(),
            "outdated": self.runs.is_some() && self.outdated(),
            "runs": runs,
            "run": run.map(|run| json!({
                "id": run.id,
                "key": Key::Run(run.id).to_string(),
                "title": run.display_title,
                "jobs": self.job_rows(run.id, now, by_status),
                "byStatus": by_status,
                "artifacts": section(self.artifacts.get(&run.id).map(|a| &a.items), |_, a| json!({
                    "id": a.id,
                    "key": Key::Artifact(run.id, a.id).to_string(),
                    "title": a.name,
                    "icon": "artifact",
                    "detail": a.detail(now),
                    "expired": a.expired(now).is_some(),
                    "downloading": self.is_downloading(a.id),
                })),
                "info": run_info(run, self.artifacts.get(&run.id).and_then(|a| Some(a.items.as_ref().ok()?.len())), now),
            })),
            "group": run.zip(group).map(|(run, (path, group))| json!({
                "key": Key::Group(run.id, path.clone()).to_string(),
                "jobs": group.iter().map(|(name, job)| job_row(run.id, name, job, now)).collect::<Vec<_>>(),
            })),
            "job": run.zip(job).map(|(run, job)| json!({
                "id": job.id,
                "key": Key::Job(run.id, job.id).to_string(),
                "title": job.name,
                "steps": job.steps.iter().map(|s| step_row(s, now)).collect::<Vec<_>>(),
                "log": self.log_message(job),
                "annotations": if job.completed() {
                    section(self.annotations.get(&job.id), annotation_row)
                } else {
                    json!({"message": "GitHub lists the annotations when the job finishes."})
                },
                "info": job_info(job, now),
            })),
        })
    }

    /// The tree of a run's jobs, with those in folded groups marked: the page may have to select one of them again.
    fn job_rows(&self, run: u64, now: Millis, by_status: bool) -> Value {
        let jobs = match self.jobs.get(&run).map(|of| &of.items) {
            Some(Ok(jobs)) => jobs,
            Some(Err(e)) => return json!({"message": e}),
            None => return json!({"message": "Loading…"}),
        };
        let opened = |path: &str| self.opened.get(&(run, path.to_owned())).copied();
        let rows: Vec<_> = jobs::rows(jobs, by_status, opened)
            .into_iter()
            .map(|row| tree_row(run, row, now))
            .collect();
        json!({"items": rows})
    }

    /// Why there is no log to show, if there is none.
    fn log_message(&self, job: &Job) -> Option<&str> {
        match self.log(job.id) {
            _ if !job.completed() => Some("GitHub makes the log available when the job finishes."),
            None => Some("Loading the log…"),
            Some(Err(e)) if e.contains("HTTP 404") || e.contains("HTTP 410") => {
                Some("GitHub has no log for this job: it never ran, or its log expired.")
            }
            Some(Err(e)) => Some(e),
            Some(Ok(log)) if log.is_empty() => Some("Nothing was logged."),
            Some(Ok(_)) => None,
        }
    }

    /// The selected job's log, unless the page already has it. It is large, so it goes apart from the rest.
    pub fn take_log(&mut self, now: Millis) -> Option<Value> {
        let id = self.job.filter(|_| self.log_sent != self.job)?;
        let Some(Ok(log)) = self.log(id) else {
            return None;
        };
        let steps: Vec<_> = log
            .shown()
            .into_iter()
            .map(|(step, text)| {
                let mut row = step_row(step, now);
                row["text"] = text.into();
                row
            })
            .collect();
        let message = json!({"type": "log", "root": self.root, "job": id, "steps": steps});
        self.log_sent = Some(id);
        Some(message)
    }

    pub fn status(&self) -> Option<String> {
        let repo = self.repo.as_ref()?;
        let mut parts = vec![repo.name.clone()];
        parts.extend(self.described());
        let shown = parts.join(" · ");
        Some(match (&self.error, &self.runs) {
            (Some(error), Some(_)) => format!("{shown}: could not refresh. {error}"),
            (_, Some(_)) if self.outdated() => format!("{shown} · Loading…"),
            _ => shown,
        })
    }

    fn described(&self) -> Vec<String> {
        self.filter
            .as_ref()
            .map(|f| f.describe(&self.head))
            .unwrap_or_default()
    }
}

/// Asking again won't help.
fn refused(error: &str) -> bool {
    error.contains("HTTP 403") || error.contains("HTTP 404")
}

/// A branch or user that a filter offers.
fn named(name: &str) -> Value {
    json!({"label": name, "value": Choice::Named(name.into())})
}

fn workflow(workflow: &Workflow) -> Value {
    json!({"label": workflow.name, "value": workflow})
}

/// A list that may still be loading, or have failed to.
fn section<T>(items: Option<&Result<Vec<T>, String>>, row: impl Fn(usize, &T) -> Value) -> Value {
    match items {
        None => json!({"message": "Loading…"}),
        Some(Err(e)) => json!({"message": e}),
        Some(Ok(items)) => {
            let rows: Vec<_> = items.iter().enumerate().map(|(i, t)| row(i, t)).collect();
            json!({"items": rows})
        }
    }
}

fn run_row(run: &Run, now: Millis) -> Value {
    let workflow = run.name.as_deref().unwrap_or("workflow");
    let started = run.run_started_at.as_deref().unwrap_or(&run.updated_at);
    json!({
        "id": run.id,
        "key": Key::Run(run.id).to_string(),
        "title": run.display_title,
        "number": run.run_number,
        "workflow": workflow,
        "branch": run.head_branch,
        "icon": run.state().icon(),
        "detail": dotted([
            Some(format!("{workflow} #{}", run.run_number)),
            run.head_branch.clone(),
            Some(run.event.clone()),
            shown_state(run.state()),
            run.duration(now),
            ago(started, now),
        ]),
    })
}

fn tree_row(run: u64, row: Row, now: Millis) -> Value {
    let mut shown = match row.item {
        Item::Job(job) => job_row(run, row.title, job, now),
        Item::Group {
            path,
            open,
            summary,
        } => json!({
            "key": Key::Group(run, path.clone()).to_string(),
            "title": row.title,
            "name": path,
            "icon": summary.state.icon(),
            "detail": summary.detail,
            "open": open,
        }),
    };
    shown["depth"] = row.depth.into();
    shown["hidden"] = row.hidden.into();
    shown
}

/// A job, by its name in the group it is listed in.
fn job_row(run: u64, title: &str, job: &Job, now: Millis) -> Value {
    json!({
        "id": job.id,
        "key": Key::Job(run, job.id).to_string(),
        "title": title,
        "name": job.name,
        "icon": job.state().icon(),
        "detail": dotted([shown_state(job.state()), job.duration(now)]),
    })
}

fn step_row(step: &Step, now: Millis) -> Value {
    json!({
        "number": step.number,
        "title": step.name,
        "icon": step.state().icon(),
        "failed": step.state() == State::Failure,
        "detail": dotted([shown_state(step.state()), step.duration(now)]),
    })
}

fn annotation_row(index: usize, a: &Annotation) -> Value {
    json!({
        "index": index,
        "icon": a.icon(),
        "title": a.title.as_deref().filter(|t| !t.trim().is_empty()),
        "text": a.message.as_deref().unwrap_or_default().trim(),
        "location": a.location().map(|(path, line)| format!("{path}:{}", line + 1)),
    })
}

/// `passed` goes without saying: the icon shows it, and most items are.
fn shown_state(state: State) -> Option<String> {
    (state != State::Success).then(|| state.label().to_owned())
}

fn dotted<const N: usize>(parts: [Option<String>; N]) -> String {
    parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

/// `artifacts`: how many there are, once that is known.
fn run_info(run: &Run, artifacts: Option<usize>, now: Millis) -> Value {
    info(&[
        ("Title", text(&run.display_title)),
        ("Workflow", run.name.as_deref().and_then(text)),
        ("Number", text(&format!("#{}", run.run_number))),
        ("Attempt", number(run.run_attempt)),
        ("Status", text(run.state().label())),
        ("Branch", run.head_branch.as_deref().and_then(text)),
        ("Commit", text(&run.head_sha)),
        ("Event", text(&run.event)),
        ("Actor", run.actor.as_deref().and_then(text)),
        ("Started", time(run.run_started_at.as_deref(), now)),
        ("Duration", run.duration(now).map(Value::from)),
        ("Artifacts", artifacts.map(|n| n.to_string().into())),
        ("Page", text(&run.html_url)),
    ])
}

fn job_info(job: &Job, now: Millis) -> Value {
    info(&[
        ("Job", text(&job.name)),
        ("Status", text(job.state().label())),
        ("Runner", job.runner_name.as_deref().and_then(text)),
        (
            "Runner group",
            job.runner_group_name.as_deref().and_then(text),
        ),
        ("Labels", text(&job.labels.join(", "))),
        ("Attempt", number(job.run_attempt)),
        ("Commit", job.commit().map(Value::from)),
        ("Started", time(job.started_at.as_deref(), now)),
        ("Completed", time(job.completed_at.as_deref(), now)),
        ("Duration", job.duration(now).map(Value::from)),
        ("Page", job.html_url.as_deref().and_then(text)),
    ])
}

fn text(text: &str) -> Option<Value> {
    (!text.is_empty()).then(|| text.into())
}

fn number(number: Option<u64>) -> Option<Value> {
    number.map(|n| n.to_string().into())
}

/// A time and its age. The page knows the user's time zone, which the plugin doesn't.
fn time(time: Option<&str>, now: Millis) -> Option<Value> {
    let time = time?;
    Some(json!({"time": parse_time(time)?, "ago": ago(time, now)}))
}

/// The rows that have a value.
fn info(rows: &[(&str, Option<Value>)]) -> Value {
    rows.iter()
        .filter_map(|(name, value)| Some(json!([name, value.as_ref()?])))
        .collect()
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
