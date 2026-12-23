//! Drives the plugin as the IDE does (draw, click, timers) with a `gh` made of canned answers.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use openidea_plugin::details::Pane;
use openidea_plugin::host::Chunk;
use openidea_plugin::mock::MockHost;
use openidea_plugin::views::{Body, TreeItem};

use super::*;
use crate::gh::Proc;

type Answer = Result<String, String>;

/// Answers by a part of the arguments; what it has no answer for keeps running.
#[derive(Clone, Default)]
struct FakeGh {
    answers: Rc<RefCell<BTreeMap<&'static str, Answer>>>,
    calls: Rc<RefCell<Vec<String>>>,
}

impl FakeGh {
    fn set(&self, args: &'static str, answer: Answer) {
        self.answers.borrow_mut().insert(args, answer);
    }

    /// The calls since the last time.
    fn calls(&self) -> Vec<String> {
        std::mem::take(&mut self.calls.borrow_mut())
    }
}

struct FakeProc(Option<Answer>);

impl Proc for FakeProc {
    fn poll(&mut self) -> Result<Chunk, Error> {
        let (stdout, stderr, status) = match self.0.take() {
            Some(Ok(out)) => (out, String::new(), Some(0)),
            Some(Err(err)) => (String::new(), err, Some(1)),
            None => Default::default(),
        };
        Ok(Chunk {
            stdout,
            stderr,
            status,
        })
    }
}

impl Spawner for FakeGh {
    fn spawn(&self, args: &[String], _project: &Project) -> Result<Box<dyn Proc>, Error> {
        let args = args.join(" ");
        let answer = self
            .answers
            .borrow()
            .iter()
            .find(|(k, _)| args.contains(**k))
            .map(|(_, a)| a.clone());
        self.calls.borrow_mut().push(args);
        Ok(Box::new(FakeProc(answer)))
    }
}

fn run(id: u64, status: &str, conclusion: &str, updated: &str) -> String {
    let conclusion = if conclusion.is_empty() {
        "null".into()
    } else {
        format!("\"{conclusion}\"")
    };
    format!(
        r#"{{"id":{id},"name":"Unit tests","display_title":"Fix {id}","status":"{status}","conclusion":{conclusion},"event":"push","head_branch":"main","head_sha":"abc","run_number":{id},"run_attempt":1,"run_started_at":"2026-12-19T10:00:00Z","updated_at":"{updated}","html_url":"https://github.com/o/r/actions/runs/{id}","actor":"me"}}"#
    ) + "\n"
}

fn job(status: &str, conclusion: &str) -> String {
    let conclusion = if conclusion.is_empty() {
        "null".into()
    } else {
        format!("\"{conclusion}\"")
    };
    format!(
        r#"{{"id":7,"name":"test","status":"{status}","conclusion":{conclusion},"started_at":"2026-12-19T10:00:00Z","completed_at":"2026-12-19T10:00:09Z","html_url":"https://github.com/o/r/actions/runs/1/job/7","runner_name":"","labels":["ubuntu-latest"],"steps":[{{"number":1,"name":"Set up job","status":"completed","conclusion":"success","started_at":"2026-12-19T10:00:00Z","completed_at":"2026-12-19T10:00:02Z"}},{{"number":2,"name":"Run make","status":"completed","conclusion":{conclusion},"started_at":"2026-12-19T10:00:02Z","completed_at":"2026-12-19T10:00:09Z"}}]}}"#
    ) + "\n"
}

const LOG: &str = "2026-12-19T10:00:00.1000000Z hello\n\
    2026-12-19T10:00:03.0000000Z ##[group]Run make\n\
    2026-12-19T10:00:08.0000000Z ##[error]boom\n";

struct Ide {
    mock: MockHost,
    gh: FakeGh,
    plugin: GhActions,
}

