//! Talks to GitHub through the `gh` CLI, without waiting for it: a request is a `gh` process left running, read each
//! time a timer fires. A call into a plugin may take 5 seconds at most, and a slow network must not reach that.

use openidea_plugin::Error;
use openidea_plugin::host::{self, Child, Chunk, Command, ProcessOptions, Project};

use crate::filter::{Field, Query};
use crate::model::{Millis, Repo};

/// The largest log read. The IDE gives a plugin 256 MiB of memory in all.
const MAX_OUTPUT_BYTES: u32 = 16 << 20;
/// A `gh` that takes longer is given up on.
const TIMEOUT_MS: Millis = 120_000;

const RUN_FIELDS: &str = ".workflow_runs[] | {id, name, display_title, status, conclusion, event, head_branch, \
     head_sha, run_number, run_attempt, run_started_at, updated_at, html_url, actor: .actor.login}";
const ARTIFACT_FIELDS: &str = ".artifacts[] | {id, name, size_in_bytes, expired, expires_at}";
const ANNOTATION_FIELDS: &str = ".[] | {annotation_level, title, message, path, start_line}";
const JOB_FIELDS: &str = ".jobs[] | {id, name, status, conclusion, started_at, completed_at, html_url, runner_name, \
     labels, steps: [(.steps // [])[] | {number, name, status, conclusion, started_at, completed_at}]}";

const WORKFLOW_FIELDS: &str = ".workflows[] | {id, name}";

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
            | (Self::Log { job: a }, Self::Log { job: b }) => a == b,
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
            Self::Jobs { run, .. } => {
                all(format!("actions/runs/{run}/jobs?per_page=100"), JOB_FIELDS)
            }
            Self::Artifacts { run, .. } => all(
                format!("actions/runs/{run}/artifacts?per_page=100"),
                ARTIFACT_FIELDS,
            ),
            // GitHub gives a job's check run the job's id.
            Self::Annotations { job } => all(
                format!("check-runs/{job}/annotations?per_page=100"),
                ANNOTATION_FIELDS,
            ),
            Self::Log { job } => api(format!("actions/jobs/{job}/logs")),
        }
    }
}

/// A process left running.
pub trait Proc {
    fn poll(&mut self) -> Result<Chunk, Error>;
}

pub trait Spawner {
    /// Starts `gh` in the project's folder, or for the clone in another one.
    fn spawn(
        &self,
        args: &[String],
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
        Ok(Box::new(child))
    }
}

/// A request under way.
pub struct Running {
    pub request: Request,
    proc: Box<dyn Proc>,
    started: Millis,
    stdout: String,
    stderr: String,
}

impl Running {
    pub fn new(request: Request, proc: Box<dyn Proc>, now: Millis) -> Self {
        Self {
            request,
            proc,
            started: now,
            stdout: String::new(),
            stderr: String::new(),
        }
    }

    /// Reads what `gh` printed so far: its whole output, or why it failed, once it ended.
    pub fn poll(&mut self, now: Millis) -> Option<Result<String, String>> {
        loop {
            let chunk = match self.proc.poll() {
                Ok(chunk) => chunk,
                Err(e) => return Some(Err(host_error(&e))),
            };
            let quiet = chunk.stdout.is_empty() && chunk.stderr.is_empty();
            self.stdout.push_str(&chunk.stdout);
            self.stderr.push_str(&chunk.stderr);
            match chunk.status {
                Some(0) => return Some(Ok(std::mem::take(&mut self.stdout))),
                Some(_) => return Some(Err(gh_error(&self.stderr))),
                None if !quiet => {}
                None if now - self.started > TIMEOUT_MS => {
                    return Some(Err("gh took too long to answer.".into()));
                }
                None => return None,
            }
        }
    }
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

/// What `gh` printed when it failed, and what to do about it.
fn gh_error(stderr: &str) -> String {
    let says = |s: &str| stderr.contains(s);
    if says("gh auth login") || says("HTTP 401") {
        "gh is not signed in to GitHub. Run “gh auth login” in a terminal, then refresh.".into()
    } else if says("no git remotes")
        || says("not a git repository")
        || says("none of the git remotes")
    {
        "This project has no git remote on GitHub.".into()
    } else if says("rate limit") {
        "GitHub's API rate limit is reached. Try again later.".into()
    } else {
        let message = stderr.trim();
        if message.is_empty() {
            "gh failed without saying why.".into()
        } else {
            message.chars().take(500).collect()
        }
    }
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
            Request::Log { job: 5 }.args(Some(&repo)),
            [
                "api",
                "--hostname",
                "ghe.example.com",
                "repos/o/r/actions/jobs/5/logs"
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
}
