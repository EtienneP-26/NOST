# Troubleshooting

Start with `nost doctor`. It checks locale, `TERM`, runtime directories, the prefix key, SSH, logout survival and the clipboard. The clipboard test **replaces your clipboard** with a test word.

The configuration file is `~/.config/nost/config.toml` (or under `$XDG_CONFIG_HOME`).

## Copy does not reach my local clipboard

NOST relies on OSC 52. Your local terminal must accept it.

- Run `nost doctor` in an interactive terminal and paste the test word when asked.
- Inside tmux, run `set -g set-clipboard on`.
- Check that `[clipboard] osc52` is not `false`. A change applies to new sessions.
- A copy made while no terminal was attached is lost.
- `nost copy` accepts at most 1 MiB. Some terminals drop large copies.

Selecting text with your terminal's own selection and copy also works. Real terminals (Windows Terminal, iTerm2, Termux) have not been tested.

## The prefix is hard to type (AZERTY, phone)

The default prefix is `Ctrl+\`. On French AZERTY it needs AltGr. On a phone keyboard it is awkward too. Change it:

```toml
[keys]
prefix = "ctrl-g"
```

The prefix is `ctrl-` followed by a letter or one of `\ ] ^ _`. You can also skip keys and use commands: `nost detach`, `nost open <name>`.

## My sessions are gone after logout

1. Run `nost doctor` and read the `logout survival` line.
2. Turn linger on: `loginctl enable-linger`.
3. If logind has `KillUserProcesses=yes`, also set:

```toml
[session]
systemd_scope = true
```

These settings apply to sessions created afterwards. Sessions never survive a reboot.

If sessions run but `nost list` does not show them, check that `NOST_RUNTIME_DIR`, `XDG_RUNTIME_DIR` and `XDG_STATE_HOME` are the same as when you created them.

A real logout without linger, and `KillUserProcesses=yes`, have **not** been tested.

## `ssh` or `git` stops working after I reconnect

A session keeps the `SSH_AUTH_SOCK` it was created with. That socket disappears when your SSH connection ends. A common fix is a stable link, in `~/.zshrc` or `~/.bashrc`. This snippet is untested with NOST.

```sh
if [ -z "$NOST_SESSION" ] && [ -S "$SSH_AUTH_SOCK" ]; then
  ln -sf "$SSH_AUTH_SOCK" ~/.ssh/agent.sock
fi
if [ -n "$NOST_SESSION" ]; then
  export SSH_AUTH_SOCK="$HOME/.ssh/agent.sock"
fi
```

It needs agent forwarding, and a new login shell after each reconnection to refresh the link.

## Colours or keys look wrong (`TERM`)

Sessions use `TERM=xterm-256color`, because a session can move between devices. To change it for new sessions:

```toml
[session]
term = "screen-256color"
```

If `doctor` says your own `TERM` is unset or `dumb`, connect with `ssh -t`.

## Lines are wrapped oddly when watching

`open --read-only` never resizes the session. A watcher with a narrower screen sees wrapped lines. The latest interactive client to attach or type sets the size.

For the same reason, `wait --match` can match the echo of a long command that wrapped.

## Exit code 8 after an upgrade

A running session keeps the old version of `nost`. `list` and `stop` still work. To enter it, use the old binary, which Linux keeps reachable while the session runs. The error prints the command:

```sh
/proc/<pid>/exe open <name>
```

The same path works for `read`, `send` and `wait`. This has not been tried across two real releases.

## A session shows the wrong state

Detection is heuristic. A program such as `ssh` or Python inside a shell shows as `working`. A fish `read -s` password prompt is not detected. Adjust `[waiting]` patterns, for example with `extra_line_patterns`.

## See also

[Architecture](architecture.md), [Security](../SECURITY.md) and the [agent guide](for-agents.md).
