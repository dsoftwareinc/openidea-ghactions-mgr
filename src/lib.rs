//! GitHub Actions Manager for OpenIDEA: a tool window with a repository's workflow runs, their jobs and logs.
//!
//! `repos` finds a project's repositories, `session` holds what is known about one, `page` is the HTML that shows it, `gh` runs the GitHub
//! CLI in the background, and this file connects them to the IDE's calls: views, commands and timers.

mod filter;
mod gh;
mod joblog;
mod jobs;
mod model;
mod page;
mod repos;
mod session;
mod viewer;
mod workflow_file;

use std::time::{SystemTime, UNIX_EPOCH};

use openidea_plugin::host::{self, Project};
use openidea_plugin::views::{Body, Button, View, ViewEvent, Viewport, Views, WebTab, WebTabPatch};
use openidea_plugin::{
    Error, Event, EventKind, Invocation, NotificationLevel, Plugin, RepositoryInfo, register_plugin,
};

use filter::{Filter, Head};
use gh::{
    Action, Download, Downloaded, HostSpawner, Outcome, Request, Running, Spawner, host_error,
};
use model::{Millis, Repo};
use repos::Found;
use serde_json::{Value, json};
use session::{Key, Session};
use viewer::{Op, Preferences};

const VIEW: &str = "runs";
/// The shortest timer the IDE accepts.
const POLL_MS: u32 = 250;
const POLL_LOST_MS: Millis = 5_000;
/// GitHub may answer with the old state right after a change (an assumption), so there is a second look.
const AGAIN_MS: u32 = 3_000;
/// The IDE lets a plugin keep 8 processes running.
const MAX_PROCESSES: usize = 6;
/// The other two. They may take long, so they don't take the place of requests.
const MAX_DOWNLOADS: usize = 2;
/// Where the folder of the last download is stored.
const DOWNLOADS_KEY: &str = "downloads";

pub struct GhActions {
    spawner: Box<dyn Spawner>,
    projects: Vec<Repositories>,
    /// One per repository of a project. A session's timers are named after its place here, so none is ever removed.
    sessions: Vec<Session>,
    /// Jobs are listed by status instead of creation time.
    by_status: bool,
}

/// The repositories of a project.
struct Repositories {
    /// The project's folder.
    root: String,
    /// Their places in `GhActions::sessions`.
    sessions: Vec<usize>,
    /// The address of the one the user chose, or else of the first one shown, so that a new one doesn't replace it.
    chosen: Option<String>,
}

impl Default for GhActions {
    fn default() -> Self {
        Self {
            spawner: Box::new(HostSpawner),
            projects: Vec::new(),
            sessions: Vec::new(),
            by_status: false,
        }
    }
}

impl GhActions {
    /// The session of the repository that the window shows, started when the project is new.
    fn session(&mut self, ctx: &Invocation) -> Result<(usize, Project), Error> {
        let project = ctx
            .project()
            .ok_or_else(|| Error::Invalid("Open a project first.".into()))?;
        let root = project.root()?;
        let at = self.projects.iter().position(|p| p.root == root);
        let at = at.unwrap_or_else(|| {
            // Without the permission, a new clone shows up after a refresh.
            let _ = host::subscribe(EventKind::VcsChanged);
            let chosen = host::storage::get(&chosen_key(&root)).ok().flatten();
            self.projects.push(Repositories {
                root,
                sessions: Vec::new(),
                chosen,
            });
            self.discover(self.projects.len() - 1, &project);
            self.projects.len() - 1
        });
        Ok((self.shown(at), project))
    }

