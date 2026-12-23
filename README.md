# tarmac

Code shared by the uijig apps: [Starboard](https://github.com/c65llc/starboard),
[Gantry](https://github.com/c65llc/gantry) and
[Airframe](https://github.com/c65llc/airframe). A fix made here is made once,
then each app picks it up by moving its pin.

| Path | What it holds | Who uses it |
| --- | --- | --- |
| `rust/tarmac-desktop` | The desktop shell's shared Rust: the updater (`update`), the menu bar (`menu`), the app-wide Git access setting (`git_access`), the versions the app keeps of a project's files (`history`), what git has of them (`project_git`), both behind one door for the apps (`kept`) and where the app runs, with moving it to Applications on macOS (`relocate`) | The three Tauri apps |

More moves here over time: the rest of the desktop shell, the web app's
shared chrome and agent panel, shared Go packages, website components and
reusable release workflows.

## Using it from an app

Tarmac has no releases and no tags. An app pins one commit, and its
lockfile records it:

```toml
# web/desktop/src-tauri/Cargo.toml
tarmac-desktop = { git = "https://github.com/c65llc/tarmac", rev = "<full commit sha>" }
```

To pick up a change, merge it here first, then change the `rev` in each
app (and run `cargo update -p tarmac-desktop` so Cargo.lock follows) in
that app's own pull request.

## Working here

See [AGENTS.md](AGENTS.md). Run the Rust checks with:

```sh
cd rust && cargo fmt --check && cargo clippy --locked --all-targets -- -D warnings && cargo test --locked
```

On Linux, Tauri needs `libwebkit2gtk-4.1-dev`, `librsvg2-dev` and
`build-essential`.

## License

AGPL-3.0-only. Copyright 2026 C65 LLC.
