//! The page in the tool window (`page.html`): the IDE's own lists take neither our icons nor a list beside a list.
//!
//! The IDE runs it in a sandbox without network. It gets `Session::state` and `Session::take_log`, and answers with a
//! [`Message`].

use openidea_plugin::Error;
use serde::Deserialize;

use crate::filter::{Field, Filter};

const HTML: &str = include_str!("page.html");

macro_rules! icons {
    ($($name:literal),+ $(,)?) => {
        [$(($name, include_str!(concat!("../icons/", $name, ".svg")))),+]
    };
}

const ICONS: [(&str, &str); 12] = icons![
    "artifact",
    "cancelled",
    "checkmark",
    "error",
    "in-progress",
    "info",
    "review",
    "review_dark",
    "skipped",
    "warning",
    "watch",
    "x",
];

/// What the user did in the page.
#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum Message {
    /// The page was loaded, and shows nothing yet.
    Ready,
    /// List other runs.
    Filter {
        filter: Filter,
    },
    /// Send what a filter offers: its menu was opened.
    Values {
        field: Field,
    },
    /// Show another repository, by its address.
    Repo {
        id: String,
    },
    Run {
        id: u64,
    },
    Job {
        id: u64,
    },
    /// Show the jobs of a group.
    Group {
        key: String,
    },
    /// Open or fold a group of jobs.
    Fold {
        key: String,
        open: bool,
    },
    /// Order the jobs, of every run.
    Sort {
        by_status: bool,
    },
    /// Open the log viewer on a job or step.
    View {
        key: String,
    },
    /// Open something on GitHub.
    Open {
        key: String,
    },
    /// Download an artifact into a folder that the user picks.
    Download {
        key: String,
    },
    /// Stop downloading an artifact.
    Cancel {
        key: String,
    },
    /// Open the file that an annotation of the selected job is about.
    Annotation {
        index: usize,
    },
}

impl Message {
    pub fn parse(text: &str) -> Result<Self, Error> {
        serde_json::from_str(text).map_err(|e| Error::Invalid(e.to_string()))
    }
}

/// The pictures by name, without what may come before them: comments and a document type.
pub fn icons() -> serde_json::Value {
    ICONS
        .iter()
        .map(|(name, svg)| (name.to_string(), &svg[svg.find("<svg").unwrap_or(0)..]))
        .collect()
}

/// The page for the project at `root`: it ignores what is sent for another one.
pub fn html(root: &str) -> String {
    let data = serde_json::json!({"root": root, "icons": icons()});
    HTML.replace("\"{{DATA}}\"", &data.to_string().replace('<', "\\u003c"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_folder_cannot_end_the_script() {
        let html = html("/tmp/</script><b>");
        assert_eq!(html.matches("</script>").count(), 1);
        assert!(!html.contains("{{DATA}}"));
    }

    #[test]
    fn every_state_has_its_icon() {
        use crate::model::State::*;
        for state in [
            Queued, Running, Waiting, Success, Failure, Cancelled, Skipped,
        ] {
            assert!(ICONS.iter().any(|(name, _)| *name == state.icon()));
        }
    }

    #[test]
    fn reads_messages() {
        let parse = |text| Message::parse(text).ok();
        assert_eq!(parse(r#"{"op":"ready"}"#), Some(Message::Ready));
        assert_eq!(
            parse(r#"{"op":"run","id":5}"#),
            Some(Message::Run { id: 5 })
        );
        assert_eq!(parse(r#"{"op":"run","id":"5"}"#), None);
        assert_eq!(parse("{}"), None);
    }
}
