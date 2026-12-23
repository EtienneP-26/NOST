# Changelog

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/). This project follows [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.1.0] - not yet released

### Added

- Persistent sessions on Linux that survive a closed SSH connection: `new`, `open`, `list`, `stop`, `detach`, `rename`.
- Switching between sessions from inside one, with a prefix key menu.
- History replay into the terminal's own scrollback.
- Session states (`working`, `waiting`, `idle`, `done`, `failed`) and groups.
- `copy` to the local clipboard through OSC 52.
- `doctor` and shell completions for bash, zsh and fish.
- Agent commands: `send`, `read`, `wait`, `handoff`, `agent-guide`.
- `limited` mode with a project policy in `.nost.toml`, and `policy show`.
- `list --json` with a [published schema](docs/schemas/list.v1.json).
- Optional Oh My Zsh plugin.