    /// Finds the project's repositories.
    fn discover(&mut self, at: usize, project: &Project) {
        let root = self.projects[at].root.clone();
        let clones = git_repositories(project, &root);
        let mut found = repos::find(&clones);
        if found.is_empty() {
            // `gh` says what is missing, or finds what the IDE may not tell.
            found.push(Found {
                dir: root.clone(),
                repo: None,
            });
        }
        let mut sessions = Vec::new();
        for found in found {
            let index = self
                .sessions
                .iter()
                .position(|s| s.is_of(&root, &found))
                .unwrap_or_else(|| {
                    self.sessions
                        .push(Session::new(root.clone(), found, runs_shown()));
                    self.sessions.len() - 1
                });
            sessions.push(index);
        }
        self.projects[at].sessions = sessions.clone();
        for index in sessions {
            let session = &mut self.sessions[index];
            let clone = clones.iter().find(|c| c.root == session.dir);
            session.set_head(clone.map_or(Head::Unknown, Head::of));
            session.identify();
            self.pump(index, project);
        }
    }

    /// The sessions with a tab: those known to be on GitHub, once each.
    fn tabs(&self, at: usize) -> Vec<(usize, &Repo)> {
        let mut tabs: Vec<(usize, &Repo)> = Vec::new();
        for &index in &self.projects[at].sessions {
            if let Some(repo) = self.sessions[index].repo()
                && !tabs.iter().any(|(_, r)| r.same(repo))
            {
                tabs.push((index, repo));
            }
        }
        tabs
    }

    /// The session on screen: the chosen one, or else the first on GitHub.
    fn shown(&self, at: usize) -> usize {
        let Repositories {
            sessions, chosen, ..
        } = &self.projects[at];
        let tabs = self.tabs(at);
        let chosen = tabs.iter().find(|(_, r)| Some(&r.url) == chosen.as_ref());
        chosen
            .or(tabs.first())
            .map_or(sessions[0], |(index, _)| *index)
    }

    /// Whether a session is the one on screen in its project.
    fn is_shown(&self, index: usize) -> bool {
        let at = self
            .projects
            .iter()
            .position(|p| p.sessions.contains(&index));
        at.is_some_and(|at| self.shown(at) == index)
    }

    fn choose(&mut self, ctx: &Invocation, id: String) -> Result<(), Error> {
        let (before, _) = self.session(ctx)?;
        let root = &self.sessions[before].root;
        if let Some(project) = self.projects.iter_mut().find(|p| p.root == *root) {
            // Without the permission it is forgotten when the plugin stops.
            let _ = host::storage::set(&chosen_key(root), &id);
            project.chosen = Some(id);
        }
        let (now, _) = self.session(ctx)?;
        if now != before {
            self.sessions[before].asleep = true;
            self.sessions[now].forget_page();
        }
        host::refresh_view(VIEW);
        Ok(())
    }

    /// Reads the branch again, as the IDE may not be allowed to tell when it changes.
    fn follow_checkout(&mut self, index: usize, project: &Project) {
        let session = &mut self.sessions[index];
        if let Some(info) = git_repository(project, &session.root, &session.dir) {
            session.set_head(Head::of(&info));
        }
    }

    /// Refreshes a repository that is on screen.
    fn load(&mut self, index: usize, project: &Project, by_hand: bool) {
        let session = &mut self.sessions[index];
        session.asleep = false;
        session.runs_shown = runs_shown();
        if let Some(repo) = session.repo()
            && session.filter().is_none()
        {
            let filter = stored_filter(repo, session.head());
            session.set_filter(filter);
        }
        session.refresh(by_hand);
        self.pump(index, project);
    }

