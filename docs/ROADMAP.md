# Roadmap

Every feature in the readme of
[GitHub Actions Manager for JetBrains IDEs](https://github.com/dsoftwareinc/ghactions-manager), how it can be built on
OpenIDEA, and in which order. Written for plugin API 1.25 (OpenIDEA 0.1.62).

## Differences that shape the plan

- **No paid licences.** OpenIDEA's marketplace has no payment or licence mechanism, and its registry only lists plugins
  built from public, open-source code. The free/licensed split of the JetBrains plugin has no equivalent, so this plan
  leaves it out. *To decide: which licensed features to offer here at all.*
- **`gh` does the hard parts**: sign-in, tokens, proxies, Enterprise servers and encrypting secrets.
- **Panes are plain text.** The declarative log pane has no colours, folding, or jump to the next error. A log like the
  JetBrains one needs a web page (phase 2).
- **Dialogs** are either a chain of simple prompts or a web page from the package.

## Phase 1: watch (done, 0.1.0)

Runs → jobs → steps tree, logs by step, failed step first, details of runs and jobs, automatic refresh while visible,
open on GitHub, settings for the refresh interval and number of runs.

## Phase 2: complete the viewer (0.2)

| Feature | How | Notes |
|---|---|---|
| Filters: branch, actor, event, status, workflow | Query parameters of `actions/runs`; toolbar button with `host::pick`; kept in `storage` | |
| *Current branch* filter that follows checkouts | `vcs.read`, `events`, `vcs-changed` event | New permissions |
| Older runs | A “Load more” item at the end of the tree; `page=` | |
| Matrix and reusable-workflow jobs grouped | Split job names on ` / ` and `(…)`, an extra tree level with a combined status | Port the JetBrains grouping |
| Log viewer: colours, folding, search, soft-wrap, next error, timestamps | A `webTabs` page in the editor area, fed with `post_tab_message`; the text pane stays as the quick look | The largest item of this phase. Keep ANSI codes and timestamps in `joblog.rs` |
| Copy or save the full log | `clipboard`; `openidea.saveFile` from the web page | |
| One tab per repository | `Project::vcs_roots`; a repository level at the top of the tree when there are several | |
| Hover details | Not available for tree items; the details pane has them | |

## Phase 3: act on runs (0.3)

All are `viewItem.context` commands, confirmed with `host::confirm` when they can't be undone. The readme's
“read-only” statement about `process:gh` changes with this phase.

| Feature | How |
|---|---|
| Re-run all, failed jobs, one job; with debug logging | `POST runs/{id}/rerun`, `rerun-failed-jobs`, `jobs/{id}/rerun` with `enable_debug_logging` |
| Cancel a run, or every unfinished run of a branch | `POST runs/{id}/cancel` |
| Delete a run | `DELETE runs/{id}` |
| Disable and enable a workflow | `PUT workflows/{id}/disable`, `enable` |
| Dispatch a workflow with inputs, on a branch or tag | A `dialogs` page with a control per input type; `POST workflows/{id}/dispatches`; last values in `storage`. Needs a YAML parser for the inputs |
| Approve or reject deployments | `runs/{id}/pending_deployments`; `pick_many`, then a comment with `input` |
| Artifacts: list and download | `runs/{id}/artifacts`; `pick_directory`, then `gh run download` in a task with cancel |
| Annotations, with jump to the line | `check-runs/{job}/annotations` as items under the job; `host::open_location` on activation |

## Phase 4: stay informed (0.4)

| Feature | How | Notes |
|---|---|---|
| Notification when a run of your branch fails, or all runs of a push pass | `notify_project` with an action that opens the failed step | Needs to run without the tool window: `on-schedule` activation |
| CI status of the branch in the status bar | `set_window_status_item_menu` | Shares that polling |
| Badge on the tool window | `set_view_badge` with the number of failed runs | |
| Runs of a commit, from the Git log | The runs API's `head_sha` filter | Check first that the Git log menu takes plugin commands in the targeted API |
| Pull request of a run | `pull_requests` of the run; `open_url` | Opening it in the IDE, and going from a pull request to its runs, have no plugin API |

## Phase 5: workflow files (0.5)

Editor `providers` for YAML files under `.github/workflows`. They have 50 ms to answer, so versions are looked up in the
background and cached in `storage`.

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

Phases 2 and 3 give the most: the log viewer, filters, re-run and dispatch are what people open the browser for. Phase 4
is small and can go before the dispatch dialog. Publish 0.1 first if a listing and early feedback matter more than
features.
