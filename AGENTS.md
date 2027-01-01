# Notes for agents and contributors

The interactive music player: a playback engine and a browser runner for `.sasplay` songs.

Read [README.md](README.md) first: it says what exists today and what is planned. Do not use or document a planned API.

## Rules

- **No unsafe code in the engine.** The web crate has only the exports a browser needs.
- **The audio callback never allocates, frees, locks, waits or makes a system call.** Build what it needs beforehand and hand it over.
- **The format belongs to its own repository.** Read songs through `runepact-reader`; do not parse one here.
- **Decisions belong to Wayfinder.** The player asks the director what comes next.
- **A change comes with the test that fails without it.**

## Before you push

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked
cargo test --workspace --locked --no-fail-fast
node --test examples/web/worklet.test.mjs
```

These are the commands of [the CI workflow](.github/workflows/ci.yml). It also checks the licences, and the engine and the web crate without default features and for `wasm32-unknown-unknown`.

The sibling components are named by their commits in one place, `[workspace.dependencies]` in `Cargo.toml`, so this repository builds alone. All crates of one sibling take the same commit. The lockfile is in the repository: use `--locked`.
