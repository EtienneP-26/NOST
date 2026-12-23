# NOST

**N**ew **O**rganisation **S**hell **T**ool

Persistent terminal sessions over SSH. Native scrollback, simple copy-paste, built for humans and AI agents.

[![CI](https://github.com/EtienneP-26/NOST/actions/workflows/ci.yml/badge.svg)](https://github.com/EtienneP-26/NOST/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/EtienneP-26/NOST)](https://github.com/EtienneP-26/NOST/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

![NOST demo](site/casts/hero.svg)

- Close your SSH connection. Programs keep running. Come back later.
- Keep several named sessions and switch between them in one window.
- Select, scroll and paste as in a normal terminal.
- Let AI agents drive sessions, and hand a password prompt to you.

NOST runs on Linux. One binary, no network listener.

## Install

Install it on the **remote machine**. Your PC or phone only needs a terminal and SSH.

Download the archive for your machine and `SHA256SUMS` from the [releases page](https://github.com/EtienneP-26/NOST/releases) into an empty directory. Then check, extract and copy `nost` into your `PATH`. See [the steps](docs/getting-started.md#release-binary).

Or build it with Rust 1.89 or newer:

```sh
cargo install --git https://github.com/EtienneP-26/NOST
```

NOST is not published on crates.io.

## 60-second quickstart over SSH

```sh
ssh user@server
nost new work          # create a session and enter it
# run something long, then press Ctrl+\ and then d to leave it
nost list              # it is still there
exit                   # close SSH

ssh -t user@server nost open work    # later, from your PC
```

`user@server` is an example. `Ctrl+\` is hard to type on French AZERTY and on phones: you can [change the prefix](docs/commands.md#configtoml).

More: [Getting started](docs/getting-started.md), [Concepts](docs/concepts.md), [Command reference](docs/commands.md), [SSH recipes](docs/ssh.md), [Phone and Termux](docs/phone.md), [FAQ](docs/faq.md).

## Copy and paste

- NOST does not capture the mouse. Select and paste with your terminal.
- `cat file | nost copy` on the remote machine copies to your local clipboard.
- That uses OSC 52. Your local terminal must accept it. `nost doctor` tests it.

Setup per terminal: [copy-paste guide](docs/copy-paste.md).

## AI agents

Agents use `nost send`, `nost wait` and `nost read`. For `sudo` or a password, `nost handoff` prepares the command and you finish it. The full rules are in [the agent guide](docs/for-agents.md), also printed by `nost agent-guide`.

Paste this into `CLAUDE.md` or `AGENTS.md`:

```markdown
## Terminal sessions with NOST

Use `nost` for long-running work and for anything the user may want to take over.
Read the full guide with `nost agent-guide` before first use.

- Always pass `--limited` to `nost send` and `nost handoff`. Use `--full` only when the user explicitly asks.
- Create: `nost new <name> -d`, then `nost send <name> "command" --limited`.
- Wait with `nost wait <name> --state idle,waiting,done,failed --timeout 10m`. Never `sleep`.
- Read with `nost read <name>`.
- For sudo, passwords or a human decision: `nost handoff <name> "command" --limited`, then ask the user to run `nost open <name>`.
- Never ask for or type a password. Never bypass a refusal. Never stop a session you did not create.
```

`limited` mode is a guardrail against mistakes. It is **not a sandbox**. Read [Security](SECURITY.md).

## Comparison

From each project's own README, read in December 2026. These tools change: check their pages.

| Tool | What it is | Choose it when |
|---|---|---|
| [tmux](https://github.com/tmux/tmux) | Terminal multiplexer: several terminals on one screen. Runs on Linux, BSD, macOS and Solaris | You want windows and panes, a system other than Linux, or a long-established tool |
| [zmx](https://github.com/neurosnap/zmx) | Attach and detach, native scrollback, restore on re-attach, send and history commands, several clients. No windows or splits. Linux and macOS | You want this on macOS too |
| [shpool](https://github.com/shell-pool/shpool) | Persistent named shell sessions that keep native scrollback and copy-paste. One client per session. Linux and macOS | You want only persistence, or its prompt prefix |
| [abduco](https://github.com/martanne/abduco) | Attach and detach, often paired with dvtm | You want a very small tool |
| [dtach](https://github.com/crigler/dtach) | Detach feature of screen, no terminal emulation | You want a very small tool that passes raw output |

**tmux is the better choice** if you need panes or a status bar, work on macOS or BSD, or must use what is already installed. NOST has none of these.

What NOST adds for its use case: session states, an agent interface with `handoff` and a command filter, and `nost copy`. Scrollback and persistence alone are not new: zmx and shpool offer them too.

## Known limits

- Linux only. macOS is not supported.
- No panes, tabs, status bar or notifications.
- Sessions do not survive a reboot.
- Without `loginctl enable-linger`, some systems may end sessions at logout. Run `nost doctor`.
- No real terminal (Windows Terminal, iTerm2, Termux and others) has been tested.
- State detection is heuristic.
- `limited` mode can be bypassed. See [Security](SECURITY.md).
- A copy made while no terminal is attached is lost.

See [Troubleshooting](docs/troubleshooting.md) and the [Roadmap](ROADMAP.md).

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) and the [Changelog](CHANGELOG.md).

## License

MIT. See [LICENSE](LICENSE).