    /// Starts the requests that are waiting, and a timer to read the answers.
    fn pump(&mut self, index: usize, project: &Project) {
        let mut running: usize = self
            .sessions
            .iter()
            .map(|s| s.running.len() + s.acting.len())
            .sum();
        let mut failed = false;
        // Changes go first.
        while running < MAX_PROCESSES
            && let session = &mut self.sessions[index]
            && let Some(repo) = session.repo().cloned()
            && let Some(action) = session.actions.pop_front()
        {
            let stdin = action.stdin();
            match self
                .spawner
                .spawn(&action.args(&repo), stdin.as_deref(), None, project)
            {
                Ok(proc) => {
                    session.acting.push(Running::new(action, proc, now()));
                    running += 1;
                }
                Err(e) => self.acted(index, &action, Outcome::Refused(host_error(&e))),
            }
        }
        while running < MAX_PROCESSES
            && let Some(request) = self.sessions[index].queue.pop_front()
        {
            let session = &mut self.sessions[index];
            let clone = session.clone_dir().filter(|_| request == Request::Repo);
            match self
                .spawner
                .spawn(&request.args(session.repo()), None, clone, project)
            {
                Ok(proc) => {
                    session.running.push(Running::new(request, proc, now()));
                    running += 1;
                }
                Err(e) => {
                    failed = true;
                    if session.answer(request, Err(host_error(&e)), false) && self.is_shown(index) {
                        schedule_refresh(index);
                    }
                }
            }
        }
        self.pump_downloads(index, project);
        // Setting a timer again replaces it: drawing often must not put it off. One that is overdue was lost, as a
        // timer ends with the window that set it.
        let session = &mut self.sessions[index];
        if session.busy()
            && session
                .poll_due
                .is_none_or(|due| now() > due + POLL_LOST_MS)
        {
            session.poll_due = Some(now() + Millis::from(POLL_MS));
            schedule(&format!("poll:{index}"), POLL_MS);
        }
        if failed {
            host::refresh_view(VIEW);
        }
    }

