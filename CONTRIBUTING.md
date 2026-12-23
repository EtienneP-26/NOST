# Contributing

Thank you for helping. NOST is written in Rust and targets Linux.

## Setup

You need Rust 1.89 or newer. The tests use `zsh` and `fish`.

```sh
git clone https://github.com/EtienneP-26/NOST
cd NOST
cargo build
```

## Checks

CI runs these. Run them before you open a pull request.

```sh
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release --target x86_64-unknown-linux-musl
```

The last one needs `rustup target add x86_64-unknown-linux-musl`.

## Tests

- Behaviour that involves a terminal is tested on a real PTY, not with mocked input. Reuse the harness in `tests/`.
- Each test uses its own runtime directory, so it never touches your sessions. Keep it that way.
- Add a test with every fix or feature.

## Commits

Use [Conventional Commits](https://www.conventionalcommits.org/): `feat:`, `fix:`, `docs:`, `test:`, `refactor:`, `ci:`, `chore:`. Keep commits small. Tests pass at each commit.

## Pull requests

1. Branch from `main`.
2. Say what changes and why, and how you tested it.
3. Update the documentation and the `[Unreleased]` section of [CHANGELOG.md](CHANGELOG.md).

## Scope

Panes, tabs, a status bar, plugins and a Windows server are out of scope for now. See [ROADMAP.md](ROADMAP.md). Technical choices are recorded in [DECISIONS.md](DECISIONS.md).

Report security problems privately, as described in [SECURITY.md](SECURITY.md).
