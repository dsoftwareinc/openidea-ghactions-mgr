## Unreleased

### 🚀 Features

- Jobs of reusable workflows are grouped, with a combined status. Groups with a failed or unfinished job start open.
  Select a group to list its jobs
- Runs are listed in two lines: number and title, then workflow and branch. The tooltip has the status, event, duration
  and age
- Log viewer in the editor area: double-click a job or step, press Enter on it, or choose *Open Log*. It has the log's
  colors, folding groups, search (Ctrl+F or ⌘F), next and previous error (F2, Shift+F2), timestamps and line wrapping
- Copy a step or the whole log, and save the complete log to a file. Copying needs the new optional permission
  *clipboard*
- Logs over 16 MB show their first part instead of nothing
- *Sort by status* puts running, waiting and failed jobs first
- *Download…* unpacks an artifact into a new folder where you choose, and can be cancelled. The browser's download is in
  the right-click menu
- The details of a job have its runner group, attempt, branch and commit, and those of a run its number of artifacts.
  Times are in your time zone, with their age

### 🐛 Bug fixes

- Job logs load again with `gh` 2.97.0 and later, which refused to print logs with colors (#1)

### 🧰 Maintenance

- The plugin's page in the marketplace has an overview, with a link to sponsor its development

## v0.2.0

### 🚀 Features

- A tab per repository, for projects with several
- Filters by workflow, branch, actor, status and event, kept for each repository
- The list now starts with the runs of the current branch, and follows checkouts. The setting *Runs to list in a
  repository that has no filter of its own yet* brings back all runs
- Selecting a run lists its jobs on the right, with tabs for its artifacts and details. A job opens below them
- *Artifacts* tab: name, size and expiry of a run's artifacts. *Download* fetches one with the browser
- *Annotations* tab of a job: errors first, and a click opens the file at the line
- The log is one list of steps that open and close, with the failed one open and errors in color
- The icons of GitHub Actions Manager for JetBrains IDEs

## v0.1.0

First release.

### 🚀 Features

- *GitHub Actions* tool window (Ctrl+Alt+G) with the repository's workflow runs, their jobs and steps as a tree, showing
  status, branch, event, duration and age
- Logs split by step: a job opens on its failed step, with its full log and details beside it
- Refreshes by itself while the tool window is on screen. The interval and the number of runs are settings
- Open a run, a job or the repository's Actions page on GitHub
- Uses the GitHub CLI (`gh`) and its sign-in, so the plugin never sees a token
