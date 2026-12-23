//! Which runs to list. GitHub does the filtering.

use openidea_plugin::RepositoryInfo;
use serde::{Deserialize, Serialize};

/// What the user chose, as the page sends it and as it is stored.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Filter {
    pub workflow: Option<Workflow>,
    pub branch: Option<Choice>,
    pub actor: Option<Choice>,
    /// A status or a conclusion: GitHub takes both here.
    pub status: Option<String>,
    pub event: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workflow {
    pub id: u64,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Choice {
    /// The branch that is checked out, or the user who is signed in.
    Own,
    Named(String),
}

/// The branch that is checked out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Head {
    /// Its name on GitHub.
    Branch(String),
    Detached,
    /// The IDE doesn't tell.
    Unknown,
}

impl Head {
    pub fn of(info: &RepositoryInfo) -> Self {
        let Some(branch) = &info.branch else {
            return Self::Detached;
        };
        // `origin/feature/x`: a remote's name may contain slashes too.
        let upstream = info.upstream.as_deref().and_then(|upstream| {
            let on = |(remote, _): &(String, String)| {
                upstream.strip_prefix(remote.as_str())?.strip_prefix('/')
            };
            info.remotes.iter().find_map(on)
        });
        Self::Branch(upstream.unwrap_or(branch).to_owned())
    }

    pub fn branch(&self) -> Option<&str> {
        match self {
            Self::Branch(name) => Some(name),
            _ => None,
        }
    }
}

/// What to ask GitHub for: a filter with the names of the branch and user that it stands for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    workflow: Option<u64>,
    parameters: Vec<(&'static str, String)>,
}

impl Query {
    pub fn is_all(&self) -> bool {
        *self == Self::default()
    }

    pub fn path(&self, count: u32) -> String {
        let mut path = match self.workflow {
            Some(id) => format!("actions/workflows/{id}/runs?per_page={count}"),
            None => format!("actions/runs?per_page={count}"),
        };
        for (name, value) in &self.parameters {
            path += &format!("&{name}={}", encode(value));
        }
        path
    }
}

fn encode(value: &str) -> String {
    let byte = |b: u8| match b {
        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
            char::from(b).to_string()
        }
        _ => format!("%{b:02X}"),
    };
    value.bytes().map(byte).collect()
}

impl Filter {
    /// The filter a repository starts with, by the name in the settings.
    pub fn initial(setting: Option<&str>, head: &Head) -> Self {
        let mut filter = Self::default();
        match setting {
            Some("all") => {}
            Some("started-by-me") => filter.actor = Some(Choice::Own),
            Some("in-progress") => filter.status = Some("in_progress".into()),
            _ if *head == Head::Unknown => {}
            _ => filter.branch = Some(Choice::Own),
        }
        filter
    }

    /// `None` as long as the signed-in user's name is needed and unknown.
    pub fn query(&self, head: &Head, login: Option<&str>) -> Option<Query> {
        let branch = match &self.branch {
            Some(Choice::Own) => head.branch(),
            Some(Choice::Named(name)) => Some(name.as_str()),
            None => None,
        };
        let actor = match &self.actor {
            Some(Choice::Own) => Some(login?),
            Some(Choice::Named(name)) => Some(name.as_str()),
            None => None,
        };
        let parameters = [
            ("branch", branch),
            ("actor", actor),
            ("status", self.status.as_deref()),
            ("event", self.event.as_deref()),
        ];
        Some(Query {
            workflow: self.workflow.as_ref().map(|w| w.id),
            parameters: parameters
                .into_iter()
                .filter_map(|(n, v)| Some((n, v?.to_owned())))
                .collect(),
        })
    }

