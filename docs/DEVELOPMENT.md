# Development

An OpenIDEA plugin is a WebAssembly component (target `wasm32-wasip2`) with a `plugin.toml`. This one is written in
Rust on OpenIDEA's SDK. References: [plugin docs](https://openidea.sh/plugins),
[full guide](https://github.com/l0ng-ai/openidea/blob/main/plugins/README.md).

## Layout

| File                 | What                                                                                     |
|----------------------|------------------------------------------------------------------------------------------|
| `plugin.toml`        | Manifest: tool window, commands, shortcut, permissions                                    |
| `src/lib.rs`         | The IDE's calls: drawing, clicks, commands, timers                                        |
| `src/session.rs`     | What is known about a project's repository, and what the page gets of it                  |
| `src/repos.rs`       | Finds the project's repositories on GitHub                                                |
| `src/filter.rs`      | Which runs to list, and what that asks GitHub for                                         |
| `src/page.html`      | The page in the tool window. `src/page.rs` adds the icons and reads its messages          |
| `web/log.html`       | The page of the log viewer, in the editor area. `src/viewer.rs` reads its messages        |
| `icons/`             | From the JetBrains plugin; `cancelled`, `warning`, `error`, `info`, `artifact` are drawn here |
| `src/gh.rs`          | `gh` requests, run in the background                                                      |
| `src/jobs.rs`        | A run's jobs as a tree of groups                                                          |
| `src/joblog.rs`      | Splits a job's log into steps (ported from `gh-actions-manager`)                          |
| `src/model.rs`       | Runs, jobs, steps, times                                                                  |
| `src/tests.rs`       | Drives the plugin like the IDE does, with a fake `gh`                                     |

Things about the platform that shape the code:

- A call into the plugin may take 5 seconds, so nothing waits for `gh`. Requests are processes left running, and a
  250 ms timer reads them.
- The IDE drops an idle plugin after 5 minutes. Everything in memory can be loaded again.
- The IDE doesn't tell when a tool window is hidden; it stops drawing it. Automatic refresh stops when nothing was drawn
  since the last one.

## Build and test

Install Rust with [rustup](https://rustup.rs) first. If `cargo` isn't found afterwards, open a new terminal or run
`source ~/.cargo/env`.

```sh
rustup target add wasm32-wasip2
cargo test
GHA_TEST_REPO_DIR=/path/to/a/clone cargo test live -- --ignored --nocapture   # the real gh
```

Packaging needs the `openidea-plugin` tool. OpenIDEA releases have it for Linux x64; elsewhere, build it (10 minutes or
more):

```sh
cargo install --locked --git https://github.com/l0ng-ai/openidea --tag v0.1.62 ide-host --bin openidea-plugin
openidea-plugin build     # makes dist/plugin.wasm and checks the package
```

## Try it in the IDE

### With an unsigned package

This works everywhere, also when the code is on another machine than OpenIDEA. The package isn't tied to a system: one
built on Linux installs on a Mac.

```sh
openidea-plugin build && openidea-plugin pack .     # makes dsoftware.ghactions-manager-<version>.oiplugin
```

Without `--key`, the package is unsigned. OpenIDEA installs that from a file, with a warning. It refuses a signed one
with `unknown publisher "dsoftware"` until the registry lists the publisher, so don't test with the package of a
release before that.

1. Copy the `.oiplugin` file to the computer OpenIDEA runs on, if it isn't there.
2. **Settings › Plugins › ⚙ › Install Plugin from Package File…**. (*Install Plugin from Disk…* only takes folders.)
3. Accept the warning, and allow the permissions.

With a remote project, plugins are installed on the desktop, which sends them to the server.

### With a linked folder

Faster when the code is on the computer OpenIDEA runs on: `openidea-plugin link`, then allow the permissions in
**Settings › Plugins**. After each `openidea-plugin build`, run **Reload Plugins**.

## Publish

The marketplace is fed by the [openidea-plugins](https://github.com/l0ng-ai/openidea-plugins) registry.

1. Once: `openidea-plugin keygen dsoftware.key`. Keep that file secret and backed up. It is ignored by git.
2. Set the version in `plugin.toml` and `Cargo.toml`, then
   `openidea-plugin build && openidea-plugin pack . --key dsoftware.key --publisher dsoftware`.
3. Attach the `.oiplugin` to a GitHub release of this repository, and take its SHA-256.
4. Open a pull request on the registry with `publishers/dsoftware.toml` (the first time) and
   `plugins/dsoftware.ghactions-manager.toml`, which names the package's URL and SHA-256.

A maintainer reviews new publishers and plugins. The rules that matter here: the source must be public under an
open-source licence, the package must be built from it, and the README must explain `process:gh`. The plugin's id can't
change after publishing.
