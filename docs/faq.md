# FAQ

### Do my programs keep running if SSH drops?

Yes. A background process on the server holds each session. Check the `logout survival` line of `nost doctor`.

### Do sessions survive a reboot?

No.

### Is it a tmux replacement?

Only if you need persistence and named sessions. For panes, a status bar, macOS or BSD, use tmux. See the [comparison](../README.md#comparison).

### Do I install NOST on my PC or phone?

No. Install it on the machine that runs the programs. See [Getting started](getting-started.md).

### How do I leave a session?

`Ctrl+\` then `d`, or `nost detach`.

### I cannot type `Ctrl+\`.

Change the [prefix](troubleshooting.md#the-prefix-is-hard-to-type-azerty-phone).

### Copy does not arrive on my machine.

See the [copy-paste guide](copy-paste.md) and [Troubleshooting](troubleshooting.md#copy-does-not-reach-my-local-clipboard).

### Can I use it from inside tmux?

It has no known block, but this is not tested. For OSC 52, run `set -g set-clipboard on` in tmux.

### Is `limited` mode safe for an untrusted agent?

No. It is a guardrail, not a sandbox. See [Security](../SECURITY.md).

### Does NOST open a network port or log what I type?

No port. It writes no keystrokes and no session output to disk. See [Security](../SECURITY.md).

### Why is my session `idle` and not `done`?

`idle` is a shell at its prompt. `done` means the main program ended with code 0. See [States](concepts.md#states).

### Is it on crates.io?

No. Use a [release archive or `cargo install --git`](getting-started.md#install).