    /// In words, for the status line.
    pub fn describe(&self, head: &Head) -> Vec<String> {
        let branch = self.branch.as_ref().map(|choice| match (choice, head) {
            (Choice::Named(name), _) | (Choice::Own, Head::Branch(name)) => {
                format!("branch: {name}")
            }
            (Choice::Own, Head::Detached) => "no branch checked out".into(),
            (Choice::Own, Head::Unknown) => {
                "current branch unknown: allow reading version control in Settings › Plugins".into()
            }
        });
        let actor = self.actor.as_ref().map(|choice| match choice {
            Choice::Own => "started by me".into(),
            Choice::Named(name) => format!("actor: {name}"),
        });
        [
            self.workflow
                .as_ref()
                .map(|w| format!("workflow: {}", w.name)),
            branch,
            actor,
            self.status.as_ref().map(|s| s.replace('_', " ")),
            self.event
                .as_ref()
                .map(|e| format!("event: {}", e.replace('_', " "))),
        ]
        .into_iter()
        .flatten()
        .collect()
    }
}

/// The filters whose values GitHub has to be asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Field {
    Workflow,
    Branch,
    Actor,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(branch: Option<&str>, upstream: Option<&str>) -> Head {
        Head::of(&RepositoryInfo {
            branch: branch.map(Into::into),
            upstream: upstream.map(Into::into),
            remotes: vec![
                ("origin".into(), String::new()),
                ("team/a".into(), String::new()),
            ],
            ..RepositoryInfo::default()
        })
    }

    #[test]
    fn the_branch_has_its_name_on_github() {
        assert_eq!(head(Some("x"), None).branch(), Some("x"));
        assert_eq!(
            head(Some("x"), Some("origin/feature/x")).branch(),
            Some("feature/x")
        );
        assert_eq!(head(Some("x"), Some("team/a/y")).branch(), Some("y"));
        assert_eq!(head(Some("x"), Some("local")).branch(), Some("x"));
        assert_eq!(head(None, None), Head::Detached);
    }

    #[test]
    fn every_field_is_asked_for() {
        let filter: Filter = serde_json::from_str(
            r#"{"workflow":{"id":5,"name":"CI"},"branch":{"named":"feat/a#b+c&d"},"actor":{"named":"bot[bot]"},"status":"failure","event":"push"}"#,
        )
        .unwrap();
        assert_eq!(
            filter.query(&Head::Unknown, None).unwrap().path(30),
            "actions/workflows/5/runs?per_page=30&branch=feat%2Fa%23b%2Bc%26d&actor=bot%5Bbot%5D&status=failure&event=push"
        );
        assert_eq!(
            filter.describe(&Head::Unknown).join(" · "),
            "workflow: CI · branch: feat/a#b+c&d · actor: bot[bot] · failure · event: push"
        );
        assert_eq!(
            serde_json::from_str::<Filter>(&serde_json::to_string(&filter).unwrap()).unwrap(),
            filter
        );
    }

    #[test]
    fn own_stands_for_the_branch_and_the_user() {
        let filter: Filter = serde_json::from_str(r#"{"branch":"own","actor":"own"}"#).unwrap();
        let main = Head::Branch("main".into());
        assert_eq!(filter.query(&main, None), None);
        assert_eq!(
            filter.query(&main, Some("me")).unwrap().path(1),
            "actions/runs?per_page=1&branch=main&actor=me"
        );
        assert_eq!(
            filter.query(&Head::Detached, Some("me")).unwrap().path(1),
            "actions/runs?per_page=1&actor=me"
        );
    }

    #[test]
    fn the_setting_picks_the_first_filter() {
        let main = Head::Branch("main".into());
        let query = |setting, head| {
            Filter::initial(setting, head)
                .query(head, Some("me"))
                .unwrap()
                .path(1)
        };
        assert_eq!(query(None, &main), "actions/runs?per_page=1&branch=main");
        assert_eq!(query(Some("current-branch"), &main), query(None, &main));
        assert_eq!(
            query(Some("started-by-me"), &main),
            "actions/runs?per_page=1&actor=me"
        );
        assert_eq!(
            query(Some("in-progress"), &main),
            "actions/runs?per_page=1&status=in_progress"
        );
        assert_eq!(query(Some("all"), &main), "actions/runs?per_page=1");
        assert_eq!(Filter::initial(None, &Head::Unknown), Filter::default());
    }
}
