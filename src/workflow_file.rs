//! Which files of a repository GitHub Actions reads.

/// What a file is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the first feature that reads these files uses it")
)]
pub enum Kind {
    Workflow,
    /// An action that the repository keeps for its own workflows.
    Action,
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the first feature that reads these files uses it")
)]
impl Kind {
    /// Of the file at `path`, from the root of its repository.
    pub fn of(path: &str) -> Option<Self> {
        let (name, extension) = path.strip_prefix(".github/")?.rsplit_once('.')?;
        if !matches!(extension, "yml" | "yaml") {
            return None;
        }
        match name.split('/').collect::<Vec<_>>()[..] {
            ["workflows", file] if !file.is_empty() => Some(Self::Workflow),
            ["actions", folder, "action"] if !folder.is_empty() => Some(Self::Action),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_workflows_and_actions_by_their_place() {
        for path in [".github/workflows/ci.yml", ".github/workflows/a b.yaml"] {
            assert_eq!(Kind::of(path), Some(Kind::Workflow), "{path}");
        }
        for path in [
            ".github/actions/setup/action.yml",
            ".github/actions/setup/action.yaml",
        ] {
            assert_eq!(Kind::of(path), Some(Kind::Action), "{path}");
        }
        for path in [
            "ci.yml",
            ".github/dependabot.yml",
            ".github/workflows/readme.md",
            ".github/workflows/.yml",
            ".github/workflows/old/ci.yml",
            "sub/.github/workflows/ci.yml",
            ".github/actions/action.yml",
            ".github/actions/setup/other.yml",
            ".github/actions/a/b/action.yml",
        ] {
            assert_eq!(Kind::of(path), None, "{path}");
        }
    }
}
