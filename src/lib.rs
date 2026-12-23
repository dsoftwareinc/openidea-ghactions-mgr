//! GitHub Actions Manager for OpenIDEA: a tool window with a repository's workflow runs, their jobs and logs.
//!
//! `session` holds what is known about a project's repository and draws it, `gh` runs the GitHub CLI in the
//! background, and this file connects both to the IDE's calls: views, commands and timers.

mod gh;
mod joblog;
mod model;
mod session;

use std::time::{SystemTime, UNIX_EPOCH};

use openidea_plugin::details::{Details, Tab};
use openidea_plugin::host::{self, Project};
use openidea_plugin::views::{View, ViewEvent, Viewport, Views};
use openidea_plugin::{Error, Event, Invocation, Plugin, register_plugin};

use gh::{HostSpawner, Running, Spawner, host_error};
use model::Millis;
use session::Session;

const VIEW: &str = "runs";
/// The shortest timer the IDE accepts.
const POLL_MS: u32 = 250;
const POLL_LOST_MS: Millis = 5_000;
/// The IDE lets a plugin keep 8 processes running.
const MAX_PROCESSES: usize = 6;

pub struct GhActions {
    spawner: Box<dyn Spawner>,
    /// One per project. A session's timers are named after its place here, so none is ever removed.
    sessions: Vec<Session>,
}

impl Default for GhActions {
    fn default() -> Self {
        Self {
            spawner: Box::new(HostSpawner),
            sessions: Vec::new(),
        }
    }
}

impl GhActions {
    /// The session of the window's project, started when it is new.
    fn session(&mut self, ctx: &Invocation) -> Result<(usize, Project), Error> {
        let project = ctx
            .project()
            .ok_or_else(|| Error::Invalid("Open a project first.".into()))?;
        let root = project.root()?;
        let index = self
            .sessions
            .iter()
            .position(|s| s.root == root)
            .unwrap_or_else(|| {
                self.sessions.push(Session::new(root, runs_shown()));
                self.sessions.len() - 1
            });
        Ok((index, project))
    }

    /// Starts the requests that are waiting, and a timer to read the answers.
    fn pump(&mut self, index: usize, project: &Project) {
        let mut running: usize = self.sessions.iter().map(|s| s.running.len()).sum();
        let mut failed = false;
        while running < MAX_PROCESSES
            && let Some(request) = self.sessions[index].queue.pop_front()
        {
            let session = &mut self.sessions[index];
            match self.spawner.spawn(&request.args(session.repo()), project) {
                Ok(proc) => {
                    session.running.push(Running::new(request, proc, now()));
                    running += 1;
                }
                Err(e) => {
                    failed = true;
                    if session.answer(request, Err(host_error(&e))) {
                        schedule_refresh(index);
                    }
                }
            }
        }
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

    /// Reads the answers that came in.
    fn poll(&mut self, index: usize, project: &Project) {
        let session = &mut self.sessions[index];
        session.poll_due = None;
        let mut answered = false;
        for mut running in std::mem::take(&mut session.running) {
            match running.poll(now()) {
                None => session.running.push(running),
                Some(answer) => {
                    answered = true;
                    if session.answer(running.request, answer) {
                        schedule_refresh(index);
                    }
                }
            }
        }
        self.pump(index, project);
        if answered {
            host::refresh_view(VIEW);
        }
    }

    /// Refreshes on a timer while the view is on screen. The IDE doesn't tell when it gets hidden, but it stops
    /// drawing it, so nothing drawn since the last refresh means nobody is looking.
    fn auto_refresh(&mut self, index: usize, project: &Project) {
        let session = &mut self.sessions[index];
        if std::mem::take(&mut session.drawn) {
            session.runs_shown = runs_shown();
            session.refresh(false);
            self.pump(index, project);
        } else {
            session.asleep = true;
        }
    }

    fn refresh(&mut self, ctx: &Invocation) -> Result<(), Error> {
        let (index, project) = self.session(ctx)?;
        self.sessions[index].runs_shown = runs_shown();
        self.sessions[index].refresh(true);
        self.pump(index, &project);
        host::refresh_view(VIEW);
        Ok(())
    }

    fn open_on_github(&mut self, ctx: &Invocation, key: Option<&str>) -> Result<(), Error> {
        let (index, _) = self.session(ctx)?;
        let url = self.sessions[index]
            .url(key)
            .ok_or_else(|| Error::NotFound("a page on GitHub".into()))?;
        host::open_url(&url)
    }
}

impl Plugin for GhActions {
    fn run_command(
        &mut self,
        id: &str,
        ctx: &Invocation,
        arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        match id {
            "show" => host::reveal_view(VIEW)?,
            "refresh" => self.refresh(ctx)?,
            "open-on-github" => self.open_on_github(ctx, arg)?,
            _ => return Err(Error::NotFound(id.into())),
        }
        Ok(None)
    }

    fn handle_events(&mut self, events: &[Event], ctx: &Invocation) {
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
        let session = &mut self.sessions[index];
        session.drawn = true;
        if std::mem::take(&mut session.asleep) {
            session.refresh(false);
        }
        self.pump(index, &project);
        Ok(self.sessions[index].view(now()))
    }

    fn handle(&mut self, _view: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
        let (index, project) = self.session(ctx)?;
        let session = &mut self.sessions[index];
        match event {
            ViewEvent::Button(id) if id == "refresh" => return self.refresh(ctx),
            ViewEvent::Button(id) if id == "open-on-github" => {
                return self.open_on_github(ctx, None);
            }
            ViewEvent::Expand(key) => session.expand(&key),
            ViewEvent::Collapse(key) => session.collapse(&key),
            // The IDE asks for the detail pane next, so there is nothing to draw again.
            ViewEvent::Select(key) => {
                session.select(&key);
                self.pump(index, &project);
                return Ok(());
            }
            _ => return Ok(()),
        }
        self.pump(index, &project);
        host::refresh_view(VIEW);
        Ok(())
    }
}

impl Details for GhActions {
    fn detail(&mut self, _view: &str, key: &str, ctx: &Invocation) -> Result<Vec<Tab>, Error> {
        let (index, project) = self.session(ctx)?;
        // Asked again after each refresh: a job that finished meanwhile has a log now.
        self.sessions[index].select(key);
        self.pump(index, &project);
        Ok(self.sessions[index].detail(key, now()))
    }
}

fn now() -> Millis {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as Millis)
}

fn runs_shown() -> u32 {
    host::setting_number("runsShown").map_or(30, |n| n.clamp(1.0, 100.0) as u32)
}

fn schedule_refresh(index: usize) {
    let seconds = host::setting_number("refreshSeconds").unwrap_or(30.0);
    if seconds > 0.0 {
        schedule(
            &format!("refresh:{index}"),
            (seconds.clamp(10.0, 3600.0) * 1000.0) as u32,
        );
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

register_plugin!(GhActions, views, details);

#[cfg(test)]
mod tests;
