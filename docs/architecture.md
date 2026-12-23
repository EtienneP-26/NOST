# Architecture

NOST is one static-friendly Rust binary, targeting Linux. Design choices and their reasons are in [DECISIONS.md](../DECISIONS.md).

## Processes

- **One process per session.** There is no daemon. A crash loses one session.
- `nost new` starts `nost __session`, a hidden subcommand. It calls `setsid`, so it has no controlling terminal, and becomes a child subreaper, so it keeps track of orphaned descendants.
- The session process owns the PTY, the emulator and the socket. It runs a single-threaded `poll` loop.
- The program gets `NOST_SESSION`, `NOST_ID` and `TERM` (`xterm-256color` by default).
- Every other command is a short-lived client of that socket.

```text
your terminal <-> nost open <-- Unix socket --> nost __session <-- PTY --> shell
```

## Files

Sockets are named `<name>.sock`. NOST creates them in the first usable directory:

1. `$NOST_RUNTIME_DIR`, if set. It is then the only directory used.
2. `$XDG_RUNTIME_DIR/nost`, unless it is under `/run/user` and linger is off.
3. `~/.local/state/nost/run` (or under `$XDG_STATE_HOME`).
4. `/tmp/nost-<uid>`, instead of 3 when the socket path would be too long.

Lookup searches all of them. A socket that refuses connections is removed.

## Protocol

A frame is a type byte, a 32-bit little-endian length and a payload. A frame is at most 16 MiB.

- A connection carries either **one request and one response** (`list`, `send`, `read`, `wait`, `stop`, `rename`) or an **attach**, which becomes a stream.
- Attached clients send input, resize and detach. The session sends output, snapshots, repaints and events (detached, switch, ended).
- The protocol has a version. `list` and `stop` work across versions. Other mismatches give exit code 8.

## Data flow and replay

The session always reads the PTY, attached or not, so a program never blocks. Each chunk feeds an in-memory terminal emulator (`alacritty_terminal`) and is passed unchanged to attached terminals. With `osc52 = false`, clipboard sequences are removed first.

On attach, the session sends a **snapshot**: history (2,000 lines by default, 10,000 are kept), the current screen, then cursor and terminal modes. The history lands in your terminal's own scrollback. Live output follows.

- A client that falls more than 1 MiB behind has its queue dropped and gets a new snapshot.
- One-off sequences sent while nobody was attached, such as a clipboard copy, are not replayed.
- The latest interactive client to attach or type sets the size. Read-only clients never resize.

The `switch` menu is drawn over the screen without the alternate screen, then the screen is repainted.

## States

The first matching rule wins:

| Condition | State |
|---|---|
| Program ended: exit 0, or anything else | `done`, or `failed` |
| Handoff not yet answered | `waiting` (`handoff`) |
| Echo off and canonical mode, confirmed twice | `waiting` (`password prompt`) |
| Shell in front with its line editor active | `idle` after 1 s of quiet, else `working` |
| Quiet for 500 ms and a prompt pattern matches | `waiting` |
| Shell in front | `idle` after 1 s of quiet, else `working` |
| Anything else | `working` |

Detection is a heuristic. Patterns and delays are set under `[waiting]` in the configuration.

A handoff stops being pending when a human sends Enter in the session, or when the program ends. Without `--prefill`, its command is already running while it is pending.

## Stop

`nost stop` sends `SIGHUP`, `SIGCONT` and `SIGTERM` to every descendant, waits up to 2 s, then sends `SIGKILL`. It then removes the socket.

- Processes of another user that cannot be signalled are listed.
- Work handed to another manager (`systemd-run`, `at`, Docker) is not covered.
- A session created from inside another is separate and is not stopped with it.
- If a session does not answer within 10 s, the client kills it and its tree.

Ended sessions stay in memory, listed and readable, until stopped. Nothing survives a reboot.

## Logout and linger

With systemd, `/run/user/<uid>` is removed at the last logout unless linger is on. NOST therefore uses it only with linger.

If logind has `KillUserProcesses=yes`, processes are killed at logout. You then need linger **and** `systemd_scope = true` under `[session]`, which starts each session in its own user scope. `nost doctor` checks this.

A real logout without linger, and `KillUserProcesses=yes`, have **not** been tested.

## See also

[Security](../SECURITY.md) and [Troubleshooting](troubleshooting.md).
