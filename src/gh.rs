//! Talks to GitHub through the `gh` CLI, without waiting for it: a request is a `gh` process left running, read each
//! time a timer fires. A call into a plugin may take 5 seconds at most, and a slow network must not reach that.

use openidea_plugin::Error;
use openidea_plugin::host::{self, Child, Chunk, Command, ProcessOptions, Project};
use serde_json::Value;

use crate::filter::{Field, Query};
use crate::model::{Artifact, Millis, Repo};

/// The largest log read. The IDE gives a plugin 256 MiB of memory in all.
const MAX_OUTPUT_BYTES: u32 = 16 << 20;
/// A `gh` that takes longer is given up on.
const TIMEOUT_MS: Millis = 120_000;

const RUN_FIELDS: &str = ".workflow_runs[] | {id, name, display_title, status, conclusion, event, head_branch, \
     head_sha, run_number, run_attempt, run_started_at, updated_at, html_url, actor: .actor.login}";
const ARTIFACT_FIELDS: &str = ".artifacts[] | {id, name, size_in_bytes, expired, expires_at}";
const ANNOTATION_FIELDS: &str = ".[] | {annotation_level, title, message, path, start_line}";
const JOB_FIELDS: &str = "{id, name, status, conclusion, created_at, started_at, completed_at, html_url, \
     runner_name, runner_group_name, run_attempt, head_branch, head_sha, labels, steps: [(.steps // [])[] | {number, name, status, conclusion, started_at, completed_at}]}";

const WORKFLOW_FIELDS: &str = ".workflows[] | {id, name}";

/// Since 2.97.0, `gh api` refuses to print a log with colors without it. Older ones don't know it.
const ALLOW_ESCAPES: &str = "--allow-escape-sequences";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Which repository a clone belongs to.
    Repo,
    Runs {
        count: u32,
        query: Query,
    },
    /// The name of the user who is signed in.
    Login,
    /// What a filter offers.
    Values {
        field: Field,
    },
    /// The jobs of a run, as of the run's `updated_at`.
    Jobs {
        run: u64,
        updated_at: String,
    },
    /// The artifacts of a run, as of the run's `updated_at`.
    Artifacts {
        run: u64,
        updated_at: String,
    },
    Annotations {
        job: u64,
    },
    Log {
        job: u64,
        /// For a `gh` that turned out not to know [`ALLOW_ESCAPES`].
        old_gh: bool,
    },
    /// One job, for a log viewer that is open longer than its run is listed.
    Job {
        job: u64,
    },
}

impl Request {
    /// Two requests for the same thing: asking again while one is under way is pointless.
    pub fn same_target(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Repo, Self::Repo) | (Self::Login, Self::Login) => true,
            (Self::Runs { query: a, .. }, Self::Runs { query: b, .. }) => a == b,
            (Self::Values { field: a }, Self::Values { field: b }) => a == b,
            (Self::Jobs { run: a, .. }, Self::Jobs { run: b, .. }) => a == b,
            (Self::Artifacts { run: a, .. }, Self::Artifacts { run: b, .. }) => a == b,
            (Self::Annotations { job: a }, Self::Annotations { job: b })
            | (Self::Log { job: a, .. }, Self::Log { job: b, .. })
            | (Self::Job { job: a }, Self::Job { job: b }) => a == b,
            _ => false,
        }
    }

    /// The arguments of `gh`. All but `Repo` need to know the repository.
    pub fn args(&self, repo: Option<&Repo>) -> Vec<String> {
        let Some(repo) = repo else {
            return ["repo", "view", "--json", "nameWithOwner,url"]
                .map(String::from)
                .to_vec();
        };
        let ask = |path: String| vec!["api".into(), "--hostname".into(), repo.host().into(), path];
        let api = |path: String| ask(format!("repos/{}/{path}", repo.name));
        let filtered = |path, jq: &str| [api(path), vec!["--jq".into(), jq.into()]].concat();
        // `--paginate` with `--jq` prints an object per line, for all the pages.
        let all = |path, jq: &str| [filtered(path, jq), vec!["--paginate".into()]].concat();
        match self {
            Self::Repo => Self::Repo.args(None),
            Self::Runs { count, query } => filtered(query.path(*count), RUN_FIELDS),
            Self::Login => [ask("user".into()), vec!["--jq".into(), ".login".into()]].concat(),
            Self::Values {
                field: Field::Workflow,
            } => all("actions/workflows?per_page=100".into(), WORKFLOW_FIELDS),
            // Unlike `branches`, it has them all in one answer.
            Self::Values {
                field: Field::Branch,
            } => all(
                "git/matching-refs/heads/".into(),
                r#".[].ref | ltrimstr("refs/heads/")"#,
            ),
            Self::Values {
                field: Field::Actor,
            } => all("collaborators?per_page=100".into(), ".[].login"),
            Self::Jobs { run, .. } => all(
                format!("actions/runs/{run}/jobs?per_page=100"),
                &format!(".jobs[] | {JOB_FIELDS}"),
            ),
            Self::Artifacts { run, .. } => all(
                format!("actions/runs/{run}/artifacts?per_page=100"),
                ARTIFACT_FIELDS,
            ),
            // GitHub gives a job's check run the job's id.
            Self::Annotations { job } => all(
                format!("check-runs/{job}/annotations?per_page=100"),
                ANNOTATION_FIELDS,
            ),
            Self::Log { job, old_gh } => {
                let mut args = api(format!("actions/jobs/{job}/logs"));
                if !old_gh {
                    args.push(ALLOW_ESCAPES.into());
                }
                args
            }
            Self::Job { job } => filtered(format!("actions/jobs/{job}"), JOB_FIELDS),
        }
    }
}

