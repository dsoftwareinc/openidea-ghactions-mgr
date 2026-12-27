//! Drives the plugin as the IDE and its page do (draw, messages, timers) with a `gh` made of canned answers.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use openidea_plugin::host::Chunk;
use openidea_plugin::mock::MockHost;
use serde_json::{Value, json};

use super::*;
use crate::gh::{Action, Proc};

type Answer = Result<String, String>;

/// Answers by a part of the arguments, the longest that fits; what it has no answer for keeps running.
#[derive(Clone, Default)]
struct FakeGh {
    answers: Rc<RefCell<BTreeMap<&'static str, Answer>>>,
    calls: Rc<RefCell<Vec<String>>>,
    /// Processes that were neither read to their end nor dropped.
    alive: Rc<Cell<usize>>,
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

struct FakeProc(Option<Answer>, Rc<Cell<usize>>);

impl FakeProc {
    fn new(answer: Option<Answer>, alive: &Rc<Cell<usize>>) -> Self {
        alive.set(alive.get() + 1);
        Self(answer, alive.clone())
    }
}

/// The IDE ends a process when its handle is dropped.
impl Drop for FakeProc {
    fn drop(&mut self) {
        self.1.set(self.1.get() - 1);
    }
}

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
    fn spawn(
        &self,
        args: &[String],
        stdin: Option<&str>,
        clone: Option<&str>,
        _: &Project,
    ) -> Result<Box<dyn Proc>, Error> {
        let clone = clone.map(|dir| format!("in {dir}: ")).unwrap_or_default();
        let stdin = stdin.map(|text| format!(" < {text}")).unwrap_or_default();
        let args = clone + &args.join(" ") + &stdin;
        let answer = self
            .answers
            .borrow()
            .iter()
            .filter(|(k, _)| args.contains(**k))
            .max_by_key(|(k, _)| k.len())
            .map(|(_, a)| a.clone());
        self.calls.borrow_mut().push(args);
        Ok(Box::new(FakeProc::new(answer, &self.alive)))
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
        Self::with(&["project.read", "process:gh"])
    }