    /// Changes something on GitHub, unless the same change is still under way. Call it for what the user asked for,
    /// after looking the item up again: it may have changed since it was drawn.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the first feature that changes something calls it"
        )
    )]
    fn act(&mut self, index: usize, project: &Project, action: Action) {
        let already = action.already.clone();
        if self.sessions[index].act(action) {
            self.pump(index, project);
        } else {
            host::notify(NotificationLevel::Info, "GitHub Actions", &already);
        }
    }

    /// Tells how a change went, and looks at what it did. The caller pumps.
    fn acted(&mut self, index: usize, action: &Action, outcome: Outcome) {
        let (level, text) = match &outcome {
            Outcome::Done => (NotificationLevel::Info, action.done.clone()),
            Outcome::Refused(why) => (
                NotificationLevel::Error,
                format!("{}: {why}", action.refused),
            ),
            Outcome::Unknown => (
                NotificationLevel::Warning,
                format!("No answer from GitHub: check whether {}.", action.check),
            ),
        };
        host::notify(level, "GitHub Actions", &text);
        if !matches!(outcome, Outcome::Refused(_)) {
            self.sessions[index].changed(action.run);
            schedule(&format!("again:{index}"), AGAIN_MS);
        }
    }

    fn pump_downloads(&mut self, index: usize, project: &Project) {
        while self
            .sessions
            .iter()
            .map(|s| s.downloading.len())
            .sum::<usize>()
            < MAX_DOWNLOADS
            && let session = &mut self.sessions[index]
            && let Some(repo) = session.repo().cloned()
            && let Some(download) = session.waiting.pop_front()
        {
            match self
                .spawner
                .spawn(&download.args(&repo), None, None, project)
            {
                Ok(proc) => session
                    .downloading
                    .push(Running::new(download, proc, now())),
                Err(e) => not_downloaded(&download, &host_error(&e), false),
            }
        }
    }

    /// Downloads an artifact into a folder that the user picks. That is the confirmation.
    fn download(
        &mut self,
        index: usize,
        project: &Project,
        run: u64,
        id: u64,
    ) -> Result<(), Error> {
        let session = &mut self.sessions[index];
        let Some((artifact, number)) = session.artifact(run, id) else {
            return Ok(());
        };
        let name = &artifact.name;
        let refuse = |why: &str| {
            host::notify(NotificationLevel::Error, "GitHub Actions", why);
            Ok(())
        };
        if session.is_downloading(id) {
            let already = format!("Already downloading {name}.");
            host::notify(NotificationLevel::Info, "GitHub Actions", &already);
            return Ok(());
        }
        if let Some(expired) = artifact.expired(now()) {
            return refuse(&format!("{name} {expired}."));
        }
        if !artifact.has_plain_name() {
            return refuse(&format!(
                "Could not download {name}: no folder can have that name."
            ));
        }
        // Without the permission, the IDE picks where to start.
        let last = host::storage::get(DOWNLOADS_KEY).ok().flatten();
        let Some(folder) = host::pick_directory(&format!("Download {name} Into"), last.as_deref())?
        else {
            return Ok(());
        };
        if folder.starts_with('/') != session.root.starts_with('/') {
            return refuse(&format!(
                "Could not download {name}: the project is on a remote machine, which has no folder {folder}."
            ));
        }
        let _ = host::storage::set(DOWNLOADS_KEY, &folder);
        let download = Download::new(artifact, run, number, folder);
        session.waiting.push_back(download);
        self.pump(index, project);
        host::refresh_view(VIEW);
        Ok(())
    }

    fn cancel_download(&mut self, index: usize, project: &Project, artifact: u64) {
        if let Some((download, started)) = self.sessions[index].cancel_download(artifact) {
            let mut text = format!("Cancelled the download of {}.", download.name);
            if started {
                text += &part_of(&download);
            }
            host::notify(NotificationLevel::Info, "GitHub Actions", &text);
        }
        self.pump(index, project);
        host::refresh_view(VIEW);
    }

    /// Looks which downloads ended. True if one did.
    fn poll_downloads(&mut self, index: usize) -> bool {
        let session = &mut self.sessions[index];
        let mut ended = false;
        for mut running in std::mem::take(&mut session.downloading) {
            let Some(outcome) = running.poll(now()) else {
                session.downloading.push(running);
                continue;
            };
            ended = true;
            let mut download = running.request;
            match outcome {
                Downloaded::Done => {
                    let text = format!("Downloaded {} to {}", download.name, download.target());
                    host::notify(NotificationLevel::Info, "GitHub Actions", &text);
                }
                Downloaded::Taken if download.rename() => session.waiting.push_front(download),
                Downloaded::Taken => {
                    not_downloaded(&download, "too many folders have its name", false);
                }
                Downloaded::Failed { why, part } => not_downloaded(&download, &why, part),
            }
        }
        ended
    }

    /// Reads the answers that came in.
    fn poll(&mut self, index: usize, project: &Project) {
        let session = &mut self.sessions[index];
        session.poll_due = None;
        let mut answered = false;
        let mut refreshed = false;
        for mut running in std::mem::take(&mut session.running) {
            match running.poll(now()) {
                None => session.running.push(running),
                Some(answer) => {
                    answered = true;
                    refreshed |= session.answer(running.request, answer, running.cut);
                }
            }
        }
        for mut acting in std::mem::take(&mut session.acting) {
            match acting.poll(now()) {
                None => self.sessions[index].acting.push(acting),
                Some(outcome) => {
                    answered = true;
                    self.acted(index, &acting.request, outcome);
                }
            }
        }
        answered |= self.poll_downloads(index);
        if self.is_shown(index) {
            if refreshed {
                schedule_refresh(index);
            }
            // It was drawn before `gh` said which repository it is.
            if self.sessions[index].drawn && self.sessions[index].asleep {
                self.load(index, project, false);
            }
        }
        self.pump(index, project);
        self.post_news(index);
        if answered {
            host::refresh_view(VIEW);
        }
    }

    /// Refreshes on a timer while the view is on screen. The IDE doesn't tell when it gets hidden, but it stops
    /// drawing it, so nothing drawn since the last refresh means nobody is looking.
    fn auto_refresh(&mut self, index: usize, project: &Project) {
        if !self.is_shown(index) {
            return;
        }
        if std::mem::take(&mut self.sessions[index].drawn) {
            self.follow_checkout(index, project);
            self.load(index, project, false);
        } else {
            self.sessions[index].asleep = true;
        }
    }

    fn refresh(&mut self, ctx: &Invocation) -> Result<(), Error> {
        let (before, project) = self.session(ctx)?;
        let root = &self.sessions[before].root;
        if let Some(at) = self.projects.iter().position(|p| p.root == *root) {
            for index in self.projects[at].sessions.clone() {
                self.sessions[index].forget_failure();
            }
            self.discover(at, &project);
        }
        let (index, project) = self.session(ctx)?;
        self.load(index, &project, true);
        host::refresh_view(VIEW);
        Ok(())
    }

    /// A commit, a checkout, a new clone or remote.
    fn vcs_changed(&mut self, ctx: &Invocation) {
        let Some(project) = ctx.project() else { return };
        let root = project.root().ok();
        let Some(at) = self
            .projects
            .iter()
            .position(|p| Some(&p.root) == root.as_ref())
        else {
            return;
        };
        self.discover(at, &project);
        host::refresh_view(VIEW);
    }

    fn open_on_github(&mut self, ctx: &Invocation, key: Option<Key>) -> Result<(), Error> {
        let (index, _) = self.session(ctx)?;
        let url = self.sessions[index]
            .url(key)
            .ok_or_else(|| Error::NotFound("a page on GitHub".into()))?;
        host::open_url(&url)
    }

    /// What the user did in the page.
    fn page_message(&mut self, ctx: &Invocation, text: &str) -> Result<(), Error> {
        let message = page::Message::parse(text)?;
        let (index, project) = self.session(ctx)?;
        let session = &mut self.sessions[index];
        match message {
            page::Message::Ready => session.forget_page(),
            page::Message::Filter { filter } => {
                if let Some(repo) = session.repo()
                    && let Ok(text) = serde_json::to_string(&filter)
                {
                    // Without the permission it is forgotten when the plugin stops.
                    let _ = host::storage::set(&filter_key(repo), &text);
                }
                session.set_filter(filter);
            }
            page::Message::Values { field } => session.need_values(field),
            page::Message::Repo { id } => return self.choose(ctx, id),
            page::Message::Run { id } => session.select_run(id),
            page::Message::Job { id } => {
                session.select_job(id);
                session.forget_page();
            }
            page::Message::Group { key } => {
                if let Some(Key::Group(run, path)) = Key::parse(&key) {
                    session.select_group(run, path);
                }
            }
            page::Message::Fold { key, open } => {
                if let Some(Key::Group(run, path)) = Key::parse(&key) {
                    session.fold(run, path, open);
                }
            }
            page::Message::Sort { by_status } => self.by_status = by_status,
            page::Message::View { key } => {
                let key = Key::parse(&key).ok_or(Error::Invalid(key))?;
                return self.open_log(index, &project, &key);
            }
            page::Message::Open { key } => {
                let key = Key::parse(&key).ok_or(Error::Invalid(key))?;
                return self.open_on_github(ctx, Some(key));
            }
            page::Message::Download { key } => {
                if let Some(Key::Artifact(run, artifact)) = Key::parse(&key) {
                    return self.download(index, &project, run, artifact);
                }
            }
            page::Message::Cancel { key } => {
                if let Some(Key::Artifact(_, artifact)) = Key::parse(&key) {
                    self.cancel_download(index, &project, artifact);
                }
                return Ok(());
            }
            page::Message::Annotation { index } => {
                let Some((path, line)) = session.annotation(index) else {
                    return Ok(());
                };
                let path = session.local(path);
                if host::open_location(&path, line, 0).is_err() {
                    host::notify(
                        NotificationLevel::Warning,
                        "GitHub Actions",
                        &format!("Could not open {path}: it may not be in this checkout."),
                    );
                }
                return Ok(());
            }
        }
        self.pump(index, &project);
        host::refresh_view(VIEW);
        Ok(())
    }

    /// Opens the log viewer on a job or one of its steps, or shows it if it is open.
    fn open_log(&mut self, index: usize, project: &Project, key: &Key) -> Result<(), Error> {
        let (run, id, step) = match *key {
            Key::Job(run, job) => (run, job, None),
            Key::Step(run, job, step) => (run, job, Some(step)),
            _ => return Ok(()),
        };
        let session = &mut self.sessions[index];
        let (Some(job), Some(repo)) = (session.job(run, id), session.repo()) else {
            return Ok(());
        };
        let mut tab = WebTab::new(viewer::TAB, id.to_string(), viewer::title(&job.name));
        tab.badge = Some(viewer::badge(job.state()));
        tab.badge_tooltip = Some(job.state().label().into());
        // The time tells the page that it was opened again, maybe on the same step.
        let params = json!({"repo": repo.url, "step": step, "at": now()});
        tab.params = Some(params.to_string());
        host::open_web_tab(&tab)?;
        session.view(id);
        self.pump(index, project);
        self.post_news(index);
        Ok(())
    }

    /// Tells the log viewers what changed.
    fn post_news(&mut self, index: usize) {
        let news = self.sessions[index].take_news(now(), Preferences::stored());
        for mut news in news {
            let key = news.job.to_string();
            if let Some((state, name)) = news.about {
                let patch = WebTabPatch {
                    title: Some(viewer::title(&name)),
                    badge: Some(viewer::badge(state)),
                    badge_tooltip: Some(state.label().into()),
                    ..WebTabPatch::default()
                };
                let _ = host::update_web_tab(viewer::TAB, &key, &patch);
            }
            news.message["refresh"] = json!(refresh_ms());
            news.message["icons"] = page::icons();
            post_to_viewer(&key, &news.message);
        }
    }

    /// What the user did in the log viewer of the job `key`, or what its page asks for.
    fn viewer_message(&mut self, ctx: &Invocation, key: &str, text: &str) -> Result<(), Error> {
        let message = viewer::Message::parse(text)?;
        let job: u64 = key.parse().map_err(|_| Error::Invalid(key.into()))?;
        let (shown, project) = self.session(ctx)?;
        let sessions = self
            .projects
            .iter()
            .find(|p| p.sessions.contains(&shown))
            .map(|p| p.sessions.clone())
            .unwrap_or_default();
        let of_repo = |i: &usize| {
            self.sessions[*i]
                .repo()
                .is_some_and(|r| r.url == message.repo)
        };
        // Until `gh` said which repository it is, there is none. The page asks again.
        let Some(index) = sessions.into_iter().find(of_repo) else {
            return Ok(());
        };
        let session = &mut self.sessions[index];
        match message.op {
            Op::Ready => session.view(job),
            Op::Look => session.look(job),
            Op::Again => session.view_again(job),
            Op::Step { n, from } => {
                if let Some(part) = session.viewed_log(job).and_then(|log| log.part(n, from)) {
                    let mut message = json!(part);
                    message["type"] = "step".into();
                    message["n"] = n.into();
                    message["from"] = from.into();
                    post_to_viewer(key, &message);
                }
            }
            Op::Raw { from } => {
                if let Some((text, next)) =
                    session.viewed_log(job).and_then(|log| log.raw_part(from))
                {
                    let message = json!({"type": "raw", "from": from, "text": text, "next": next});
                    post_to_viewer(key, &message);
                }
            }
            Op::Copy { n } => {
                if let Some(text) = session.viewed_log(job).map(|log| log.copied(n)) {
                    copy(key, n, &text);
                }
            }
            Op::Open { n } => {
                if let Some(url) = session.viewed_url(job, n) {
                    host::open_url(&url)?;
                }
            }
            Op::Url { url } => {
                if viewer::is_web_link(&url) {
                    host::open_url(&url)?;
                }
            }
            Op::Preferences(preferences) => preferences.store(),
        }
        self.pump(index, &project);
        self.post_news(index);
        Ok(())
    }

    /// Sends the page what it shows. One that isn't loaded yet misses it, and asks when it is.
    fn post(&mut self, index: usize) {
        let mut state = self.sessions[index].state(now(), self.by_status);
        state["repo"] = json!(self.sessions[index].repo().map(|r| &r.url));
        state["tabs"] = self.tab_rows(index);
        let log = self.sessions[index].take_log(now());
        let values = self.sessions[index].take_values();
        for message in [Some(state), log, values].into_iter().flatten() {
            if let Err(e) = host::post_view_message(VIEW, &message.to_string()) {
                host::log(openidea_plugin::LogLevel::Error, &format!("page: {e}"));
            }
        }
    }
}

