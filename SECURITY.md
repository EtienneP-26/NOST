# Security

## In one paragraph

`limited` mode is a guardrail against mistakes. It is **not a sandbox** and not a security boundary. It reads the text sent by `nost send` and `nost handoff` and refuses what it denies or cannot analyse. A determined agent can get around it. Programs run with your user's full rights.

## Threat model

NOST is meant to protect:

- your sessions from **other local users**;
- your sessions from **the network**;
- your project from **a mistake** by a cooperating AI agent.

NOST does **not** protect against:

- any process running as your user, or root;
- a hostile or prompt-injected agent that wants to escape the filter;
- what programs inside a session do once they run.

## What is protected

- **No network listener.** Clients use Unix sockets only.
- **Private files.** Runtime directories are `0700` and must be real directories owned by you. Sockets are `0700`.
- **Same user only.** Both ends check the peer's user id (`SO_PEERCRED`).
- **Bounded input.** Frames, connections (32 per session) and queues are limited.
- **Passwords are not logged.** NOST writes no keystrokes and no session output to disk. `session.log` holds internal errors only. At a prompt with echo off, the password does not appear on the screen, so `read` cannot see it.

Limits of the last point:

- A password written on a command line is visible on screen and in `nost list`.
- A program that prints a secret puts it in the scrollback, which any `nost read` returns.
- A prompt that shows asterisks reveals the length of the password.

## What the permission modes do

| Who | Filtering |
|---|---|
| A human typing in an attached session | None |
| `open --read-only`, `read` | No input possible through them |
| `send`, `handoff` (`limited`, the default) | Project policy |
| `send --full`, `handoff --full` | None. A project can turn `--full` off |

The mode is chosen by the caller. It is not authentication. Any process of your user can talk to a session socket.

The policy lives in `.nost.toml`. See `nost policy show` and [the agent guide](docs/for-agents.md).

## Known limits of `limited`

### What it does not look at

- **Scripts, Makefiles and package scripts** in the project are not inspected. `make`, `npm install` or `python3 script.py` can do anything.
- **Aliases and functions you already defined** are not seen.
- **`nost new -d -- command` is not filtered.** Neither are `read`, `wait`, `stop` and `rename`.
- **An agent with its own shell** can run `nost send --full`, edit `.nost.toml`, or run the command without NOST.
- **The project root comes from the session's directory.** It is the nearest parent with `.nost.toml` or `.git`, else the directory itself. An agent that creates a session elsewhere gets the policy of that place. A session started in your home directory has your whole home in scope.

### What gets through the parser

- **Search patterns are not paths.** The pattern of `grep` or `rg` and a plain `sed` script are not checked against the project. The files are.
- **The lists cannot be complete.** Wrappers (`strace`, `taskset`), interpreters and options that run code are recognised by name. A new or unlisted one passes, and so may a new option of a listed one. This is a limit of any text filter: it cannot be closed for good.
- **`echo x | xargs rm`.** Arguments that arrive on standard input are not seen, so neither paths nor flags are checked. `rm` without `-rf` is not denied.
- **Options that run commands**, such as `tar --to-command` or `git config` (pager, hooks, SSH command). Only some are refused.
- **Symlinks reached through globs.** `cat */file` is not expanded, so a link leaving the project can be followed.
- **zsh `auto_cd`.** A bare directory name can change directory without the check noticing, for the rest of that line.
- **fish and zsh differ from bash.** The line is parsed as bash. Another shell can read it differently.
- **Non-shell programs.** Text typed into a REPL, a database client or a remote `ssh` shell is checked as if it were a local shell command. A dangerous statement in their language can pass.

### What an agent can still do

- **Answer prompts.** `enter` and short answers are allowed, including at another agent's approval prompt. Password prompts are refused, but detection is heuristic. fish `read -s` is not detected.
- **Rely on a handoff that does not wait.** Without `--prefill`, the command of a handoff **starts at once**. Only a prompt from the command itself (a password, a confirmation) waits for you. With passwordless `sudo`, nothing waits. Use `--prefill` when a human must approve.

## Clipboard (OSC 52)

Programs in a session **may write your clipboard** with OSC 52, including on a remote machine. This is on by default. A command sent in `limited` mode can do it too.

To block it, set this in `~/.config/nost/config.toml`. It applies to sessions created afterwards.

```toml
[clipboard]
osc52 = false
```

Clipboard reads are answered by your terminal, not by NOST. Check your terminal's setting.

## Recommendations

- Give an agent an isolated user, container or VM if you do not trust it. A Docker mode is only a roadmap idea.
- Set `allow_full_from_agents = false` under `[policy]` in `.nost.toml`.
- Do not paste secrets on command lines.

## Reporting a vulnerability

Please do not open a public issue. Use a [GitHub private security advisory](https://github.com/EtienneP-26/NOST/security/advisories/new). Include the version, your system and steps to reproduce.

## See also

[Architecture](docs/architecture.md) and [Troubleshooting](docs/troubleshooting.md).
