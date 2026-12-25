//! The log viewer: a tab in the editor area for each job, whose page is `web/log.html`.
//!
//! The IDE drops an idle plugin while its tabs stay open. So each message says which job of which repository it is
//! about, and the page asks again for what it got no answer to.

use openidea_plugin::Error;
use openidea_plugin::host;
use openidea_plugin::views::TabBadge;
use serde::{Deserialize, Serialize};

use crate::model::State;

/// The tab in `plugin.toml`. A job's tab has the job's id as its key.
pub const TAB: &str = "log";
/// The IDE cuts a longer text without saying so.
pub const MAX_COPIED_BYTES: usize = 1 << 20;
const PREFERENCES: &str = "log-viewer";

/// What the page does or asks for.
#[derive(Debug, PartialEq, Deserialize)]
pub struct Message {
    /// The address of the repository.
    pub repo: String,
    #[serde(flatten)]
    pub op: Op,
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum Op {
    /// The page was loaded, or waits for long: tell it about the job.
    Ready,
    /// The job isn't done: look whether it is now.
    Look,
    /// Try to load the log again.
    Again,
    /// Send lines of a step, from this place on.
    Step {
        n: u32,
        from: usize,
    },
    /// Send GitHub's text, from this place on.
    Raw {
        from: usize,
    },
    /// Copy a step, or the whole log.
    Copy {
        n: Option<u32>,
    },
    /// Open the job or a step of it on GitHub.
    Open {
        n: Option<u32>,
    },
    /// Open a link in the log.
    Url {
        url: String,
    },
    Preferences(Preferences),
}

impl Message {
    pub fn parse(text: &str) -> Result<Self, Error> {
        serde_json::from_str(text).map_err(|e| Error::Invalid(e.to_string()))
    }
}

/// How the user likes to read logs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Preferences {
    pub wrap: bool,
    pub times: bool,
}

impl Preferences {
    pub fn stored() -> Self {
        let stored = host::storage::get(PREFERENCES).ok().flatten();
        stored
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or(Self {
                wrap: true,
                times: false,
            })
    }

    /// Without the permission they are forgotten when the tab is closed.
    pub fn store(self) {
        if let Ok(text) = serde_json::to_string(&self) {
            let _ = host::storage::set(PREFERENCES, &text);
        }
    }
}

/// The dot in the tab's title.
pub fn badge(state: State) -> TabBadge {
    match state {
        State::Failure => TabBadge::Danger,
        State::Success => TabBadge::Success,
        State::Running => TabBadge::Accent,
        State::Waiting => TabBadge::Warning,
        State::Queued | State::Cancelled | State::Skipped => TabBadge::Neutral,
    }
}

/// A job's name as a tab's title, for which the IDE has rules.
pub fn title(name: &str) -> String {
    let name: String = name.chars().filter(|c| !c.is_control()).collect();
    match name.trim() {
        "" => "Log".into(),
        name => name[..name.floor_char_boundary(200)].to_owned(),
    }
}

/// Logs are written by anyone, so their links only lead to web pages.
pub fn is_web_link(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}