impl GhActions {
    /// The tabs of a session's project, named without the owner where that is clear.
    fn tab_rows(&self, index: usize) -> Value {
        let at = self
            .projects
            .iter()
            .position(|p| p.sessions.contains(&index));
        let tabs = at.map(|at| self.tabs(at)).unwrap_or_default();
        let short = |repo: &Repo| {
            repo.name
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .to_lowercase()
        };
        let row = |repo: &Repo| {
            let clear = tabs.iter().filter(|(_, r)| short(r) == short(repo)).count() == 1;
            let title = if clear {
                repo.name.rsplit('/').next()
            } else {
                None
            };
            json!({"id": repo.url, "title": title.unwrap_or(&repo.name), "hint": repo.name})
        };
        tabs.iter().map(|(_, repo)| row(repo)).collect()
    }
}

impl Plugin for GhActions {
    fn run_command(
        &mut self,
        id: &str,
        ctx: &Invocation,
        _arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        match id {
            "show" => host::reveal_view(VIEW)?,
            "refresh" => self.refresh(ctx)?,
            "open-on-github" => {
                let (index, _) = self.session(ctx)?;
                let selected = self.sessions[index].selected();
                self.open_on_github(ctx, selected)?;
            }
            _ => return Err(Error::NotFound(id.into())),
        }
        Ok(None)
    }