/// A request that changes something on GitHub, and what to tell the user about it. It is never tried again by itself.
#[derive(Clone, Debug)]
pub struct Action {
    pub method: &'static str,
    /// Without the `repos/OWNER/NAME/` before it.
    pub path: String,
    pub body: Option<Value>,
    /// The run it changes, whose jobs are asked for again.
    pub run: Option<u64>,
    /// GitHub accepted it: `Re-running CI #123`.
    pub done: String,
    /// The same one is still under way: `Already re-running CI #123`.
    pub already: String,
    /// What GitHub's reason is put after: `Could not re-run CI #123`.
    pub refused: String,
    /// What to check when no answer came: `CI #123 was re-run`.
    pub check: String,
}

impl Action {
    pub fn same_target(&self, other: &Self) -> bool {
        (self.method, &self.path, &self.body) == (other.method, &other.path, &other.body)
    }

    pub fn args(&self, repo: &Repo) -> Vec<String> {
        let path = format!("repos/{}/{}", repo.name, self.path);
        let mut args = ["api", "--hostname", repo.host(), "-X", self.method, &path]
            .map(String::from)
            .to_vec();
        if self.body.is_some() {
            args.extend(["--input", "-"].map(String::from));
        }
        args
    }

    /// The body goes through standard input: other users of the machine can read a process's arguments.
    pub fn stdin(&self) -> Option<String> {
        self.body.as_ref().map(Value::to_string)
    }
}

/// An artifact to unpack into a new folder.
#[derive(Clone, Debug)]
pub struct Download {
    pub artifact: u64,
    pub name: String,
    run: u64,
    run_number: u64,
    /// The folder that the user picked.
    folder: String,
    /// How many names were taken already.
    taken: u32,
}

impl Download {
    pub fn new(artifact: &Artifact, run: u64, run_number: u64, folder: String) -> Self {
        Self {
            artifact: artifact.id,
            name: artifact.name.clone(),
            run,
            run_number,
            folder,
            taken: 0,
        }
    }

    /// Where the files go. `gh` never replaces a file, but it adds to a folder that is there. With the run's number in
    /// its name, that isn't one with the same artifact of another run.
    pub fn target(&self) -> String {
        let separator = if self.folder.starts_with('/') {
            '/'
        } else {
            '\\'
        };
        let folder = self.folder.trim_end_matches(separator);
        let mut target = format!("{folder}{separator}{}-{}", self.name, self.run_number);
        if self.taken > 0 {
            target += &format!("_{}", self.taken);
        }
        target
    }

    /// Goes on to the next name. False after too many.
    pub fn rename(&mut self) -> bool {
        self.taken += 1;
        self.taken < 50
    }