    fn with(capabilities: &[&str]) -> Self {
        let gh = FakeGh::default();
        gh.set(
            "repo view",
            Ok(r#"{"nameWithOwner":"o/r","url":"https://github.com/o/r"}"#.into()),
        );
        let runs = run(2, "in_progress", "", "2026-12-19T10:05:00Z")
            + &run(1, "completed", "failure", "2026-12-19T10:01:00Z");
        gh.set("actions/runs?", Ok(runs));
        gh.set("runs/1/jobs", Ok(job("completed", "failure")));
        gh.set("/artifacts", Ok(ARTIFACTS.into()));
        gh.set("jobs/7/logs", Ok(LOG.into()));
        gh.set("check-runs/7/annotations", Ok(ANNOTATIONS.into()));
        let mock = MockHost::install().with_capabilities(capabilities);
        let plugin = GhActions {
            spawner: Box::new(gh.clone()),
            projects: Vec::new(),
            sessions: Vec::new(),
            by_status: false,
        };
        Self { mock, gh, plugin }
    }

    fn draw(&mut self) -> View {
        self.plugin
            .render(VIEW, None, &self.mock.invocation())
            .unwrap()
    }

    /// The last message of a type that the page got.
    fn last(&self, kind: &str) -> Option<Value> {
        let messages = self.mock.view_messages();
        messages
            .iter()
            .rev()
            .map(|(_, text)| serde_json::from_str::<Value>(text).unwrap())
            .find(|m| m["type"] == kind)
    }

    /// What the page shows after drawing.
    fn state(&mut self) -> Value {
        self.draw();
        self.last("state").unwrap()
    }

    fn log(&mut self) -> Option<Value> {
        self.draw();
        self.last("log")
    }

    fn logs_sent(&self) -> usize {
        let messages = self.mock.view_messages();
        messages
            .iter()
            .filter(|(_, m)| m.contains(r#""type":"log""#))
            .count()
    }

    fn handle(&mut self, event: ViewEvent) {
        self.plugin
            .handle(VIEW, event, &self.mock.invocation())
            .unwrap();
    }

    /// The user does something in the page.
    fn send(&mut self, message: Value) {
        self.handle(ViewEvent::Message(message.to_string()));
    }

    fn select(&mut self, run: u64, job: Option<u64>) {
        self.send(json!({"op": "run", "id": run}));
        self.settle();
        if let Some(job) = job {
            self.send(json!({"op": "job", "id": job}));
            self.settle();
        }
    }

    fn refresh(&mut self) {
        self.handle(ViewEvent::Button("refresh".into()));
        self.settle();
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
            let timers = self.mock.timers();
            let polls: Vec<_> = timers.keys().filter(|t| t.starts_with("poll:")).collect();
            if polls.is_empty() {
                return;
            }
            for timer in polls {
                self.fire(timer);
            }
        }
    }

    /// The user changes something on GitHub.
    fn act(&mut self, action: Action) {
        let (index, project) = self.plugin.session(&self.mock.invocation()).unwrap();
        self.plugin.act(index, &project, action);
    }

    /// The notifications so far.
    fn said(&self) -> Vec<(NotificationLevel, String)> {
        let all = self.mock.notifications();
        all.into_iter().map(|n| (n.level, n.body)).collect()
    }

    fn loaded() -> Self {
        let mut ide = Self::new();
        ide.draw();
        ide.settle();
        ide.gh.calls();
        ide
    }
}

/// The log viewer of job 7.
impl Ide {
    fn viewer(&mut self, mut message: Value) {
        message["repo"] = "https://github.com/o/r".into();
        let event = ViewEvent::from_tab_message("7", message.to_string());
        self.plugin
            .handle(viewer::TAB, event, &self.mock.invocation())
            .unwrap();
    }

    /// The last message of a type that its page got.
    fn viewed(&self, kind: &str) -> Option<Value> {
        let messages = self.mock.tab_messages();
        messages
            .iter()
            .rev()
            .filter(|(tab, key, _)| tab == viewer::TAB && key == "7")
            .map(|(_, _, text)| serde_json::from_str::<Value>(text).unwrap())
            .find(|m| m["type"] == kind)
    }

    /// Forgets everything, as when the IDE dropped the idle plugin.
    fn drop_plugin(&mut self) {
        self.plugin.projects.clear();
        self.plugin.sessions.clear();
    }
}

const ARTIFACTS: &str = r#"{"id":55,"name":"app-linux","size_in_bytes":2500000,"expired":false,"expires_at":null}
{"id":56,"name":"old","size_in_bytes":10,"expired":true,"expires_at":"2026-12-01T00:00:00Z"}
"#;
const ANNOTATIONS: &str = r#"{"annotation_level":"warning","title":null,"message":"Node 20 is deprecated","path":".github","start_line":1}
{"annotation_level":"failure","title":"F821","message":"Undefined name 'foo'","path":"src/app.py","start_line":42}
"#;

#[test]
fn lists_runs() {
    let mut ide = Ide::new();
    assert_eq!(ide.state()["message"], "Loading workflow runs…");
    ide.settle();
    let state = ide.state();
    assert_eq!(state["message"], Value::Null);
    assert_eq!(state["runs"][0]["key"], "run:2");
    assert_eq!(state["runs"][0]["icon"], "in-progress");
    let failed = &state["runs"][1];
    assert_eq!(
        (&failed["title"], &failed["icon"]),
        (&json!("Fix 1"), &json!("x"))
    );
    assert_eq!(
        (&failed["number"], &failed["workflow"], &failed["branch"]),
        (&json!(1), &json!("Unit tests"), &json!("main"))
    );
    let detail = failed["detail"].as_str().unwrap();
    assert!(
        detail.starts_with("Unit tests #1 · main · push · failed · 1m 0s · "),
        "{detail}"
    );
    assert_eq!(state["run"], Value::Null);
    assert_eq!(ide.draw().status.as_deref(), Some("o/r"));
    assert_eq!(ide.mock.timers()["refresh:0"], 30_000);
}

#[test]
fn a_run_shows_its_jobs_and_artifacts() {
    let mut ide = Ide::loaded();
    ide.send(json!({"op": "run", "id": 1}));
    assert_eq!(ide.state()["run"]["jobs"], json!({"message": "Loading…"}));
    ide.settle();
    let run = ide.state()["run"].take();
    assert_eq!(run["title"], "Fix 1");
    let jobs = run["jobs"]["items"].as_array().unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(
        (&jobs[0]["title"], &jobs[0]["icon"]),
        (&json!("test"), &json!("x"))
    );
    assert_eq!(jobs[0]["detail"], "failed · 9s");
    let artifacts = &run["artifacts"]["items"];
    assert_eq!(artifacts[0]["title"], "app-linux");
    assert_eq!(artifacts[0]["detail"], "2.5 MB");
    assert_eq!(artifacts[1]["detail"], "10 B · expired");
    assert!(
        run["info"]
            .as_array()
            .unwrap()
            .contains(&json!(["Actor", "me"])),
        "{run}"
    );

    ide.gh.calls();
    ide.select(2, None);
    ide.gh.calls();
    ide.select(1, None);
    assert!(
        ide.gh.calls().is_empty(),
        "what a finished run has doesn't change"
    );
}

#[test]
fn a_job_shows_its_log_and_annotations() {
    let mut ide = Ide::loaded();
    ide.select(1, None);
    ide.send(json!({"op": "job", "id": 7}));
    assert_eq!(ide.state()["job"]["log"], "Loading the log…");
    ide.settle();
    let job = ide.state()["job"].take();
    assert_eq!(job["log"], Value::Null);
    assert_eq!(
        job["annotations"]["items"],
        json!([
            {"index": 0, "icon": "error", "title": "F821", "text": "Undefined name 'foo'", "location": "src/app.py:42"},
            {"index": 1, "icon": "warning", "title": null, "text": "Node 20 is deprecated", "location": null},
        ]),
        "failures come first"
    );
    let info = job["info"].as_array().unwrap();
    assert!(info.contains(&json!(["Labels", "ubuntu-latest"])));
    assert!(!info.iter().any(|row| row[0] == "Runner"), "{info:?}");

    let log = ide.log().unwrap();
    assert_eq!(log["job"], 7);
    assert_eq!(log["steps"][0]["text"], "hello\n");
    assert_eq!(log["steps"][1]["text"], "▾ Run make\nError: boom\n");
    assert_eq!(log["steps"][1]["failed"], true);
    assert_eq!(ide.logs_sent(), 1, "drawing doesn't send the log again");
    ide.send(json!({"op": "ready"}));
    ide.draw();
    assert_eq!(ide.logs_sent(), 2, "a page that was loaded again needs it");
    let calls = ide.gh.calls();
    assert_eq!(calls.iter().filter(|c| c.contains("/logs")).count(), 1);

    ide.send(json!({"op": "annotation", "index": 0}));
    ide.send(json!({"op": "annotation", "index": 1}));
    ide.send(json!({"op": "annotation", "index": 9}));
    assert_eq!(
        ide.mock.opened_locations(),
        [("src/app.py".to_owned(), 41, 0)]
    );
}

#[test]
fn an_unfinished_job_has_no_log_until_it_ends() {
    let mut ide = Ide::loaded();
    ide.gh.set("runs/2/jobs", Ok(job("in_progress", "")));
    ide.select(2, Some(7));
    let job_shown = ide.state()["job"].take();
    let text = job_shown["log"].as_str().unwrap();
    assert!(text.contains("when the job finishes"), "{text}");
    assert_eq!(job_shown["steps"][1]["title"], "Run make");
    let calls = ide.gh.calls();
    assert!(
        !calls
            .iter()
            .any(|c| c.contains("/logs") || c.contains("annotations"))
    );

    ide.gh.set("runs/2/jobs", Ok(job("completed", "success")));
    ide.gh.set(
        "actions/runs?",
        Ok(run(2, "completed", "success", "2026-12-19T10:06:00Z")),
    );
    ide.fire("refresh:0");
    ide.settle();
    assert_eq!(ide.log().unwrap()["job"], 7, "it comes by itself");
    assert!(ide.state()["job"]["annotations"]["items"].is_array());
}

#[test]
fn refreshes_only_what_can_change_and_only_while_shown() {
    let mut ide = Ide::loaded();
    ide.select(1, Some(7));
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
    ide.refresh();
    assert_eq!(ide.state()["runs"].as_array().unwrap().len(), 2);
    assert_eq!(
        ide.draw().status.unwrap(),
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
    assert_eq!(
        ide.state()["message"],
        "This project has no git remote on GitHub."
    );

    ide.gh.set(
        "repo view",
        Ok(r#"{"nameWithOwner":"o/r","url":"https://github.com/o/r"}"#.into()),
    );
    ide.refresh();
    assert_eq!(ide.state()["runs"].as_array().unwrap().len(), 2);

    ide.mock.set_project_root(None);
    assert_eq!(
        ide.draw().body,
        Body::Message("Open a project to see its workflow runs.".into())
    );
}

#[test]
fn what_failed_to_load_is_explained_and_tried_again_by_hand() {
    let mut ide = Ide::loaded();
    let missing = || Err("gh: Not Found (HTTP 404)".to_owned());
    ide.gh.set("jobs/7/logs", missing());
    ide.gh.set("check-runs/7/annotations", missing());
    ide.gh.set("/artifacts", missing());
    ide.select(1, Some(7));
    let state = ide.state();
    let text = state["job"]["log"].as_str().unwrap();
    assert!(text.contains("expired"), "{text}");
    assert_eq!(
        state["job"]["annotations"]["message"],
        "gh: Not Found (HTTP 404)"
    );
    assert_eq!(
        state["run"]["artifacts"]["message"],
        "gh: Not Found (HTTP 404)"
    );
    ide.gh.set("jobs/7/logs", Ok(LOG.into()));
    ide.gh.set("check-runs/7/annotations", Ok(String::new()));
    ide.gh.set("/artifacts", Ok(String::new()));
    ide.refresh();
    let state = ide.state();
    assert_eq!(state["job"]["log"], Value::Null);
    assert_eq!(state["job"]["annotations"]["items"], json!([]));
    assert_eq!(state["run"]["artifacts"]["items"], json!([]));
    assert!(ide.log().is_some());
}

/// `gh` before 2.97.0 doesn't know the flag that later ones need to print a log with colors.
#[test]
fn an_older_gh_is_asked_for_the_log_without_the_flag() {
    let mut ide = Ide::loaded();
    ide.gh.set(
        "jobs/7/logs --allow-escape-sequences",
        Err("unknown flag: --allow-escape-sequences\n\nUsage:  gh api <endpoint> [flags]".into()),
    );
    ide.select(1, Some(7));
    let calls = ide.gh.calls();
    let logs: Vec<_> = calls.iter().filter(|c| c.contains("/logs")).collect();
    let plain = "api --hostname github.com repos/o/r/actions/jobs/7/logs";
    assert_eq!(logs, [&format!("{plain} --allow-escape-sequences"), plain]);
    assert_eq!(ide.state()["job"]["log"], Value::Null);
    assert!(ide.log().is_some());
}

/// Running a job again gives it another id.
#[test]
fn a_job_that_is_gone_is_no_longer_selected() {
    let mut ide = Ide::loaded();
    ide.gh.set("runs/2/jobs", Ok(job("in_progress", "")));
    ide.select(2, Some(7));
    let again = job("in_progress", "").replace("\"id\":7", "\"id\":8");
    ide.gh.set("runs/2/jobs", Ok(again));
    ide.refresh();
    let state = ide.state();
    assert_eq!(state["run"]["jobs"]["items"][0]["id"], 8);
    assert_eq!(state["job"], Value::Null);
}

/// Jobs 11 and 12 in the group `ci: build`, 13 in `ci: build / deploy`, and 14 in none.
fn grouped_jobs() -> String {
    let named = |id: u32, name: &str, conclusion: &str| {
        job("completed", conclusion)
            .replace("\"id\":7", &format!("\"id\":{id}"))
            .replace("\"name\":\"test\"", &format!("\"name\":\"{name}\""))
    };
    named(11, "ci: build / unit", "failure")
        + &named(12, "ci: build / lint", "success")
        + &named(13, "ci: build / deploy / eu", "success")
        + &named(14, "docs", "success")
}

/// The jobs and groups that the page lists. A group that is open ends in `-`, a folded one in `+`.
fn listed(state: &Value) -> Vec<String> {
    let items = state["run"]["jobs"]["items"].as_array().unwrap();
    items
        .iter()
        .filter(|i| i["hidden"] == false)
        .map(|i| {
            let sign = match i["open"].as_bool() {
                Some(true) => " -",
                Some(false) => " +",
                None => "",
            };
            i["key"].as_str().unwrap().to_owned() + sign
        })
        .collect()
}

#[test]
fn groups_of_jobs_stay_as_the_user_left_them() {
    let mut ide = Ide::loaded();
    ide.gh.set("runs/1/jobs", Ok(grouped_jobs()));
    ide.select(1, None);
    let state = ide.state();
    assert_eq!(
        listed(&state),
        [
            "group:1:ci: build -",
            "group:1:ci: build / deploy +",
            "job:1:12",
            "job:1:11",
            "job:1:14",
        ],
        "only what failed is open"
    );
    let group = &state["run"]["jobs"]["items"][0];
    assert_eq!(
        (&group["icon"], &group["detail"]),
        (&json!("x"), &json!("1 of 3 failed"))
    );

    ide.send(json!({"op": "fold", "key": "group:1:ci: build / deploy", "open": true}));
    ide.send(json!({"op": "fold", "key": "group:1:ci: build", "open": false}));
    ide.refresh();
    assert_eq!(listed(&ide.state()), ["group:1:ci: build +", "job:1:14"]);

    // Selecting a job shows where it is.
    ide.select(1, Some(12));
    let state = ide.state();
    assert_eq!(listed(&state).len(), 6);
    assert_eq!(state["job"]["title"], "ci: build / lint", "the full name");
    assert_eq!(state["run"]["jobs"]["items"][3]["title"], "lint");
}

#[test]
fn a_group_shows_its_jobs() {
    let mut ide = Ide::loaded();
    ide.gh.set("runs/1/jobs", Ok(grouped_jobs()));
    ide.select(1, Some(12));
    ide.send(json!({"op": "group", "key": "group:1:ci: build"}));
    let state = ide.state();
    assert_eq!(state["job"], Value::Null);
    let jobs = state["group"]["jobs"].as_array().unwrap();
    let titles: Vec<_> = jobs.iter().map(|j| &j["title"]).collect();
    assert_eq!(titles, ["deploy / eu", "lint", "unit"]);
    assert_eq!(jobs[2]["detail"], "failed · 9s");
    ide.plugin
        .run_command("open-on-github", &ide.mock.invocation(), None)
        .unwrap();
    ide.send(json!({"op": "open", "key": "group:1:ci: build"}));
    let run = "https://github.com/o/r/actions/runs/1";
    assert_eq!(ide.mock.opened_urls(), [run, run], "it has no page");

    ide.refresh();
    assert!(ide.state()["group"].is_object(), "a refresh keeps it");
    ide.select(1, Some(14));
    assert_eq!(ide.state()["group"], Value::Null);
}

#[test]
fn jobs_are_sorted_by_status_on_request() {
    let mut ide = Ide::loaded();
    ide.gh.set("runs/1/jobs", Ok(grouped_jobs()));
    ide.select(1, None);
    ide.send(json!({"op": "sort", "by_status": true}));
    let state = ide.state();
    assert_eq!(state["run"]["byStatus"], true);
    assert_eq!(listed(&state)[1], "job:1:11", "the failed one is first");
    ide.send(json!({"op": "sort", "by_status": false}));
    assert_eq!(listed(&ide.state())[2], "job:1:12");
}

#[test]
fn a_log_viewer_shows_a_job() {
    let mut ide = Ide::loaded();
    ide.select(1, None);
    ide.send(json!({"op": "view", "key": "step:1:7:2"}));
    let tabs = ide.mock.web_tabs();
    let tab = &tabs[&("log".to_owned(), "7".to_owned())];
    assert_eq!(
        (tab.title.as_str(), tab.badge),
        ("test", Some(openidea_plugin::views::TabBadge::Danger))
    );
    let params: Value = serde_json::from_str(tab.params.as_ref().unwrap()).unwrap();
    assert_eq!(
        (&params["repo"], &params["step"]),
        (&json!("https://github.com/o/r"), &json!(2))
    );

    let job = ide.viewed("job").unwrap();
    assert_eq!(
        (&job["message"], &job["loading"]),
        (&json!("Loading the log…"), &json!(true))
    );
    ide.settle();
    let job = ide.viewed("job").unwrap();
    assert_eq!(
        (&job["message"], &job["loaded"], &job["refresh"]),
        (&Value::Null, &json!(true), &json!(30_000))
    );
    assert_eq!(job["preferences"], json!({"wrap": true, "times": false}));
    assert_eq!(
        (&job["steps"][0]["errors"], &job["steps"][1]["errors"]),
        (&json!(0), &json!(1))
    );

    ide.viewer(json!({"op": "step", "n": 2, "from": 0}));
    let step = ide.viewed("step").unwrap();
    assert_eq!(
        (&step["n"], &step["from"], &step["next"]),
        (&json!(2), &json!(0), &Value::Null)
    );
    assert_eq!(step["lines"][1][2], "##[error]boom");
    ide.viewer(json!({"op": "raw", "from": 0}));
    assert_eq!(
        ide.viewed("raw").unwrap()["text"],
        LOG,
        "unchanged, with its times"
    );
    let logs = ide
        .gh
        .calls()
        .iter()
        .filter(|c| c.contains("/logs"))
        .count();
    assert_eq!(logs, 1, "it is read once for all of this");
}

#[test]
fn the_log_viewer_opens_only_pages_of_the_web() {
    let mut ide = Ide::loaded();
    ide.select(1, None);
    ide.send(json!({"op": "view", "key": "job:1:7"}));
    for url in [
        "https://example.com/a",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "HTTPS:x",
    ] {
        ide.viewer(json!({"op": "url", "url": url}));
    }
    ide.viewer(json!({"op": "open", "n": 2}));
    ide.viewer(json!({"op": "open", "n": null}));
    let job = "https://github.com/o/r/actions/runs/1/job/7";
    assert_eq!(
        ide.mock.opened_urls(),
        ["https://example.com/a", &format!("{job}#step:2:1"), job]
    );
}

#[test]
fn copying_a_log_needs_the_permission() {
    let copy = json!({"op": "copy", "n": 2});
    let mut ide = Ide::loaded();
    ide.select(1, Some(7));
    ide.viewer(copy.clone());
    assert!(ide.said()[0].1.contains("Settings › Plugins"));
    assert!(ide.viewed("copied").is_none());

    let mut ide = Ide::with(&["project.read", "process:gh", "clipboard", "storage"]);
    ide.draw();
    ide.settle();
    ide.select(1, Some(7));
    ide.viewer(copy);
    assert_eq!(ide.mock.clipboard().unwrap(), "Run make\n##[error]boom\n");
    assert_eq!(ide.viewed("copied").unwrap()["n"], 2);
    ide.viewer(json!({"op": "copy", "n": null}));
    assert_eq!(
        ide.mock.clipboard().unwrap(),
        "hello\nRun make\n##[error]boom\n"
    );

    ide.viewer(json!({"op": "preferences", "wrap": false, "times": true}));
    ide.viewer(json!({"op": "ready"}));
    assert_eq!(
        ide.viewed("job").unwrap()["preferences"],
        json!({"wrap": false, "times": true})
    );
}

/// A tab outlives the plugin, and the listed runs.
#[test]
fn a_log_viewer_goes_on_after_the_plugin_was_dropped() {
    let mut ide = Ide::loaded();
    ide.select(1, None);
    ide.send(json!({"op": "view", "key": "job:1:7"}));
    ide.settle();
    ide.gh.set(
        "actions/runs?",
        Ok(run(2, "in_progress", "", "2026-12-19T10:05:00Z")),
    );
    ide.gh
        .set("actions/jobs/7 --jq", Ok(job("completed", "failure")));
    ide.drop_plugin();
    ide.gh.calls();

    // The first one comes before `gh` said which repository this is.
    let ready = json!({"op": "ready"});
    ide.viewer(ready.clone());
    ide.settle();
    ide.viewer(ready);
    ide.settle();
    let state = ide.viewed("job").unwrap();
    assert_eq!(
        (&state["title"], &state["loaded"]),
        (&json!("test"), &json!(true))
    );

    // Its log is dropped to make room for others: asking for a step loads it again.
    ide.plugin.sessions[0].forget_logs();
    let messages = ide.mock.tab_messages().len();
    let step = json!({"op": "step", "n": 1, "from": 0});
    ide.viewer(step.clone());
    ide.settle();
    let told = &ide.mock.tab_messages()[messages..];
    assert!(told.iter().all(|(_, _, m)| !m.contains(r#""type":"step""#)));
    assert_eq!(ide.viewed("job").unwrap()["loaded"], true);
    ide.viewer(step);
    assert_eq!(ide.viewed("step").unwrap()["lines"][0][2], "hello");
}

#[test]
fn a_log_viewer_waits_for_the_job_to_finish() {
    let mut ide = Ide::loaded();
    ide.gh.set("runs/2/jobs", Ok(job("in_progress", "")));
    ide.gh
        .set("actions/jobs/7 --jq", Ok(job("in_progress", "")));
    ide.select(2, None);
    ide.send(json!({"op": "view", "key": "job:2:7"}));
    let state = ide.viewed("job").unwrap();
    assert!(
        state["message"]
            .as_str()
            .unwrap()
            .contains("when the job finishes")
    );
    assert_eq!(
        (&state["loading"], &state["completed"]),
        (&json!(false), &json!(false))
    );
    assert_eq!(state["steps"][1]["title"], "Run make");
    ide.viewer(json!({"op": "look"}));
    ide.settle();
    assert!(!ide.gh.calls().iter().any(|c| c.contains("/logs")));

    ide.gh
        .set("actions/jobs/7 --jq", Ok(job("completed", "success")));
    ide.viewer(json!({"op": "look"}));
    ide.settle();
    assert_eq!(ide.viewed("job").unwrap()["loaded"], true);
    let tabs = ide.mock.web_tabs();
    let tab = tabs.values().next().unwrap();
    assert_eq!(tab.badge, Some(openidea_plugin::views::TabBadge::Success));
    ide.gh.calls();
    ide.viewer(json!({"op": "look"}));
    assert!(ide.gh.calls().is_empty(), "a finished job doesn't change");
}

#[test]
fn a_log_viewer_says_why_there_is_no_log_and_tries_again() {
    let mut ide = Ide::loaded();
    ide.gh.set("jobs/7/logs", Err("gh: Gone (HTTP 410)".into()));
    ide.select(1, None);
    ide.send(json!({"op": "view", "key": "job:1:7"}));
    ide.settle();
    let state = ide.viewed("job").unwrap();
    assert!(state["message"].as_str().unwrap().contains("expired"));
    assert_eq!(
        (&state["failed"], &state["loaded"]),
        (&json!(true), &json!(false))
    );
    ide.gh.set("jobs/7/logs", Ok(LOG.into()));
    ide.viewer(json!({"op": "again"}));
    ide.settle();
    assert_eq!(ide.viewed("job").unwrap()["loaded"], true);

    let closed = ViewEvent::from_tab_closed("7");
    ide.plugin
        .handle(viewer::TAB, closed, &ide.mock.invocation())
        .unwrap();
    let messages = ide.mock.tab_messages().len();
    ide.refresh();
    assert_eq!(ide.mock.tab_messages().len(), messages);
}

#[test]
fn opens_pages_on_github() {
    let mut ide = Ide::loaded();
    let command = |ide: &mut Ide| {
        ide.plugin
            .run_command("open-on-github", &ide.mock.invocation(), None)
            .unwrap()
    };
    command(&mut ide);
    ide.select(1, None);
    command(&mut ide);
    ide.select(1, Some(7));
    command(&mut ide);
    for key in ["step:1:7:2", "artifact:1:55"] {
        ide.send(json!({"op": "open", "key": key}));
    }
    ide.handle(ViewEvent::Button("open-on-github".into()));
    assert_eq!(
        ide.mock.opened_urls(),
        [
            "https://github.com/o/r/actions",
            "https://github.com/o/r/actions/runs/1",
            "https://github.com/o/r/actions/runs/1/job/7",
            "https://github.com/o/r/actions/runs/1/job/7#step:2:1",
            "https://github.com/o/r/actions/runs/1/artifacts/55",
            "https://github.com/o/r/actions",
        ]
    );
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
    ide.plugin.projects.clear();
    ide.plugin.sessions.clear();
    let before = ide.mock.refreshed_views().len();
    ide.fire("refresh:0");
    assert_eq!(ide.mock.refreshed_views().len(), before + 1);
}

const ALL: [&str; 5] = [
    "project.read",
    "process:gh",
    "vcs.read",
    "storage",
    "events",
];

/// A clone in the project's folder `/p`, on `main`.
fn clone(dir: &str, remotes: &[&str]) -> RepositoryInfo {
    RepositoryInfo {
        root: dir.into(),
        branch: Some("main".into()),
        remotes: remotes
            .iter()
            .map(|url| ("origin".into(), url.to_string()))
            .collect(),
        ..RepositoryInfo::default()
    }
}

impl Ide {
    fn with_clones(clones: &[(&str, &[&str])]) -> Self {
        let mut ide = Self::with(&ALL);
        ide.mock.set_project_root(Some("/p"));
        ide.set_clones(clones);
        ide.draw();
        ide.settle();
        ide
    }

    fn set_clones(&mut self, clones: &[(&str, &[&str])]) {
        let clones = clones.iter().map(|(dir, remotes)| clone(dir, remotes));
        self.mock.set_vcs_repositories(clones.collect());
    }

    fn vcs_changed(&mut self) {
        let event = Event::VcsChanged("/p".into());
        self.plugin.handle_events(&[event], &self.mock.invocation());
        self.settle();
    }

    fn tabs(&mut self) -> Vec<String> {
        let state = self.state();
        let tabs = state["tabs"].as_array().unwrap();
        tabs.iter()
            .map(|t| t["title"].as_str().unwrap().to_owned())
            .collect()
    }
}

const WEB: (&str, &[&str]) = ("/p/web", &["git@github.com:o/web.git"]);
const API: (&str, &[&str]) = ("/p/api", &["https://github.com/o/api"]);

#[test]
fn every_repository_has_a_tab() {
    let mut ide = Ide::with_clones(&[WEB, API]);
    assert_eq!(ide.tabs(), ["api", "web"]);
    let state = ide.state();
    assert_eq!(state["repo"], "https://github.com/o/api");
    assert_eq!(state["runs"].as_array().unwrap().len(), 2);
    let calls = ide.gh.calls();
    assert_eq!(
        calls.len(),
        1,
        "only the one on screen is asked for: {calls:?}"
    );
    assert!(calls[0].contains("repos/o/api/actions/runs"), "{calls:?}");

    ide.select(1, Some(7));
    ide.gh.calls();
    ide.send(json!({"op": "repo", "id": "https://github.com/o/web"}));
    ide.draw();
    ide.settle();
    let state = ide.state();
    assert_eq!(
        (&state["repo"], &state["run"]),
        (&json!("https://github.com/o/web"), &Value::Null)
    );
    let calls = ide.gh.calls();
    assert!(
        calls.len() == 1 && calls[0].contains("repos/o/web/actions/runs"),
        "{calls:?}"
    );

    // The one that isn't on screen is left alone.
    ide.fire("refresh:0");
    ide.settle();
    assert!(ide.gh.calls().is_empty());

    let logs = ide.logs_sent();
    ide.send(json!({"op": "repo", "id": "https://github.com/o/api"}));
    ide.draw();
    ide.settle();
    assert_eq!(
        ide.state()["job"]["id"],
        7,
        "what was selected there still is"
    );
    assert_eq!(ide.logs_sent(), logs + 1);
    assert_eq!(
        ide.gh.calls().len(),
        1,
        "refreshed, without loading the rest again"
    );
}

#[test]
fn the_chosen_repository_is_remembered() {
    let mut ide = Ide::with_clones(&[WEB, API]);
    ide.send(json!({"op": "repo", "id": "https://github.com/o/web"}));
    ide.plugin.projects.clear();
    ide.plugin.sessions.clear();
    assert_eq!(ide.state()["repo"], "https://github.com/o/web");

    // It is gone.
    ide.set_clones(&[API]);
    ide.vcs_changed();
    assert_eq!(ide.state()["repo"], "https://github.com/o/api");
    assert_eq!(ide.tabs(), ["api"]);
}

#[test]
fn a_new_clone_gets_a_tab_and_equal_names_their_owner() {
    let mut ide = Ide::with_clones(&[API]);
    ide.select(1, None);
    let new: [(&str, &[&str]); 4] = [
        API,
        WEB,
        ("/p/fork", &["https://github.com/me/web"]),
        ("/p/a", &["https://github.com/o/a"]),
    ];
    ide.set_clones(&new);
    ide.vcs_changed();
    assert_eq!(ide.tabs(), ["a", "api", "me/web", "o/web"]);
    assert_eq!(
        ide.state()["run"]["id"],
        1,
        "the one on screen stays as it is"
    );
}

#[test]
fn gh_identifies_other_hosts() {
    let mut ide = Ide::with(&ALL);
    ide.gh.set(
        "in /p/ghe: repo view",
        Ok(r#"{"nameWithOwner":"o/inner","url":"https://ghe.example.com/o/inner"}"#.into()),
    );
    ide.gh.set(
        "in /p/lab: repo view",
        Err("none of the git remotes configured".into()),
    );
    ide.mock.set_project_root(Some("/p"));
    let clones: [(&str, &[&str]); 3] = [
        API,
        ("/p/ghe", &["git@work:o/inner.git"]),
        ("/p/lab", &["https://gitlab.com/o/r"]),
    ];
    ide.set_clones(&clones);
    ide.draw();
    ide.settle();
    assert_eq!(ide.tabs(), ["api", "inner"]);
    ide.gh.calls();
    ide.vcs_changed();
    assert!(
        !ide.gh.calls().iter().any(|c| c.contains("repo view")),
        "asked once"
    );
    ide.send(json!({"op": "repo", "id": "https://ghe.example.com/o/inner"}));
    ide.draw();
    ide.settle();
    let calls = ide.gh.calls();
    assert!(
        calls
            .iter()
            .any(|c| c.contains("--hostname ghe.example.com repos/o/inner/actions/runs")),
        "{calls:?}"
    );
}

#[test]
fn an_annotation_opens_the_file_in_its_clone() {
    let mut ide = Ide::with_clones(&[API]);
    ide.select(1, Some(7));
    ide.send(json!({"op": "annotation", "index": 0}));
    assert_eq!(
        ide.mock.opened_locations(),
        [("api/src/app.py".to_owned(), 41, 0)]
    );
}

impl Ide {
    /// A clone of `o/api` in `/p/api`, with this branch and upstream.
    fn check_out(&mut self, branch: Option<&str>, upstream: Option<&str>) {
        let mut clone = clone(API.0, API.1);
        clone.branch = branch.map(Into::into);
        clone.upstream = upstream.map(Into::into);
        self.mock.set_vcs_repositories(vec![clone]);
    }

    fn filter(&mut self, filter: Value) {
        self.send(json!({"op": "filter", "filter": filter}));
        self.settle();
    }

    /// The path of the only request for runs since the last time.
    fn runs_asked(&self) -> String {
        let calls = self.gh.calls();
        let mut runs = calls.iter().filter(|c| c.contains("runs?"));
        let path = runs
            .next()
            .expect("a request for runs")
            .split(' ')
            .find(|a| a.contains("runs?"))
            .unwrap();
        assert_eq!(runs.next(), None);
        path.trim_start_matches("repos/o/api/").to_owned()
    }

    fn values(&mut self, field: &str) -> Value {
        self.send(json!({"op": "values", "field": field}));
        self.settle();
        self.draw();
        self.last("values").unwrap()
    }
}

#[test]
fn lists_the_current_branch_and_follows_checkouts() {
    let mut ide = Ide::with_clones(&[API]);
    assert_eq!(ide.runs_asked(), "actions/runs?per_page=30&branch=main");
    assert_eq!(ide.state()["branch"], "main");
    assert_eq!(ide.draw().status.unwrap(), "o/api · branch: main");

    ide.check_out(Some("local"), Some("origin/feature/x"));
    ide.vcs_changed();
    assert_eq!(
        ide.runs_asked(),
        "actions/runs?per_page=30&branch=feature%2Fx"
    );
    ide.vcs_changed();
    assert!(
        ide.gh.calls().is_empty(),
        "a commit doesn't change the branch"
    );

    ide.check_out(None, None);
    ide.vcs_changed();
    assert_eq!(ide.runs_asked(), "actions/runs?per_page=30");
    assert_eq!(ide.draw().status.unwrap(), "o/api · no branch checked out");

    // Another filter doesn't care.
    ide.filter(json!({"status": "failure"}));
    ide.gh.calls();
    ide.check_out(Some("main"), None);
    ide.vcs_changed();
    assert!(ide.gh.calls().is_empty());
}

#[test]
fn a_checkout_while_hidden_costs_nothing_until_drawn() {
    let mut ide = Ide::with_clones(&[API]);
    ide.gh.calls();
    ide.fire("refresh:0");
    ide.settle();
    ide.fire("refresh:0");
    ide.gh.calls();
    ide.check_out(Some("next"), None);
    ide.vcs_changed();
    assert!(ide.gh.calls().is_empty());
    ide.draw();
    ide.settle();
    assert_eq!(ide.runs_asked(), "actions/runs?per_page=30&branch=next");
}

#[test]
fn an_answer_to_an_older_filter_is_dropped() {
    let mut ide = Ide::with_clones(&[API]);
    ide.gh.set(
        "actions/runs?per_page=30&branch=slow",
        Ok(run(9, "completed", "success", "2026-12-19T10:06:00Z")),
    );
    ide.gh.set(
        "actions/runs?per_page=30&status=failure",
        Ok(run(1, "completed", "failure", "2026-12-19T10:01:00Z")),
    );
    ide.send(json!({"op": "filter", "filter": {"branch": {"named": "slow"}}}));
    let state = ide.state();
    assert_eq!(
        (&state["outdated"], state["runs"].as_array().unwrap().len()),
        (&json!(true), 2)
    );
    assert!(
        ide.draw()
            .status
            .unwrap()
            .ends_with("branch: slow · Loading…")
    );
    ide.send(json!({"op": "filter", "filter": {"status": "failure"}}));
    ide.settle();
    let state = ide.state();
    assert_eq!(state["outdated"], false);
    assert_eq!(state["runs"].as_array().unwrap().len(), 1);
    assert_eq!(state["runs"][0]["id"], 1);
    assert!(ide.mock.timers().contains_key("refresh:0"));
}

#[test]
fn runs_that_do_not_match_go_when_the_others_cannot_be_loaded() {
    let mut ide = Ide::with_clones(&[API]);
    ide.select(1, None);
    ide.gh.set(
        "actions/runs?per_page=30&branch=gone",
        Err("error connecting to api.github.com".into()),
    );
    ide.filter(json!({"branch": {"named": "gone"}}));
    let state = ide.state();
    assert_eq!(state["runs"], json!([]));
    assert_eq!(state["message"], "error connecting to api.github.com");

    ide.gh
        .set("actions/runs?per_page=30&branch=gone", Ok(String::new()));
    ide.refresh();
    assert_eq!(ide.state()["message"], "No runs match: branch: gone");
    ide.filter(json!({}));
    assert_eq!(ide.state()["runs"].as_array().unwrap().len(), 2);
}

#[test]
fn started_by_me_needs_the_name_once() {
    let mut ide = Ide::with_clones(&[API]);
    ide.gh.calls();
    ide.gh.set("github.com user --jq", Ok("octo\n".into()));
    ide.filter(json!({"actor": "own"}));
    let calls = ide.gh.calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(
        calls[1].contains("runs?per_page=30&actor=octo "),
        "{calls:?}"
    );
    ide.refresh();
    assert_eq!(ide.gh.calls().len(), 1);
}

#[test]
fn the_filter_is_remembered_per_repository() {
    let restart = |ide: &mut Ide| {
        ide.plugin.projects.clear();
        ide.plugin.sessions.clear();
        ide.gh.calls();
        ide.draw();
        ide.settle();
    };
    let mut ide = Ide::with_clones(&[API, WEB]);
    ide.filter(json!({"workflow": {"id": 5, "name": "CI"}, "event": "push"}));
    restart(&mut ide);
    assert_eq!(
        ide.runs_asked(),
        "actions/workflows/5/runs?per_page=30&event=push"
    );
    ide.send(json!({"op": "repo", "id": "https://github.com/o/web"}));
    ide.draw();
    ide.settle();
    assert!(
        ide.runs_asked()
            .ends_with("o/web/actions/runs?per_page=30&branch=main")
    );

    // "Current branch" is stored as such.
    ide.filter(json!({"branch": "own"}));
    let stored = &ide.mock.storage()["repo/github.com/o/web/filter"];
    assert!(stored.contains(r#""branch":"own""#), "{stored}");

    let host = "repo/github.com/o/api/filter";
    host::storage::set(host, "{damaged").unwrap();
    host::storage::set("project//p/repository", "https://github.com/o/api").unwrap();
    ide.mock.set_setting("defaultFilter", "\"in-progress\"");
    restart(&mut ide);
    assert_eq!(
        ide.runs_asked(),
        "actions/runs?per_page=30&status=in_progress"
    );
}

#[test]
fn offers_what_the_repository_has() {
    let mut ide = Ide::with_clones(&[API]);
    ide.gh.set(
        "actions/workflows?",
        Ok("{\"id\":5,\"name\":\"CI\"}\n".into()),
    );
    ide.gh.set("matching-refs", Ok("main\nfeature/x\n".into()));
    ide.gh.set(
        "collaborators?",
        Err("gh: Must have push access (HTTP 403)".into()),
    );
    assert_eq!(
        ide.values("workflow")["items"],
        json!([{"label": "CI", "value": {"id": 5, "name": "CI"}}])
    );
    assert_eq!(
        ide.values("branch")["items"],
        json!([
            {"label": "main", "value": {"named": "main"}},
            {"label": "feature/x", "value": {"named": "feature/x"}},
        ])
    );
    // Refused: the actors of the runs that are listed, and no second try.
    let actors = json!([{"label": "me", "value": {"named": "me"}}]);
    assert_eq!(ide.values("actor")["items"], actors);
    ide.gh.calls();
    assert_eq!(ide.values("actor")["items"], actors);
    ide.values("branch");
    assert!(ide.gh.calls().is_empty(), "kept");

    ide.refresh();
    ide.gh.set(
        "matching-refs",
        Err("error connecting to api.github.com".into()),
    );
    assert_eq!(
        ide.values("branch")["message"],
        "error connecting to api.github.com"
    );
    ide.gh.set("matching-refs", Ok(String::new()));
    assert_eq!(ide.values("branch")["items"], json!([]), "tried again");
    ide.gh.calls();
    ide.values("branch");
    assert!(ide.gh.calls().is_empty(), "an empty answer is an answer");
}

/// Runs CI #1 again.
fn rerun(debug: bool) -> Action {
    Action {
        method: "POST",
        path: "actions/runs/1/rerun".into(),
        body: debug.then(|| json!({"enable_debug_logging": true})),
        run: Some(1),
        done: "Re-running CI #1".into(),
        already: "Already re-running CI #1".into(),
        refused: "Could not re-run CI #1".into(),
        check: "CI #1 was re-run".into(),
    }
}

const RERUN: &str = "api --hostname github.com -X POST repos/o/r/actions/runs/1/rerun";

/// Whether the runs and the jobs of run 1 were asked for, and nothing else.
fn reloaded(calls: &[String]) -> bool {
    let has = |part| calls.iter().any(|c| c.contains(part));
    calls.len() == 2 && has("actions/runs?") && has("runs/1/jobs")
}

#[test]
fn a_change_is_sent_reported_and_looked_at_twice() {
    let mut ide = Ide::loaded();
    ide.select(1, None);
    ide.gh.calls();
    ide.gh.set("runs/1/rerun", Ok(String::new()));
    ide.act(rerun(true));
    assert_eq!(
        ide.gh.calls(),
        [format!(
            r#"{RERUN} --input - < {{"enable_debug_logging":true}}"#
        )]
    );
    assert!(ide.said().is_empty(), "GitHub didn't answer yet");
    ide.settle();
    assert_eq!(
        ide.said(),
        [(NotificationLevel::Info, "Re-running CI #1".into())]
    );
    let calls = ide.gh.calls();
    assert!(reloaded(&calls), "{calls:?}");
    assert_eq!(ide.state()["run"]["id"], 1, "it stays selected");

    // GitHub may have answered with the old state.
    assert_eq!(ide.mock.timers()["again:0"], 3_000);
    ide.fire("again:0");
    ide.settle();
    let calls = ide.gh.calls();
    assert!(reloaded(&calls), "{calls:?}");
    assert!(!ide.mock.timers().contains_key("again:0"));
}

#[test]
fn a_change_without_a_body_has_no_input() {
    let mut ide = Ide::loaded();
    ide.act(rerun(false));
    assert_eq!(ide.gh.calls(), [RERUN]);
}

#[test]
fn a_refused_change_says_why() {
    let mut ide = Ide::loaded();
    ide.gh.set(
        "runs/1/rerun",
        Err("gh: Must have admin rights to Repository. (HTTP 403)\n".into()),
    );
    ide.act(rerun(false));
    ide.settle();
    let why = "Could not re-run CI #1: Must have admin rights to Repository.";
    assert_eq!(ide.said(), [(NotificationLevel::Error, why.into())]);
    assert_eq!(ide.gh.calls().len(), 1, "nothing changed, and no retry");
    assert!(!ide.mock.timers().contains_key("again:0"));
}

#[test]
fn a_change_without_an_answer_may_have_happened() {
    let mut ide = Ide::loaded();
    ide.select(1, None);
    ide.gh.calls();
    ide.gh.set("runs/1/rerun", Err("unexpected EOF".into()));
    ide.act(rerun(false));
    ide.settle();
    let check = "No answer from GitHub: check whether CI #1 was re-run.";
    assert_eq!(ide.said(), [(NotificationLevel::Warning, check.into())]);
    let calls = ide.gh.calls();
    assert_eq!(calls[0], RERUN);
    assert!(reloaded(&calls[1..]), "{calls:?}");
    assert!(ide.mock.timers().contains_key("again:0"));
}

#[test]
fn the_same_change_is_not_sent_twice_at_once() {
    let mut ide = Ide::loaded();
    ide.act(rerun(false));
    ide.act(rerun(false));
    assert_eq!(ide.gh.calls().len(), 1);
    assert_eq!(
        ide.said(),
        [(NotificationLevel::Info, "Already re-running CI #1".into())]
    );
    ide.act(rerun(true));
    assert_eq!(ide.gh.calls().len(), 1, "with debug logging is another one");
}

#[test]
fn a_change_goes_ahead_of_what_waits_to_be_read() {
    let mut ide = Ide::loaded();
    ide.gh.answers.borrow_mut().clear();
    for run in [1, 2] {
        ide.send(json!({"op": "run", "id": run}));
    }
    for field in ["workflow", "branch", "actor"] {
        ide.send(json!({"op": "values", "field": field}));
    }
    assert_eq!(ide.gh.calls().len(), MAX_PROCESSES);
    assert_eq!(ide.plugin.sessions[0].queue.len(), 1);
    ide.act(rerun(false));
    assert!(ide.gh.calls().is_empty(), "the limit is for changes too");
    ide.plugin.sessions[0].running.pop();
    ide.draw();
    assert_eq!(ide.gh.calls(), [RERUN]);
}

#[test]
fn a_change_in_a_hidden_window_is_looked_at_when_it_is_drawn() {
    let mut ide = Ide::loaded();
    ide.select(1, None);
    ide.draw();
    ide.fire("refresh:0");
    ide.settle();
    ide.fire("refresh:0");
    ide.gh.calls();
    ide.gh.set("runs/1/rerun", Ok(String::new()));
    ide.act(rerun(false));
    ide.settle();
    ide.fire("again:0");
    assert_eq!(ide.gh.calls(), [RERUN]);
    ide.draw();
    ide.settle();
    let calls = ide.gh.calls();
    assert!(reloaded(&calls), "{calls:?}");
}

/// The value of a row in a *Run* or *Job* tab.
fn row(item: &Value, name: &str) -> Option<Value> {
    let rows = item["info"].as_array().unwrap();
    rows.iter().find(|r| r[0] == name).map(|r| r[1].clone())
}

#[test]
fn a_run_tells_how_many_artifacts_it_has_once_they_are_loaded() {
    let mut ide = Ide::loaded();
    ide.send(json!({"op": "run", "id": 1}));
    assert_eq!(row(&ide.state()["run"], "Artifacts"), None);
    ide.settle();
    assert_eq!(row(&ide.state()["run"], "Artifacts"), Some(json!("2")));
}

#[test]
fn times_come_with_their_age_for_the_page_to_write_in_local_time() {
    let mut ide = Ide::loaded();
    ide.select(1, Some(7));
    let state = ide.state();
    let started = row(&state["run"], "Started").unwrap();
    assert_eq!(started["time"], 1_797_674_400_000_i64);
    assert!(started["ago"].is_string(), "{started}");
    assert_eq!(
        row(&state["job"], "Completed").unwrap()["time"],
        1_797_674_409_000_i64
    );
}

#[test]
fn a_run_that_never_started_has_no_start() {
    let mut ide = Ide::new();
    let runs = run(1, "queued", "", "2026-12-19T10:01:00Z").replace(
        r#""run_started_at":"2026-12-19T10:00:00Z""#,
        r#""run_started_at":null"#,
    );
    ide.gh.set("actions/runs?", Ok(runs));
    ide.draw();
    ide.settle();
    ide.select(1, None);
    let run = ide.state()["run"].take();
    assert_eq!((row(&run, "Started"), row(&run, "Duration")), (None, None));
}

#[test]
fn a_job_tells_its_runner_group_attempt_and_commit() {
    let mut ide = Ide::loaded();
    let full = job("completed", "failure").replace(
        r#""runner_name":"""#,
        r#""runner_name":"box 1","runner_group_name":"Big ones","run_attempt":2,"head_branch":"main","head_sha":"0c8853fe5d5b5ec6""#,
    );
    ide.gh.set("runs/1/jobs", Ok(full));
    ide.select(1, Some(7));
    let shown = ide.state()["job"].take();
    assert_eq!(row(&shown, "Runner"), Some(json!("box 1")));
    assert_eq!(row(&shown, "Runner group"), Some(json!("Big ones")));
    assert_eq!(row(&shown, "Attempt"), Some(json!("2")));
    assert_eq!(row(&shown, "Commit"), Some(json!("main @ 0c8853f")));
}

#[test]
fn a_job_without_a_runner_has_no_rows_for_one() {
    let mut ide = Ide::loaded();
    ide.select(1, Some(7));
    let shown = ide.state()["job"].take();
    for name in ["Runner", "Runner group", "Attempt", "Commit"] {
        assert_eq!(row(&shown, name), None, "GitHub said nothing about it");
    }
}

/// Downloading the artifacts of run 1.
impl Ide {
    fn with_artifacts() -> Self {
        let mut ide = Self::with(&["project.read", "process:gh", "storage"]);
        ide.draw();
        ide.settle();
        ide.select(1, None);
        ide.gh.calls();
        ide
    }

    /// The user asks for an artifact, and picks a folder or none.
    fn download(&mut self, artifact: u64, folder: Option<&str>) {
        self.mock
            .answer_next_prompt(folder.map(|f| [f]).as_ref().map(|f| f.as_slice()));
        self.send(json!({"op": "download", "key": format!("artifact:1:{artifact}")}));
    }

    fn downloading(&mut self) -> Vec<bool> {
        let run = self.state()["run"].take();
        let items = run["artifacts"]["items"].as_array().unwrap();
        items.iter().map(|a| a["downloading"] == true).collect()
    }
}

const DOWNLOAD: &str = "run download 1 --repo github.com/o/r --name app-linux --dir /home/me/get/";

#[test]
fn an_artifact_is_downloaded_into_a_folder_of_its_own() {
    let mut ide = Ide::with_artifacts();
    ide.download(55, Some("/home/me/get"));
    assert_eq!(ide.gh.calls(), [format!("{DOWNLOAD}app-linux-1")]);
    assert_eq!(ide.downloading(), [true, false]);
    assert!(ide.said().is_empty());
    ide.gh.set("run download", Ok(String::new()));
    ide.send(json!({"op": "cancel", "key": "artifact:1:55"}));
    ide.download(55, Some("/home/me/get"));
    ide.settle();
    assert_eq!(ide.downloading(), [false, false]);
    assert_eq!(
        ide.said().last().unwrap(),
        &(
            NotificationLevel::Info,
            "Downloaded app-linux to /home/me/get/app-linux-1".to_owned()
        )
    );
}

#[test]
fn no_folder_no_download() {
    let mut ide = Ide::with_artifacts();
    ide.download(55, None);
    assert!(ide.gh.calls().is_empty());
}

#[test]
fn a_folder_with_the_files_in_it_is_left_alone() {
    let mut ide = Ide::with_artifacts();
    let exists = |file: &str| {
        Err(format!(
            "error downloading app-linux: error extracting zip archive: error extracting \"a\": open {file}: file exists"
        ))
    };
    ide.gh
        .set("get/app-linux-1", exists("/home/me/get/app-linux-1/a"));
    ide.gh
        .set("get/app-linux-1_1", exists("/home/me/get/app-linux-1_1/a"));
    ide.gh.set("get/app-linux-1_2", Ok(String::new()));
    ide.download(55, Some("/home/me/get/"));
    ide.settle();
    let said = ide.said();
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(
        said[0].1,
        "Downloaded app-linux to /home/me/get/app-linux-1_2"
    );
}

#[test]
fn a_failed_download_names_the_folder() {
    let mut ide = Ide::with_artifacts();
    ide.gh.set(
        "run download",
        Err(
            "error downloading app-linux: error extracting zip archive: no space left on device\n"
                .into(),
        ),
    );
    ide.download(55, Some("/home/me/get"));
    ide.settle();
    let (level, text) = ide.said().pop().unwrap();
    assert_eq!(level, NotificationLevel::Error);
    assert_eq!(
        text,
        "Could not download app-linux: error extracting zip archive: no space left on device. A part of it may be in /home/me/get/app-linux-1."
    );
    assert_eq!(ide.downloading(), [false, false], "it can be tried again");
}

#[test]
fn an_expired_artifact_is_not_downloaded() {
    let mut ide = Ide::with_artifacts();
    ide.download(56, Some("/home/me/get"));
    assert!(ide.gh.calls().is_empty());
    assert_eq!(ide.said()[0].1, "old expired on Dec 1.");
}

#[test]
fn an_artifact_that_is_gone_says_so() {
    let mut ide = Ide::with_artifacts();
    // `gh` passes over what expired since it was listed.
    ide.gh.set(
        "run download",
        Err("no artifact matches any of the names or patterns provided".into()),
    );
    ide.download(55, Some("/home/me/get"));
    ide.settle();
    let text = ide.said().pop().unwrap().1;
    assert_eq!(
        text,
        "Could not download app-linux: it expired or was deleted on GitHub."
    );
}

#[test]
fn cancelling_a_download_ends_its_process() {
    let mut ide = Ide::with_artifacts();
    ide.settle();
    let before = ide.gh.alive.get();
    ide.download(55, Some("/home/me/get"));
    assert_eq!(ide.gh.alive.get(), before + 1);
    ide.send(json!({"op": "cancel", "key": "artifact:1:55"}));
    assert_eq!(ide.gh.alive.get(), before);
    assert_eq!(ide.downloading(), [false, false]);
    assert_eq!(
        ide.said().pop().unwrap().1,
        "Cancelled the download of app-linux. A part of it may be in /home/me/get/app-linux-1."
    );
}

#[test]
fn an_artifact_is_not_downloaded_twice_at_once() {
    let mut ide = Ide::with_artifacts();
    ide.download(55, Some("/home/me/get"));
    ide.gh.calls();
    ide.send(json!({"op": "download", "key": "artifact:1:55"}));
    assert!(ide.gh.calls().is_empty());
    assert_eq!(ide.said()[0].1, "Already downloading app-linux.");
}

#[test]
fn dangerous_artifact_names_are_refused() {
    for name in ["..", "a/b", "a\\\\b"] {
        let mut ide = Ide::with(&["project.read", "process:gh"]);
        ide.gh
            .set("/artifacts", Ok(ARTIFACTS.replace("app-linux", name)));
        ide.draw();
        ide.settle();
        ide.select(1, None);
        ide.gh.calls();
        ide.download(55, Some("/home/me/get"));
        assert!(ide.gh.calls().is_empty(), "{name}");
        assert_eq!(ide.said()[0].0, NotificationLevel::Error);
    }
}

#[test]
fn a_folder_of_another_system_is_refused() {
    let mut ide = Ide::with_artifacts();
    // In a remote project the IDE offers the folders of the user's machine, but `gh` runs on the other one.
    ide.download(55, Some("C:\\Users\\me"));
    assert!(ide.gh.calls().is_empty());
    assert!(
        ide.said()[0].1.contains("remote machine"),
        "{:?}",
        ide.said()
    );
}

#[test]
fn the_download_folder_is_remembered() {
    let mut ide = Ide::with_artifacts();
    ide.download(55, Some("/home/me/get"));
    assert_eq!(
        host::storage::get("downloads").unwrap().as_deref(),
        Some("/home/me/get")
    );
}

#[test]
fn downloads_leave_room_for_requests() {
    let mut ide = Ide::with(&["project.read", "process:gh"]);
    let many: String = (60..64)
        .map(|id| format!(r#"{{"id":{id},"name":"a{id}","size_in_bytes":1,"expired":false,"expires_at":null}}"#) + "\n")
        .collect();
    ide.gh.set("/artifacts", Ok(many));
    ide.draw();
    ide.settle();
    ide.select(1, None);
    ide.gh.calls();
    for id in 60..64 {
        ide.download(id, Some("/get"));
    }
    assert_eq!(ide.gh.calls().len(), 2, "two at a time");
    assert_eq!(ide.downloading(), [true; 4]);
    ide.send(json!({"op": "cancel", "key": "artifact:1:63"}));
    assert!(
        ide.said().pop().unwrap().1.ends_with("a63."),
        "nothing was written"
    );
    ide.gh.set("run download", Ok(String::new()));
    ide.send(json!({"op": "cancel", "key": "artifact:1:60"}));
    let calls = ide.gh.calls();
    assert!(
        calls.len() == 1 && calls[0].contains("--name a62"),
        "{calls:?}"
    );
}

/// The real `gh`, on the repository in `GHA_TEST_REPO_DIR`: `cargo test -- --ignored`.
#[test]
#[ignore = "needs gh, signed in, and the network"]
fn live() {
    struct Real(String);
    impl Spawner for Real {
        fn spawn(
            &self,
            args: &[String],
            _: Option<&str>,
            _: Option<&str>,
            _: &Project,
        ) -> Result<Box<dyn Proc>, Error> {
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
            Ok(Box::new(FakeProc::new(Some(answer), &Rc::default())))
        }
    }
    let mut ide = Ide::new();
    let dir = std::env::var("GHA_TEST_REPO_DIR").expect("GHA_TEST_REPO_DIR");
    ide.plugin.spawner = Box::new(Real(dir));
    ide.draw();
    ide.settle();
    let runs = ide.state()["runs"].as_array().unwrap().clone();
    let done = runs
        .iter()
        .find(|r| r["icon"] == "checkmark")
        .expect("a run that passed");
    ide.send(json!({"op": "run", "id": done["id"]}));
    ide.settle();
    let run = ide.state()["run"].take();
    assert!(run["artifacts"]["items"].is_array(), "{run}");
    let job = &run["jobs"]["items"][0];
    ide.send(json!({"op": "job", "id": job["id"]}));
    ide.settle();
    assert!(ide.state()["job"]["annotations"]["items"].is_array());
    let log = ide.log().expect("a log");
    println!("{} runs; {done:#}\n{run:#}", runs.len());
    for step in log["steps"].as_array().unwrap() {
        println!(
            "{}: {}",
            step["title"],
            step["text"].as_str().unwrap().len()
        );
    }
    assert_eq!(log["steps"][0]["title"], "Set up job");

    // As after the plugin was dropped: the job isn't known, and is asked for by itself.
    let address = ide.state()["repo"].clone();
    ide.plugin.sessions[0].forget_logs();
    let id = job["id"].to_string();
    for op in [
        json!({"op": "look"}),
        json!({"op": "step", "n": 1, "from": 0}),
    ] {
        let mut message = op;
        message["repo"] = address.clone();
        let event = ViewEvent::from_tab_message(id.clone(), message.to_string());
        let ctx = ide.mock.invocation();
        ide.plugin.handle(viewer::TAB, event, &ctx).unwrap();
        ide.settle();
    }
    let request = Request::Job {
        job: job["id"].as_u64().unwrap(),
    };
    let args = request.args(ide.plugin.sessions[0].repo());
    let answer = std::process::Command::new("gh")
        .args(args)
        .output()
        .unwrap();
    let alone: model::Job = serde_json::from_slice(&answer.stdout).unwrap();
    assert!(alone.completed() && !alone.steps.is_empty());
    let messages = ide.mock.tab_messages();
    let step = messages
        .iter()
        .rev()
        .find(|(_, _, m)| m.contains(r#""type":"step""#));
    let step: Value = serde_json::from_str(&step.expect("a step").2).unwrap();
    assert!(step["lines"][0][0].is_i64(), "{}", step["lines"][0]);

    let everything = ide.state()["runs"].as_array().unwrap().len();
    for field in ["workflow", "branch", "actor"] {
        let values = ide.values(field);
        println!(
            "{field}: {}",
            values["items"].as_array().expect(field).len()
        );
        let value = values["items"][0]["value"].clone();
        ide.filter(json!({ field: value }));
        let state = ide.state();
        assert_eq!(
            (
                &state["outdated"],
                state["message"]
                    .as_str()
                    .unwrap_or("No runs match")
                    .split(':')
                    .next()
            ),
            (&json!(false), Some("No runs match"))
        );
    }
    ide.filter(json!({"actor": "own", "event": "push", "status": "success"}));
    let runs = ide.state()["runs"].as_array().unwrap().clone();
    println!("mine, pushed, passed: {} of {everything}", runs.len());
    assert!(runs.iter().all(|r| r["icon"] == "checkmark" && r["detail"].as_str().unwrap().contains("· push ·")));
    assert_ne!(log["steps"][0]["text"], "");
}
