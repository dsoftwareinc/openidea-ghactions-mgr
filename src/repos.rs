//! Which GitHub repositories a project has: one per remote on GitHub, of every Git repository in the project.

use openidea_plugin::RepositoryInfo;

use crate::model::Repo;

/// A repository to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// The folder of its clone.
    pub dir: String,
    /// `None` when only `gh` can tell: for GitHub Enterprise servers, and hosts renamed in the SSH settings.
    pub repo: Option<Repo>,
}

/// Sorted by name, with those inside another repository (submodules) last.
pub fn find(roots: &[RepositoryInfo]) -> Vec<Found> {
    let nested = |dir: &str| roots.iter().any(|r| inside(dir, &r.root).is_some());
    let mut found: Vec<Found> = Vec::new();
    for info in roots {
        let on_github: Vec<_> = info
            .remotes
            .iter()
            .filter_map(|(_, url)| on_github(url))
            .collect();
        let dir = &info.root;
        if on_github.is_empty() && !info.remotes.is_empty() {
            found.push(Found {
                dir: dir.clone(),
                repo: None,
            });
        }
        for repo in on_github {
            if !found
                .iter()
                .any(|f| f.repo.as_ref().is_some_and(|r| r.same(&repo)))
            {
                found.push(Found {
                    dir: dir.clone(),
                    repo: Some(repo),
                });
            }
        }
    }
    found.sort_by_cached_key(|f| {
        let path = f.repo.as_ref().map_or(&f.dir, |r| &r.name).to_lowercase();
        let name = path.rsplit('/').next().unwrap_or_default().to_owned();
        (nested(&f.dir), name, path)
    });
    found
}

/// The path of `path` below `dir`, if it is in there.
pub fn inside<'a>(path: &'a str, dir: &str) -> Option<&'a str> {
    let rest = path
        .strip_prefix(dir.trim_end_matches('/'))?
        .strip_prefix('/')?;
    (!rest.is_empty()).then_some(rest)
}

/// The repository of a remote on github.com: `https://host/owner/name.git`, `ssh://git@host:port/owner/name` or
/// `git@host:owner/name`.
fn on_github(remote: &str) -> Option<Repo> {
    let (host, path) = match remote.split_once("://") {
        Some((_, rest)) => rest.split_once('/')?,
        None => remote.split_once(':')?,
    };
    let host = host.rsplit('@').next()?;
    let host = host.split(':').next()?.to_ascii_lowercase();
    if !["github.com", "www.github.com", "ssh.github.com"].contains(&host.as_str()) {
        return None;
    }
    let path = path.trim_matches('/');
    let name = path.strip_suffix(".git").unwrap_or(path);
    let plain = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
            && !s.starts_with("..")
    };
    let (owner, repo) = name.split_once('/')?;
    (plain(owner) && plain(repo)).then(|| Repo {
        name: name.to_owned(),
        url: format!("https://github.com/{name}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(root: &str, remotes: &[&str]) -> RepositoryInfo {
        RepositoryInfo {
            root: root.into(),
            remotes: remotes
                .iter()
                .map(|url| ("origin".into(), url.to_string()))
                .collect(),
            ..RepositoryInfo::default()
        }
    }

    #[test]
    fn reads_the_ways_to_write_a_remote() {
        for url in [
            "https://github.com/o/r.git",
            "https://github.com/o/r/",
            "git@github.com:o/r.git",
            "ssh://git@github.com/o/r",
            "ssh://git@ssh.github.com:443/o/r.git",
            "https://GitHub.com/o/r",
        ] {
            assert_eq!(
                on_github(url).unwrap().url,
                "https://github.com/o/r",
                "{url}"
            );
        }
        for url in [
            "https://gitlab.com/o/r",
            "git@work:o/r.git",
            "/srv/git/r.git",
            "../r",
            "https://github.com/o",
            "https://github.com/o/r/x",
            "https://github.com/o/r?x=1",
            "https://github.com/../..",
        ] {
            assert_eq!(on_github(url), None, "{url}");
        }
    }

    #[test]
    fn finds_every_repository_once_with_submodules_last() {
        let found = find(&[
            info(
                "/p",
                &["https://github.com/o/web", "git@github.com:Me/web.git"],
            ),
            info("/p/lib", &["https://github.com/a/lib"]),
            info("/p/web-again", &["https://github.com/O/Web.git"]),
            info("/p/ghe", &["https://ghe.example.com/o/r"]),
            info("/p/local", &[]),
            info("/pq", &["https://github.com/b/b"]),
        ]);
        let names: Vec<_> = found
            .iter()
            .map(|f| f.repo.as_ref().map_or(f.dir.as_str(), |r| &r.name))
            .collect();
        assert_eq!(names, ["b/b", "Me/web", "o/web", "/p/ghe", "a/lib"]);
    }
}