    pub fn args(&self, repo: &Repo) -> Vec<String> {
        let repo = format!("{}/{}", repo.host(), repo.name);
        let (run, target) = (self.run.to_string(), self.target());
        [
            "run", "download", &run, "--repo", &repo, "--name", &self.name, "--dir", &target,
        ]
        .map(String::from)
        .to_vec()
    }
}

/// How a [`Download`] went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Downloaded {
    Done,
    /// The files are there already.
    Taken,
    Failed {
        why: String,
        /// Some files may have been written.
        part: bool,
    },
}

/// How an [`Action`] went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Done,
    /// Nothing changed, and why.
    Refused(String),
    /// No answer came: it may have happened or not.
    Unknown,
}

/// A process left running.
pub trait Proc {
    fn poll(&mut self) -> Result<Chunk, Error>;
}

pub trait Spawner {
    /// Starts `gh` in the project's folder, or for the clone in another one, with `stdin` as its whole input.
    fn spawn(
        &self,
        args: &[String],
        stdin: Option<&str>,
        clone: Option<&str>,
        project: &Project,
    ) -> Result<Box<dyn Proc>, Error>;
}

/// Runs the real `gh`, through the IDE.
pub struct HostSpawner;

impl Proc for Child {
    fn poll(&mut self) -> Result<Chunk, Error> {
        Child::poll(self, 1 << 20)
    }
}

impl Spawner for HostSpawner {
    fn spawn(
        &self,
        args: &[String],
        stdin: Option<&str>,
        clone: Option<&str>,
        project: &Project,
    ) -> Result<Box<dyn Proc>, Error> {
        let options = ProcessOptions {
            max_output_bytes: Some(MAX_OUTPUT_BYTES),
            buffer_bytes: Some(4 << 20),
        };
        let mut command = Command::new("gh").args(args);
        // A process can only be started in the project's folder.
        command.env = clone
            .map(|dir| ("GIT_DIR".into(), format!("{dir}/.git")))
            .into_iter()
            .collect();
        let child = host::start_stream(&command, Some(project), Some(options))?;
        if let Some(text) = stdin {
            child.write(text)?;
            child.close_stdin()?;
        }
        Ok(Box::new(child))
    }
}

/// A request or an action under way.
pub struct Running<T = Request> {
    pub request: T,
    proc: Box<dyn Proc>,
    started: Millis,
    stdout: String,
    stderr: String,
    /// The answer is a log that was too long to read to its end.
    pub cut: bool,
}

/// How a process ended.
enum End {
    Exit { ok: bool },
    TimedOut,
    Lost(Error),
}

impl<T> Running<T> {
    pub fn new(request: T, proc: Box<dyn Proc>, now: Millis) -> Self {
        Self {
            request,
            proc,
            started: now,
            stdout: String::new(),
            stderr: String::new(),
            cut: false,
        }
    }

    /// Reads what `gh` printed so far. Only when there is nothing more to read does the time count: nothing is polled
    /// while a prompt is open, so what ended long ago may look too slow.
    fn read(&mut self, now: Millis, limit: Millis) -> Option<End> {
        loop {
            let chunk = match self.proc.poll() {
                Ok(chunk) => chunk,
                Err(e) => return Some(End::Lost(e)),
            };
            let quiet = chunk.stdout.is_empty() && chunk.stderr.is_empty();
            self.stdout.push_str(&chunk.stdout);
            self.stderr.push_str(&chunk.stderr);
            match chunk.status {
                Some(status) => return Some(End::Exit { ok: status == 0 }),
                None if !quiet => {}
                None if now - self.started > limit => return Some(End::TimedOut),
                None => return None,
            }
        }
    }
}

impl Running<Request> {
    /// The whole output of `gh`, or why it failed, once it ended.
    pub fn poll(&mut self, now: Millis) -> Option<Result<String, String>> {
        Some(match self.read(now, TIMEOUT_MS)? {
            End::Exit { ok: true } => Ok(std::mem::take(&mut self.stdout)),
            End::Exit { ok: false } => Err(gh_error(&self.stderr)),
            End::TimedOut => Err("gh took too long to answer.".into()),
            End::Lost(Error::Failed(e))
                if e.contains("exceeded")
                    && matches!(self.request, Request::Log { .. })
                    && !self.stdout.is_empty() =>
            {
                self.cut = true;
                Ok(std::mem::take(&mut self.stdout))
            }
            End::Lost(e) => Err(host_error(&e)),
        })
    }
}

