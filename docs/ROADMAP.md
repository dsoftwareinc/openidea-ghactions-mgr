# Roadmap

Every feature in the readme of
[GitHub Actions Manager for JetBrains IDEs](https://github.com/dsoftwareinc/ghactions-manager), how it can be built on
OpenIDEA, and in which order. Written for plugin API 1.25 (OpenIDEA 0.1.62).

**Now:** 0.2.0 is released and listed in OpenIDEA's marketplace. Phase 1 is done and phase 2 in part.

| Version | State | What it has |
|---|---|---|
| 0.1.0 | Released 2026-12-23 | Phase 1 |
| 0.2.0 | Released 2026-12-23 | The first part of phase 2 |
| Next | Unreleased, on `main` | More of phase 2: jobs in groups. Groundwork for phases 3 and 5, which nothing in the plugin uses yet, and an overview for the marketplace |

## Differences that shape the plan

- **No paid licences.** OpenIDEA's marketplace has no payment or licence mechanism, and its registry only lists plugins
  built from public, open-source code. The free/licensed split of the JetBrains plugin has no equivalent, so this plan
  leaves it out. *To decide: which licensed features to offer here at all.*
- **`gh` does the hard parts**: sign-in, tokens, proxies, Enterprise servers and encrypting secrets.
- **The tool window is a web page** since 0.2.0: the IDE's own lists take only its icons, and its detail pane only text.
- **A tab per repository** is part of that page: the IDE can't add tabs for what is found at run time.
- **Dialogs** are either a chain of simple prompts or a web page from the package.

## Phase 1: watch (released, 0.1.0)

Runs → jobs → steps tree, logs by step, failed step first, details of runs and jobs, automatic refresh while visible,
open on GitHub, settings for the refresh interval and number of runs.

## Phase 2: complete the viewer (released in part, 0.2.0)

Released in 0.2.0:

- A tab per repository
- Filters by workflow, branch, actor, status and event, starting with the current branch
- The selected run's jobs, artifacts and details in tabs, and the selected job's log, annotations and details below them
- The log as one list of steps that open and close, with errors in color and long lines wrapped

Unreleased:

- Jobs of reusable workflows grouped by the ` / ` in their names, with a combined status per group. As in the JetBrains
  plugin, matrix jobs like `test (3.12)` aren't grouped by their values
- Jobs sorted by status on request

Still to do:

| Feature | How | Notes |
|---|---|---|
| Older runs | A “Load more” item at the end of the list; `page=` | Until then, the setting for the number of runs goes up to 100 |
| Log viewer: the log's own colors, search, next error, timestamps | In the *Log* tab, or a `webTabs` page in the editor area for more room | The largest item of this phase. `joblog.rs` drops ANSI codes and timestamps today |
| Copy or save the full log | `clipboard`; `openidea.saveFile` from the web page | |
| More details of a job: runner group, attempt, branch and commit | More fields in the jobs request | |

## Phase 3: act on runs (groundwork unreleased, 0.3)

Most go in the right-click menus of the page's runs and jobs, confirmed with `host::confirm` when they can't be undone.
The readme's “read-only” statement about `process:gh` changes with this phase.

Unreleased: requests that change something on GitHub can be sent. They go ahead of the others and are never retried, the
user is told how they went, and the runs are read again after them. No feature uses this yet.

Still to do:

| Feature | How |
|---|---|
| Re-run all, failed jobs, one job; with debug logging | `POST runs/{id}/rerun`, `rerun-failed-jobs`, `jobs/{id}/rerun` with `enable_debug_logging` |
| Cancel a run, or every unfinished run of a branch | `POST runs/{id}/cancel` |
| Delete a run | `DELETE runs/{id}` |
| Disable and enable a workflow | `PUT workflows/{id}/disable`, `enable` |
| Dispatch a workflow with inputs, on a branch or tag | A `dialogs` page with a control per input type; `POST workflows/{id}/dispatches`; last values in `storage`. Needs a YAML parser for the inputs |
| Approve or reject deployments | `runs/{id}/pending_deployments`; `pick_many`, then a comment with `input` |
| Artifacts: download into a folder (0.2.0 lists them, and downloads with the browser) | `pick_directory`, then `gh run download` in a task with cancel |

## Phase 4: stay informed (0.4)

| Feature | How | Notes |
|---|---|---|
| Notification when a run of your branch fails, or all runs of a push pass | `notify_project` with an action that opens the failed step | Needs to run without the tool window: `on-schedule` activation |
| CI status of the branch in the status bar | `set_window_status_item_menu` | Shares that polling |
| Badge on the tool window | `set_view_badge` with the number of failed runs | |
| Runs of a commit, from the Git log | The runs API's `head_sha` filter | Check first that the Git log menu takes plugin commands in the targeted API |
| Pull request of a run | `pull_requests` of the run; `open_url` | Opening it in the IDE, and going from a pull request to its runs, have no plugin API |

## Phase 5: workflow files (groundwork unreleased, 0.5)

Editor `providers` for YAML files under `.github/workflows`. They have 50 ms to answer, so versions are looked up in the
background and cached in `storage`.

Unreleased: workflow and action files are recognized by their path. No feature uses this yet.

Still to do:

| Feature | How |
|---|---|
| Outdated and unknown actions, with a quick-fix; pin to a SHA | Diagnostics and code actions. Port the version rules (`@v4` stays on v4) from `gh-actions-manager` |
| Update all actions in a file or the project | A command; `editor.write` for open files, `project.write` for others |
| Undefined secrets and variables | Diagnostics against the names from `gh secret list` and `gh variable list` |
| Navigate from `uses:` | Definition provider for local files; `open_url` for repositories |
| Run Workflow, Show Runs, Open on GitHub in the file | `gutter-actions` on `workflow_dispatch`, `editor.title` menu |
| Link to lines on GitHub | Low priority: the GitLink plugin in the marketplace does it |

## Phase 6: repository settings and dashboard (0.6 and later)

A `webTabs` page with a section for each, all over `gh api`.

| Feature | How |
|---|---|
| Secrets and variables, repository and organization | `gh secret set` encrypts on the machine; the value goes through standard input, never the arguments |
| Environments and their rules, deployments, caches | `environments`, `deployments`, `actions/caches` |
| Concurrency groups, runners, collaborators | The matching endpoints; organization ones need the `admin:org` scope (`gh auth refresh -s admin:org`) |
| Organization dashboard | Recently pushed repositories and their runs; mind the rate limit |

## Does not carry over

- Accounts per repository, custom tokens, proxy and certificate settings: `gh` handles them.
- Error reports as pre-filled GitHub issues: OpenIDEA has no hook for a plugin's crashes.
- Licence checks and trial.

## Suggested order

The rest of phase 2 and phase 3 give the most: the log viewer, re-run and dispatch are what people open the browser for.
Phase 4 is small and can go before the dispatch dialog.