impl Ide {
    /// With a repository whose run 1 failed and whose run 2 is in progress.
    fn new() -> Self {
        let gh = FakeGh::default();
        gh.set(
            "repo view",
            Ok(r#"{"nameWithOwner":"o/r","url":"https://github.com/o/r"}"#.into()),
        );
        let runs = run(2, "in_progress", "", "2026-12-19T10:05:00Z")
            + &run(1, "completed", "failure", "2026-12-19T10:01:00Z");
        gh.set("actions/runs?", Ok(runs));
        gh.set("runs/1/jobs", Ok(job("completed", "failure")));
        gh.set("jobs/7/logs", Ok(LOG.into()));
        let mock = MockHost::install().with_capabilities(&["project.read", "process:gh"]);
        let plugin = GhActions {
            spawner: Box::new(gh.clone()),
            sessions: Vec::new(),
        };
        Self { mock, gh, plugin }
    }

    fn draw(&mut self) -> View {
        self.plugin
            .render(VIEW, None, &self.mock.invocation())
            .unwrap()
    }

    fn tree(&mut self) -> Vec<TreeItem> {
        match self.draw().body {
            Body::Tree(items) => items,
            body => panic!("{body:?}"),
        }
    }

    fn message(&mut self) -> String {
        match self.draw().body {
            Body::Message(text) => text,
            body => panic!("{body:?}"),
        }
    }

    fn send(&mut self, event: ViewEvent) {
        self.plugin
            .handle(VIEW, event, &self.mock.invocation())
            .unwrap();
    }

    fn fire(&mut self, timer: &str) {
        let event = self
            .mock
            .fire_timer(timer)
            .unwrap_or_else(|| panic!("no timer {timer}"));
        self.plugin.handle_events(&[event], &self.mock.invocation());
    }

    /// Lets the requests under way finish.
    fn settle(&mut self) {
        for _ in 0..10 {
            if !self.mock.timers().contains_key("poll:0") {
                return;
            }
            self.fire("poll:0");
        }
    }

    fn loaded() -> Self {
        let mut ide = Self::new();
        ide.draw();
        ide.settle();
        ide.gh.calls();
        ide
    }

    fn pane(&mut self, key: &str, tab: &str) -> Pane {
        let tabs = self
            .plugin
            .detail(VIEW, key, &self.mock.invocation())
            .unwrap();
        tabs.into_iter()
            .find(|t| t.id == tab)
            .unwrap_or_else(|| panic!("no tab {tab}"))
            .body
    }
}

fn expand(key: &str) -> ViewEvent {
    ViewEvent::Expand(key.into())
}

#[test]
fn lists_runs() {
    let mut ide = Ide::new();
    assert_eq!(ide.message(), "Loading workflow runs…");
    ide.settle();
    let items = ide.tree();
    assert_eq!(
        items.iter().map(|i| i.key.as_str()).collect::<Vec<_>>(),
        ["run:2", "run:1"]
    );
    assert_eq!(
        (items[1].label.as_str(), items[1].icon.as_deref()),
        ("Fix 1", Some("test-failed"))
    );
    let detail = items[1].detail.as_deref().unwrap();
    assert!(
        detail.starts_with("Unit tests #1 · main · push · failed · 1m 0s · "),
        "{detail}"
    );
    assert_eq!(ide.draw().status.as_deref(), Some("o/r"));
    assert!(ide.mock.timers()["refresh:0"] == 30_000);
}

#[test]
fn expands_a_run_into_jobs_and_steps() {
    let mut ide = Ide::loaded();
    ide.send(expand("run:1"));
    assert_eq!(ide.tree()[2].label, "Loading jobs…");
    ide.settle();
    ide.send(expand("job:1:7"));
    let items = ide.tree();
    assert_eq!(
        items
            .iter()
            .map(|i| (i.key.as_str(), i.parent.as_deref()))
            .collect::<Vec<_>>(),
        [
            ("run:2", None),
            ("run:1", None),
            ("job:1:7", Some("run:1")),
            ("step:1:7:1", Some("job:1:7")),
            ("step:1:7:2", Some("job:1:7")),
        ]
    );
    ide.send(ViewEvent::Collapse("run:1".into()));
    assert_eq!(ide.tree().len(), 2);
    ide.gh.calls();
    ide.send(expand("run:1"));
    assert!(
        ide.gh.calls().is_empty(),
        "the jobs of a finished run don't change"
    );
}

#[test]
fn shows_logs_by_job_and_step() {
    let mut ide = Ide::loaded();
    ide.send(expand("run:1"));
    ide.settle();
    ide.send(ViewEvent::Select("job:1:7".into()));
    assert_eq!(
        ide.pane("job:1:7", "log"),
        Pane::Message("Loading the log…".into())
    );
    ide.settle();
    let step = Pane::Text("▾ Run make\nError: boom\n".into());
    assert_eq!(ide.pane("job:1:7", "failed"), step);
    assert_eq!(ide.pane("step:1:7:2", "log"), step);
    let Pane::Text(full) = ide.pane("job:1:7", "log") else {
        panic!()
    };
    assert!(
        full.starts_with("── Set up job (passed) ──\nhello\n"),
        "{full}"
    );
    let Pane::Text(info) = ide.pane("job:1:7", "info") else {
        panic!()
    };
    assert!(
        info.contains("Labels     ubuntu-latest\n") && !info.contains("Runner"),
        "{info}"
    );
    assert_eq!(
        ide.gh
            .calls()
            .iter()
            .filter(|c| c.contains("/logs"))
            .count(),
        1,
        "a log is read once"
    );
}

#[test]
fn an_unfinished_job_has_no_log_until_it_ends() {
    let mut ide = Ide::loaded();
    ide.gh.set("runs/2/jobs", Ok(job("in_progress", "")));
    ide.send(expand("run:2"));
    ide.settle();
    ide.send(ViewEvent::Select("job:2:7".into()));
    let Pane::Message(text) = ide.pane("job:2:7", "log") else {
        panic!()
    };
    assert!(text.contains("when the job finishes"), "{text}");
    assert!(!ide.gh.calls().iter().any(|c| c.contains("/logs")));

    ide.gh.set("runs/2/jobs", Ok(job("completed", "success")));
    ide.gh.set(
        "actions/runs?",
        Ok(run(2, "completed", "success", "2026-12-19T10:06:00Z")),
    );
    ide.fire("refresh:0");
    ide.settle();
    ide.pane("job:2:7", "log");
    ide.settle();
    assert!(matches!(ide.pane("job:2:7", "log"), Pane::Text(_)));
}

#[test]
fn refreshes_only_what_can_change_and_only_while_shown() {
    let mut ide = Ide::loaded();
    ide.send(expand("run:1"));
    ide.settle();
    ide.draw();
    ide.gh.calls();
    ide.fire("refresh:0");
    ide.settle();
    let calls = ide.gh.calls();
    assert!(
        calls.len() == 1 && calls[0].contains("actions/runs?per_page=30"),
        "{calls:?}"
    );

    // Not drawn since: hidden.
    ide.fire("refresh:0");
    assert!(ide.gh.calls().is_empty() && !ide.mock.timers().contains_key("refresh:0"));
    ide.draw();
    ide.settle();
    assert_eq!(ide.gh.calls().len(), 1, "shown again");
    assert!(ide.mock.timers().contains_key("refresh:0"));
}

#[test]
fn a_failed_refresh_keeps_the_runs() {
    let mut ide = Ide::loaded();
    ide.gh.set(
        "actions/runs?",
        Err("error connecting to api.github.com".into()),
    );
    ide.send(ViewEvent::Button("refresh".into()));
    ide.settle();
    let view = ide.draw();
    assert!(matches!(view.body, Body::Tree(_)));
    assert_eq!(
        view.status.unwrap(),
        "o/r: could not refresh. error connecting to api.github.com"
    );
    assert!(
        ide.mock.timers().contains_key("refresh:0"),
        "it tries again"
    );
}

#[test]
fn says_what_is_missing() {
    let mut ide = Ide::new();
    ide.gh.set("repo view", Err("no git remotes found".into()));
    ide.draw();
    ide.settle();
    assert_eq!(ide.message(), "This project has no git remote on GitHub.");

    ide.gh.set(
        "repo view",
        Ok(r#"{"nameWithOwner":"o/r","url":"https://github.com/o/r"}"#.into()),
    );
    ide.send(ViewEvent::Button("refresh".into()));
    ide.settle();
    assert_eq!(ide.tree().len(), 2);

    ide.mock.set_project_root(None);
    assert_eq!(ide.message(), "Open a project to see its workflow runs.");
}

#[test]
fn an_expired_log_is_explained_and_tried_again_by_hand() {
    let mut ide = Ide::loaded();
    ide.gh
        .set("jobs/7/logs", Err("gh: Not Found (HTTP 404)".into()));
    ide.send(expand("run:1"));
    ide.settle();
    ide.send(ViewEvent::Select("job:1:7".into()));
    ide.settle();
    let Pane::Message(text) = ide.pane("job:1:7", "log") else {
        panic!()
    };
    assert!(text.contains("expired"), "{text}");
    ide.gh.set("jobs/7/logs", Ok(LOG.into()));
    ide.send(ViewEvent::Button("refresh".into()));
    ide.pane("job:1:7", "log");
    ide.settle();
    assert!(matches!(ide.pane("job:1:7", "log"), Pane::Text(_)));
}

#[test]
fn opens_pages_on_github() {
    let mut ide = Ide::loaded();
    ide.send(expand("run:1"));
    ide.settle();
    let session = &ide.plugin.sessions[0];
    let url = |key| session.url(key).unwrap();
    assert_eq!(url(None), "https://github.com/o/r/actions");
    assert_eq!(url(Some("run:1")), "https://github.com/o/r/actions/runs/1");
    assert_eq!(
        url(Some("step:1:7:2")),
        "https://github.com/o/r/actions/runs/1/job/7#step:2:1"
    );
    assert_eq!(session.url(Some("note:run:1")), None);
}

/// Setting a timer again replaces it, so frequent drawing would put off reading the answers for ever.
#[test]
fn drawing_does_not_put_off_reading_the_answers() {
    let mut ide = Ide::new();
    ide.draw();
    host::cancel_schedule("poll:0");
    ide.draw();
    assert!(
        !ide.mock.timers().contains_key("poll:0"),
        "the timer was set again"
    );

    // A timer ends with the window that set it: one that is long overdue is set again.
    ide.plugin.sessions[0].poll_due = Some(now() - 60_000);
    ide.draw();
    assert!(ide.mock.timers().contains_key("poll:0"));
}

#[test]
fn a_timer_after_the_plugin_was_reclaimed_draws_again() {
    let mut ide = Ide::loaded();
    ide.plugin.sessions.clear();
    let before = ide.mock.refreshed_views().len();
    ide.fire("refresh:0");
    assert_eq!(ide.mock.refreshed_views().len(), before + 1);
}

/// The real `gh`, on the repository in `GHA_TEST_REPO_DIR`: `cargo test -- --ignored`.
#[test]
#[ignore = "needs gh, signed in, and the network"]
fn live() {
    struct Real(String);
    impl Spawner for Real {
        fn spawn(&self, args: &[String], _: &Project) -> Result<Box<dyn Proc>, Error> {
            let out = std::process::Command::new("gh")
                .args(args)
                .current_dir(&self.0)
                .output()
                .unwrap();
            let text = |b| String::from_utf8(b).unwrap();
            let answer = if out.status.success() {
                Ok(text(out.stdout))
            } else {
                Err(text(out.stderr))
            };
            Ok(Box::new(FakeProc(Some(answer))))
        }
    }
    let mut ide = Ide::new();
    let dir = std::env::var("GHA_TEST_REPO_DIR").expect("GHA_TEST_REPO_DIR");
    ide.plugin.spawner = Box::new(Real(dir));
    ide.draw();
    ide.settle();
    let runs = ide.tree();
    let done = runs
        .iter()
        .find(|r| r.icon.as_deref() == Some("test-passed"))
        .expect("a run that passed");
    ide.send(expand(&done.key));
    ide.settle();
    let job = ide
        .tree()
        .into_iter()
        .find(|i| i.key.starts_with("job:"))
        .expect("a job");
    ide.send(ViewEvent::Select(job.key.clone()));
    ide.settle();
    let Pane::Text(log) = ide.pane(&job.key, "log") else {
        panic!("no log")
    };
    println!(
        "{} runs; {} — {}\n{}",
        runs.len(),
        done.label,
        done.detail.as_deref().unwrap(),
        job.label
    );
    println!(
        "{}",
        log.lines()
            .filter(|l| l.starts_with("──"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    assert!(log.starts_with("── Set up job"));
}
