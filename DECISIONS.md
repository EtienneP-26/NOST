# Decisions

Technical choices made for NOST, with the reason and the limit of each.

| # | Choice | Why | Limit / alternative |
|---|---|---|---|
| D1 | One process per session, no daemon | A crash loses one session; no daemon lifecycle; upgrades never kill sessions | `list` queries N sockets; a daemon would answer once |
| D2 | Single-threaded `poll` loop | Two to ten fds per process; no locks, small binary | A slow handler stalls that session only; tokio adds weight for nothing |
| D3 | `alacritty_terminal` 0.26 | Keeps every terminal mode NOST must restore, exposes scrollback, pure Rust | 24 bytes per cell: 10,000 lines x 120 cols = 32 MB |
| D4 | `brush-parser` 0.5 for policy | Real bash grammar with AST and word pieces, pure Rust, MIT | 0.x API, pin `~0.5`. `shlex` knows no operators; `tree-sitter-bash` is C; `yash-syntax` is GPL |
| D5 | `rustix` + `signal-hook` | Safe syscalls; `portable-pty` pulls in more and hides termios/pgrp | One `unsafe pre_exec` remains |
| D6 | Session process is a child subreaper (Linux) | Daemonised/`setsid` descendants stay findable, so `stop` leaves no orphan | Linux only; macOS would fall back to the process group |
| D7 | Overlay menu without the alternate screen, restored from a repaint | Brief forbids opening the alternate screen; exact restoration | Drawn over the last rows, then repainted |
| D8 | `$XDG_RUNTIME_DIR` only when it survives logout | systemd deletes `/run/user/UID` at last logout without linger: live sessions would become unreachable | Falls back to `~/.local/state/nost/run` |
| D9 | Policy is evaluated inside the session process | It alone knows the pending line, so split input is joined before checking | Text already on the line from a human is included |
| D10 | Site: Python script + `Markdown`; demos: casts to animated SVG through our own emulator | No node; zero JavaScript for the demos; Python is on every runner | Zola/mdBook need front matter and make raw Markdown URLs awkward |
| D11 | `idle` state added to the four requested ones | Without it a shell at its prompt would look `working` or `done` | One more value for scripts to handle |
| D12 | `nost copy` helper added | Copies from a plain shell to the local clipboard through OSC 52 | The terminal must accept OSC 52 |
| D13 | `TERM` is `xterm-256color` inside sessions | A session moves between devices, the program inside cannot follow | Configurable |
| D14 | Replay sends 2,000 lines, 10,000 are kept | Fast attach on a phone connection | Configurable |
| D15 | Work lands directly on `main` until v0.1.0 | New repository, single author | Pull requests after the release |
