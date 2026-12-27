# GitHub Actions Manager for OpenIDEA

[![Downloads](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2Fdsoftwareinc%2Fopenidea-ghactions-mgr%2Fbadges%2Fdownloads.json)](https://github.com/dsoftwareinc/openidea-ghactions-mgr/releases)

Watch your GitHub Actions workflow runs, browse their jobs and steps, and read their logs without leaving
[OpenIDEA](https://openidea.sh). The sibling of
[GitHub Actions Manager for JetBrains IDEs](https://github.com/dsoftwareinc/ghactions-manager).

![Select a failed run, sort its jobs by status, and read the failed step's log, annotations and details](docs/images/jobs-and-logs.gif)

## What it does

- **Runs on the left, the selected run on the right** in the *GitHub Actions* tool window (<kbd>Ctrl+Alt+G</kbd>): its
  jobs, artifacts and details. A run has two lines, with its number, title, workflow and branch. Its tooltip adds the
  status, event, duration and age.
- **A tab per repository** when the project has several: every GitHub remote of every Git repository in it, with
  submodules last.
- **Filters** by workflow, branch, actor, status and event. The list starts with the runs of the branch you are on, and
  follows when you check out another one. Each repository keeps its last filter. A setting picks the first one.
- **Jobs of reusable workflows in groups**, each with the combined status of its jobs. *Sort by status* puts running,
  waiting and failed jobs first.
- **Logs split by step**: select a job for its log, with the failed step open.
- **A log viewer in the editor area**: double-click a job or step. It has the log's colors, folding, search, next and
  previous error (<kbd>F2</kbd>, <kbd>Shift+F2</kbd>), timestamps and line wrapping. Copy a step or the whole log, or save
  it to a file.
- **Annotations** of a job, errors first. Click one to open the file at its line.
- **Artifacts** of a run, with size and expiry. *Download…* unpacks one into a new folder, named after the artifact and
  the run's number, in the folder you pick. *Download with Browser* in its right-click menu gets the zip.
- **Refreshes on its own** every 30 seconds while the tool window is on screen. Finished runs are not asked for again.
- **Open on GitHub** from the right-click menu of a run, job or step.
- **GitHub Enterprise Server** works when `gh` is signed in to it.

What comes next is in [docs/ROADMAP.md](docs/ROADMAP.md).

## See it in action

### Filter the runs

Pick a workflow, then only its failed runs.

![Search the workflow filter for "plan", pick a workflow, then set the status filter to Failure](docs/images/filters.gif)

### Read a log in the editor area

Double-click a job, jump to its error, unfold a group, turn on timestamps, and search.

![Open a job's log in the editor area, go to the next error, unfold a group, show timestamps and find text](docs/images/log-viewer.gif)

### Switch repositories, and look at a run's artifacts

Each repository of the project has a tab. A run lists its artifacts and details next to its jobs.

![Switch to another repository's tab, select a run, and open its artifacts and details](docs/images/repositories-and-artifacts.gif)

## Requirements

- OpenIDEA 0.1.62 or later (plugin API 1.25).
- The [GitHub CLI](https://cli.github.com) (`gh`), signed in with `gh auth login`. In a remote project it is the `gh` of
  the remote machine.

## Permissions

| Capability     | Why                                                                                              |
|----------------|--------------------------------------------------------------------------------------------------|
| `process:gh`   | Reads runs, jobs, logs, artifact lists, annotations, and the names of workflows, branches and collaborators for the filters, with your `gh` sign-in. It only runs `gh repo view`, read-only `gh api` requests, and `gh run download` for an artifact you download, which writes to the folder you pick. Nothing on GitHub is changed. The plugin never sees your token. |
| `project.read` | Finds the project's folder, so that `gh` can tell which repository it belongs to, and opens the files that annotations are about. |
| `vcs.read`     | Optional. Finds the project's Git repositories and their remotes, for a tab per repository, and the current branch. Without it, only the repository of the project's folder is shown, with all its runs. |
| `events`       | Optional. Notices a checkout, and a new clone or remote. Without it, they show up after a refresh. |
| `storage`      | Optional. Remembers the repository you looked at last, each repository's filter, the folder of your last download, and how you like to read logs. |
| `clipboard`    | Optional. Copies a log, or a step of it, when you click *Copy* in the log viewer. |

## Limits

- GitHub serves a job's log only once the job has finished. A running job shows its steps' progress.
- In a remote project, artifacts are downloaded on the remote machine, but OpenIDEA's dialog shows the folders of yours.
  Pick one whose path is right on the remote machine, or use *Download with Browser*.
- The tool window shows the last 3 MB of a longer log, the log viewer all of it. Of logs over 16 MB only the first part
  is loaded, and they can't be saved: open those on GitHub.

## Development

See [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) to build, try and publish the plugin.

## Sponsor

The plugin is free and open source. If it saves you time, please consider
[becoming a sponsor](https://github.com/sponsors/cunla): it supports its development.

## License

[BSD 3-Clause](LICENSE). `icons/checkmark.svg` is by JetBrains s.r.o., under the Apache License 2.0.
