# Concepts

## Sessions

A **session** is a terminal that runs on the machine on its own. It has a name, a program (your shell by default) and a directory.

- You **enter** it with `nost new` or `nost open`.
- You **detach** to leave it. The program keeps running.
- It ends when its program ends. It stays listed, and you can still read it, until `nost stop`.
- It does not survive a reboot.

A background process on your machine holds each session. It talks through a private socket. There is no network port. See [Architecture](architecture.md).

Inside a session, the variable `NOST_SESSION` holds its name when it was created. Opening a session from inside another one switches you over. Terminals are not nested.

Several people or terminals can be attached to one session. The latest one to attach or type sets its size. `nost open --read-only` watches without changing anything.

## Groups

A **group** is a label on sessions.

```sh
nost new build -d --group ci
nost list --group ci
nost stop --group ci
```

## States

`nost list` shows the state of each session, and a reason when there is one.

| State | Meaning | Reason |
|---|---|---|
| `working` | A command is running, or there was recent output | none |
| `waiting` | It needs someone | `password prompt`, `handoff` or `prompt: <line>` |
| `idle` | A shell at its prompt, nothing running | none |
| `done` | The program ended with code 0 | `exit 0` |
| `failed` | It ended with another code, or a signal | `exit N` or `signal N` |

`idle` does not mean the last command succeeded. Read the output to know.

```
NAME  STATE    REASON             GROUP  LAST ACTIVITY  DIR    COMMAND
q     waiting  prompt: Continue?  -      0s ago         ~/app  /bin/bash
```

### Waiting reasons

- `password prompt`: the program hides what you type, or asks for a password.
- `handoff`: an agent prepared a command with [`nost handoff`](commands.md#nost-handoff) and you have not acted yet. It ends when you press Enter in the session, or when the program ends. Only looking does not end it.
- `prompt: ...`: the output is quiet and ends with a question.

### Waiting prompts

Detection is a **heuristic**. It can miss a prompt or see one that is not there. An answered prompt no longer counts, even while its text stays on screen. If a program then draws the same question over it, in the same place and without clearing the screen, NOST can miss the second one. A question that is only printed, and that nothing reads, still shows `waiting`.

The built-in patterns ignore case. On the last line they look for:

- `[y/n]` or `(y/n)`;
- `(yes/no)`;
- `continue?`, `proceed?`, `overwrite?`;
- `password:` or `passphrase ...:`.

At the bottom of the screen they look for agent and pager prompts such as `Do you want to proceed` or `Press Enter to continue`. These texts change between versions of the tools.

You can add your own with `extra_line_patterns`, see [config.toml](commands.md#configtoml).

Known gaps:

- A program such as `ssh` or Python inside a shell shows as `working`.
- A `read -s` password prompt in fish is not detected.

## Permission modes

| Mode | Who | What it can do |
|---|---|---|
| read-only | `open --read-only`, `read` | Look, never type |
| limited | `send`, `handoff` by default | Type only what the project policy accepts |
| full | A human in a session. `send --full`, `handoff --full` | No filtering |

The policy is in [`.nost.toml`](commands.md#nosttoml). A project can forbid `--full`.

`limited` is a guardrail against mistakes. It is **not a sandbox**. Read [Security](../SECURITY.md) before you trust an agent with it. The rules agents must follow are in [the agent guide](for-agents.md).

## History and replay

- Each session keeps up to 10000 lines of history in memory.
- When you enter or switch to a session, NOST sends the last 2000 lines and the screen again. Your terminal's own scrollback then holds them, so you can scroll and select as usual.
- While you are attached, output goes to your terminal unchanged.
- `nost read` returns this text without colours. For a full-screen program, it gives only the visible screen.
- NOST does not write your keystrokes or the output to disk. The history is lost when the session is stopped.

Both numbers can be changed with `scrollback` and `replay` in [config.toml](commands.md#configtoml).