    fn handle_events(&mut self, events: &[Event], ctx: &Invocation) {
        if events.iter().any(|e| matches!(e, Event::VcsChanged(_))) {
            self.vcs_changed(ctx);
        }
        for event in events {
            let Event::Timer(id) = event else { continue };
            let Some((kind, index)) = id.split_once(':') else {
                continue;
            };
            let known = index
                .parse()
                .ok()
                .filter(|&i: &usize| i < self.sessions.len());
            // The IDE drops an idle plugin but keeps its timers: draw again, which starts a new session.
            let (Some(index), Some(project)) = (known, ctx.project()) else {
                host::refresh_view(VIEW);
                continue;
            };
            match kind {
                "poll" => self.poll(index, &project),
                "refresh" => self.auto_refresh(index, &project),
                "again" => {
                    self.sessions[index].look_again();
                    self.pump(index, &project);
                }
                _ => {}
            }
        }
    }
}

impl Views for GhActions {
    fn render(
        &mut self,
        _view: &str,
        _viewport: Option<Viewport>,
        ctx: &Invocation,
    ) -> Result<View, Error> {
        if ctx.project().is_none() {
            return Ok(View::message("Open a project to see its workflow runs."));
        }
        let (index, project) = self.session(ctx)?;
        self.sessions[index].drawn = true;
        let url = self.sessions[index].repo().map(|r| r.url.clone());
        let shown = self
            .projects
            .iter_mut()
            .find(|p| p.sessions.contains(&index));
        if let Some(project) = shown.filter(|p| p.chosen.is_none()) {
            project.chosen = url;
        }
        if self.sessions[index].asleep {
            self.load(index, &project, false);
        }
        self.pump(index, &project);
        self.post(index);
        // The page is always the same, so drawing again doesn't load it again.
        let session = &self.sessions[index];
        let mut view = View::new(Body::Html(page::html(&session.root)))
            .button(Button::new("refresh", "Refresh").icon("refresh"))
            .button(
                Button::new("open-on-github", "Open Actions on GitHub")
                    .icon("web")
                    .enabled(session.repo().is_some()),
            );
        view.status = session.status();
        Ok(view)
    }