impl Running<Action> {
    /// How it went, once `gh` ended.
    pub fn poll(&mut self, now: Millis) -> Option<Outcome> {
        Some(match self.read(now, TIMEOUT_MS)? {
            End::Exit { ok: true } => Outcome::Done,
            End::Exit { ok: false } => failure(&self.stdout, &self.stderr),
            End::TimedOut | End::Lost(_) => Outcome::Unknown,
        })
    }
}

impl Running<Download> {
    /// How it went, once `gh` ended. It may take as long as it needs: the user can cancel it.
    pub fn poll(&mut self, now: Millis) -> Option<Downloaded> {
        Some(match self.read(now, Millis::MAX)? {
            End::Exit { ok: true } => Downloaded::Done,
            End::Exit { ok: false } => not_downloaded(&self.stderr),
            End::TimedOut => Downloaded::Failed {
                why: "gh took too long".into(),
                part: true,
            },
            End::Lost(e) => Downloaded::Failed {
                why: host_error(&e),
                part: true,
            },
        })
    }
}

fn not_downloaded(stderr: &str) -> Downloaded {
    let says = |s: &str| stderr.contains(s);
    let part = says("error extracting");
    // Its folder's name may also be that of a file.
    if part && (says("file exists") || says("not a directory")) {
        return Downloaded::Taken;
    }
    let gone = ["no artifact matches", "no valid artifacts", "HTTP 410"];
    let why = if gone.into_iter().any(says) {
        "it expired or was deleted on GitHub".into()
    } else {
        let why = gh_error(stderr);
        // `error downloading NAME: ` says nothing new.
        let inner = why
            .strip_prefix("error downloading ")
            .and_then(|rest| rest.split_once(": "));
        inner.map_or(why.as_str(), |(_, why)| why).to_owned()
    };
    Downloaded::Failed { why, part }
}

/// Why an action failed: `gh` prints GitHub's answer on standard output, and `gh: MESSAGE (HTTP 403)` on standard error.
fn failure(stdout: &str, stderr: &str) -> Outcome {
    if let Some(known) = known_error(stderr) {
        return Outcome::Refused(known);
    }
    // Written when the server's name isn't found, so nothing was sent.
    if stderr.contains("error connecting to") {
        return Outcome::Refused(gh_error(stderr));
    }
    let status = stderr
        .rsplit_once("HTTP ")
        .and_then(|(_, rest)| rest.get(..3)?.parse::<u16>().ok());
    // A server that failed, or a gateway before it, doesn't say how far it came.
    if !status.is_some_and(|s| (400..500).contains(&s)) {
        return Outcome::Unknown;
    }
    let answer: Option<Value> = serde_json::from_str(stdout).ok();
    let message = answer.as_ref().and_then(|a| a["message"].as_str());
    Outcome::Refused(message.map_or_else(
        || {
            let text = stderr.trim().trim_start_matches("gh: ");
            let text = text.rsplit_once(" (HTTP ").map_or(text, |(text, _)| text);
            shortened(text)
        },
        shortened,
    ))
}

/// Why the IDE didn't run `gh`, and what to do about it.
pub fn host_error(e: &Error) -> String {
    match e {
        Error::Denied(_) => {
            "This plugin needs permission to run gh: allow it in Settings › Plugins.".into()
        }
        Error::NotFound(_) => {
            "The GitHub CLI (gh) was not found. Install it from https://cli.github.com.".into()
        }
        e => format!("gh failed: {e}"),
    }
}

/// Whether `gh` failed because it is too old to know [`ALLOW_ESCAPES`]. It says so before it asks GitHub anything.
pub fn is_old_gh(error: &str) -> bool {
    error.contains("unknown flag") && error.contains(ALLOW_ESCAPES)
}

/// What `gh` printed when it failed, and what to do about it.
fn gh_error(stderr: &str) -> String {
    known_error(stderr).unwrap_or_else(|| match stderr.trim() {
        "" => "gh failed without saying why.".into(),
        message => shortened(message),
    })
}

