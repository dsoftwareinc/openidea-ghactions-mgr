## v0.1.0

First release.

### 🚀 Features

- *GitHub Actions* tool window (Ctrl+Alt+G) with the repository's workflow runs, their jobs and steps as a tree, showing
  status, branch, event, duration and age
- Logs split by step: a job opens on its failed step, with its full log and details beside it
- Refreshes by itself while the tool window is on screen. The interval and the number of runs are settings
- Open a run, a job or the repository's Actions page on GitHub
- Uses the GitHub CLI (`gh`) and its sign-in, so the plugin never sees a token