    fn handle(&mut self, _view: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
        if let Some(message) = event.tab_message() {
            return self.viewer_message(ctx, &message.key, &message.text);
        }
        if let Some(job) = event.tab_closed().and_then(|key| key.parse().ok()) {
            for session in &mut self.sessions {
                session.close(job);
            }
            return Ok(());
        }
        match event {
            ViewEvent::Button(id) if id == "refresh" => self.refresh(ctx),
            ViewEvent::Button(id) if id == "open-on-github" => self.open_on_github(ctx, None),
            ViewEvent::Message(text) => self.page_message(ctx, &text),
            _ => Ok(()),
        }
    }
}

/// The project's Git repositories: none when the IDE may not tell.
fn git_repositories(project: &Project, root: &str) -> Vec<RepositoryInfo> {
    let roots = project.vcs_roots().unwrap_or_default();
    roots
        .iter()
        .filter_map(|dir| git_repository(project, root, dir))
        .collect()
}

fn git_repository(project: &Project, root: &str, dir: &str) -> Option<RepositoryInfo> {
    // Only paths in the project can be asked about, and it may be a folder of a larger repository.
    project
        .vcs_repository_at(repos::inside(dir, root).unwrap_or("."))
        .ok()
        .flatten()
}

fn filter_key(repo: &Repo) -> String {
    format!("repo/{}/{}/filter", repo.host(), repo.name)
}