fn shortened(message: &str) -> String {
    message.chars().take(500).collect()
}

/// A failure for which there is better advice than what `gh` printed.
fn known_error(stderr: &str) -> Option<String> {
    let says = |s: &str| stderr.contains(s);
    let advice = if says("gh auth login") || says("HTTP 401") {
        "gh is not signed in to GitHub. Run “gh auth login” in a terminal, then refresh."
    } else if says("no git remotes")
        || says("not a git repository")
        || says("none of the git remotes")
    {
        "This project has no git remote on GitHub."
    } else if says("rate limit") {
        "GitHub's API rate limit is reached. Try again later."
    } else {
        return None;
    };
    Some(advice.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments() {
        let repo = Repo {
            name: "o/r".into(),
            url: "https://ghe.example.com/o/r".into(),
        };
        assert_eq!(
            Request::Repo.args(None),
            ["repo", "view", "--json", "nameWithOwner,url"]
        );
        assert_eq!(
            Request::Log {
                job: 5,
                old_gh: false
            }
            .args(Some(&repo)),
            [
                "api",
                "--hostname",
                "ghe.example.com",
                "repos/o/r/actions/jobs/5/logs",
                "--allow-escape-sequences"
            ]
        );
        assert_eq!(
            Request::Runs {
                count: 20,
                query: Query::default()
            }
            .args(Some(&repo))[3],
            "repos/o/r/actions/runs?per_page=20"
        );
        let jobs = Request::Jobs {
            run: 3,
            updated_at: String::new(),
        }
        .args(Some(&repo));
        assert_eq!(jobs[3], "repos/o/r/actions/runs/3/jobs?per_page=100");
        assert_eq!(jobs.last().unwrap(), "--paginate");
        let annotations = Request::Annotations { job: 5 }.args(Some(&repo));
        assert_eq!(
            annotations[3],
            "repos/o/r/check-runs/5/annotations?per_page=100"
        );
    }

    struct Chunks(Vec<Chunk>);

    impl Proc for Chunks {
        fn poll(&mut self) -> Result<Chunk, Error> {
            Ok(if self.0.is_empty() {
                chunk("", "", None)
            } else {
                self.0.remove(0)
            })
        }
    }

    fn chunk(stdout: &str, stderr: &str, status: Option<i32>) -> Chunk {
        Chunk {
            stdout: stdout.into(),
            stderr: stderr.into(),
            status,
        }
    }

    #[test]
    fn output_is_collected_over_several_polls() {
        let chunks = vec![
            chunk("a", "", None),
            chunk("", "", None),
            chunk("b", "", None),
            chunk("c", "", Some(0)),
        ];
        let mut running = Running::new(Request::Repo, Box::new(Chunks(chunks)), 0);
        assert_eq!(running.poll(0), None);
        assert_eq!(running.poll(1), Some(Ok("abc".into())));
    }

    #[test]
    fn a_stuck_process_is_given_up_on() {
        let mut running = Running::new(Request::Repo, Box::new(Chunks(vec![])), 0);
        assert_eq!(running.poll(TIMEOUT_MS), None);
        assert!(
            running
                .poll(TIMEOUT_MS + 1)
                .unwrap()
                .unwrap_err()
                .contains("too long")
        );
    }

    #[test]
    fn a_download_may_take_long() {
        let artifact = Artifact {
            id: 1,
            name: "a".into(),
            ..Artifact::default()
        };
        let download = Download::new(&artifact, 1, 1, "/x".into());
        let mut running = Running::new(download, Box::new(Chunks(vec![])), 0);
        assert_eq!(running.poll(100 * TIMEOUT_MS), None);
    }

    #[test]
    fn a_download_folder_has_the_separator_of_its_system() {
        let artifact = Artifact {
            name: "a".into(),
            ..Artifact::default()
        };
        let at = |folder: &str| Download::new(&artifact, 1, 9, folder.into()).target();
        assert_eq!(at("/x"), "/x/a-9");
        assert_eq!(at("/"), "/a-9");
        assert_eq!(at("C:\\x"), "C:\\x\\a-9");
        assert_eq!(at("C:\\"), "C:\\a-9");
    }

    #[test]
    fn failures_say_what_to_do() {
        assert!(
            gh_error("To get started with GitHub CLI, please run:  gh auth login")
                .contains("not signed in")
        );
        assert!(gh_error("no git remotes found").contains("no git remote on GitHub"));
        assert_eq!(
            gh_error("gh: Not Found (HTTP 404)\n"),
            "gh: Not Found (HTTP 404)"
        );
        assert!(host_error(&Error::Denied("process:gh".into())).contains("Settings › Plugins"));
    }

    #[test]
    fn what_ended_during_a_prompt_did_not_take_too_long() {
        // Nothing is read while a prompt is open, however long that takes.
        let chunks = vec![chunk("a", "", None), chunk("b", "", Some(0))];
        let mut running = Running::new(Request::Repo, Box::new(Chunks(chunks)), 0);
        assert_eq!(running.poll(10 * TIMEOUT_MS), Some(Ok("ab".into())));
    }

    /// How a change went for which `gh` failed with this output.
    fn failed(stdout: &str, stderr: &str) -> Outcome {
        let action = Action {
            method: "POST",
            path: "actions/runs/1/cancel".into(),
            body: None,
            run: Some(1),
            done: String::new(),
            already: String::new(),
            refused: String::new(),
            check: String::new(),
        };
        let chunks = vec![chunk(stdout, stderr, Some(1))];
        Running::new(action, Box::new(Chunks(chunks)), 0)
            .poll(0)
            .unwrap()
    }

    #[test]
    fn a_refusal_has_the_words_of_github() {
        let refused = |m: &str| Outcome::Refused(m.into());
        assert_eq!(
            failed(
                r#"{"message":"Cannot cancel a workflow run that is completed.","status":"409"}"#,
                "gh: something shorter (HTTP 409)\n"
            ),
            refused("Cannot cancel a workflow run that is completed.")
        );
        assert_eq!(
            failed("<html>", "gh: Not Found (HTTP 404)\n"),
            refused("Not Found")
        );
        let signed_out = failed(r#"{"message":"Bad credentials"}"#, "gh: Bad (HTTP 401)");
        assert!(matches!(signed_out, Outcome::Refused(m) if m.contains("gh auth login")));
        assert!(
            matches!(
                failed(
                    "",
                    "error connecting to api.github.com\ncheck your internet connection"
                ),
                Outcome::Refused(_)
            ),
            "it was never sent"
        );
    }

    #[test]
    fn without_an_answer_a_change_may_have_happened() {
        assert_eq!(failed("", "unexpected EOF"), Outcome::Unknown);
        assert_eq!(failed("", "gh: HTTP 502"), Outcome::Unknown);
        assert_eq!(failed("", "gh: Server Error (HTTP 502)"), Outcome::Unknown);
        let action = Action {
            method: "DELETE",
            path: String::new(),
            body: None,
            run: None,
            done: String::new(),
            already: String::new(),
            refused: String::new(),
            check: String::new(),
        };
        let mut stuck = Running::new(action, Box::new(Chunks(vec![])), 0);
        assert_eq!(stuck.poll(TIMEOUT_MS), None);
        assert_eq!(stuck.poll(TIMEOUT_MS + 1), Some(Outcome::Unknown));
    }

    #[test]
    fn a_log_that_is_too_long_is_shown_as_far_as_it_came() {
        struct TooLong(bool);
        impl Proc for TooLong {
            fn poll(&mut self) -> Result<Chunk, Error> {
                if std::mem::replace(&mut self.0, true) {
                    return Err(Error::Failed("process stdout exceeded 16 MiB limit".into()));
                }
                Ok(chunk("start", "", None))
            }
        }
        let ended = |request: Request| {
            let mut running = Running::new(request, Box::new(TooLong(false)), 0);
            (running.poll(0).unwrap(), running.cut)
        };
        let log = Request::Log {
            job: 1,
            old_gh: false,
        };
        assert_eq!(ended(log), (Ok("start".into()), true));
        assert!(
            ended(Request::Repo).0.is_err(),
            "half an answer is of no use"
        );
    }
}