/// The last filter of a repository, or the one from the settings.
fn stored_filter(repo: &Repo, head: &Head) -> Filter {
    let stored = host::storage::get(&filter_key(repo)).ok().flatten();
    let filter = stored.and_then(|text| serde_json::from_str(&text).ok());
    filter
        .unwrap_or_else(|| Filter::initial(host::setting_string("defaultFilter").as_deref(), head))
}

/// Where the chosen repository of a project is stored.
fn chosen_key(root: &str) -> String {
    format!("project/{root}/repository")
}

fn now() -> Millis {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as Millis)
}

fn runs_shown() -> u32 {
    host::setting_number("runsShown").map_or(30, |n| n.clamp(1.0, 100.0) as u32)
}

/// Copies a job's log or a step of it, and tells its viewer.
fn copy(key: &str, step: Option<u32>, text: &str) {
    let failed = if text.len() > viewer::MAX_COPIED_BYTES {
        Some("This is too long to copy: save the log instead.".to_owned())
    } else {
        match host::copy_to_clipboard(text) {
            Ok(()) => None,
            Err(Error::Denied(_)) => Some(
                "This plugin needs permission to use the clipboard: allow it in Settings › Plugins."
                    .into(),
            ),
            Err(e) => Some(format!("Could not copy: {e}")),
        }
    };
    match failed {
        None => post_to_viewer(key, &json!({"type": "copied", "n": step})),
        Some(why) => host::notify(NotificationLevel::Warning, "GitHub Actions", &why),
    }
}

fn not_downloaded(download: &Download, why: &str, part: bool) {
    let mut text = format!(
        "Could not download {}: {}.",
        download.name,
        why.trim_end_matches('.')
    );
    if part {
        text += &part_of(download);
    }
    host::notify(NotificationLevel::Error, "GitHub Actions", &text);
}

/// The plugin may not delete what `gh` wrote.
fn part_of(download: &Download) -> String {
    format!(" A part of it may be in {}.", download.target())
}

fn post_to_viewer(key: &str, message: &Value) {
    if let Err(e) = host::post_tab_message(viewer::TAB, key, &message.to_string()) {
        host::log(openidea_plugin::LogLevel::Error, &format!("log {key}: {e}"));
    }
}

/// How often to look for something new, unless the user turned that off.
fn refresh_ms() -> Option<u32> {
    let seconds = host::setting_number("refreshSeconds").unwrap_or(30.0);
    (seconds > 0.0).then(|| (seconds.clamp(10.0, 3600.0) * 1000.0) as u32)
}

fn schedule_refresh(index: usize) {
    if let Some(ms) = refresh_ms() {
        schedule(&format!("refresh:{index}"), ms);
    }
}

fn schedule(id: &str, after_ms: u32) {
    if let Err(e) = host::schedule(id, after_ms) {
        host::log(
            openidea_plugin::LogLevel::Error,
            &format!("timer {id}: {e}"),
        );
    }
}

register_plugin!(GhActions, views);

#[cfg(test)]
mod tests;
