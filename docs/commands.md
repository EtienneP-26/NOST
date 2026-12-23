# Command reference

Every command has `--help`. Errors go to standard error, often with a `hint:` line.

New to NOST? Read [Getting started](getting-started.md) and [Concepts](concepts.md) first.

In the examples, the shell prompt is `user@server` and the home directory is `/home/user`.

## Contents

- [Exit codes](#exit-codes)
- [For humans](#for-humans): [new](#nost-new), [open](#nost-open), [list](#nost-list), [stop](#nost-stop), [detach](#nost-detach), [rename](#nost-rename), [copy](#nost-copy), [doctor](#nost-doctor), [completions](#nost-completions)
- [For agents](#for-agents): [send](#nost-send), [read](#nost-read), [wait](#nost-wait), [handoff](#nost-handoff), [policy show](#nost-policy-show), [agent-guide](#nost-agent-guide)
- [Keys inside a session](#keys-inside-a-session)
- [config.toml](#configtoml)
- [.nost.toml](#nosttoml)

## Exit codes

| Code | Meaning |
|---|---|
| 0 | Success. Also: you detached, the session ended while you were in it, or `wait` matched |
| 1 | Other failure. Also: `doctor` found a problem, or `stop` left processes running |
| 2 | Usage error, invalid name or invalid `config.toml` |
| 3 | Session not found |
| 4 | Name already exists |
| 5 | Refused by the policy, or invalid `.nost.toml` |
| 6 | `wait` timed out |
| 7 | Session ended before the condition was met |
| 8 | Session started by an incompatible version of `nost` |
| 9 | Not possible here: no terminal, not inside a session, or nested terminal |

Names of sessions and groups use 1 to 32 letters, digits, `_` or `-`. They do not start with `-`.

Each command below lists its usual codes. A code 1 (other failure) can always happen. An invalid `config.toml` makes commands fail with code 2.

## For humans

### `nost new`

Creates a session and enters it.

```
nost new [OPTIONS] <NAME> [-- <COMMAND>...]
```

| Option | Meaning |
|---|---|
| `-- <COMMAND>...` | Program to run. Default: your shell. A single quoted string with spaces is run with `/bin/sh -c` |
| `--dir <DIR>` | Directory to start in. Default: current directory |
| `--group <GROUP>` | Put the session in a group |
| `-d`, `--detached` | Create it without entering it |

```sh
nost new work
nost new build -d --group ci
nost new web -d --dir ~/app -- sleep 300
```

```
$ nost new build -d
error: session 'build' already exists
  hint: nost open build
```

Run inside a session, `nost new` without `-d` switches you to the new session.

Exit codes: 0, 2 (bad name or directory), 4 (name exists), 9 (no terminal and no `-d`).

### `nost open`

Enters a session. Inside a session, it switches instead of nesting.

```
nost open [OPTIONS] [NAME]
```

| Option | Meaning |
|---|---|
| `--read-only` | Watch without typing. Not possible from inside a session |

```sh
nost open work
nost open work --read-only
nost open
```

Without a name, `nost open` picks:

1. the session that has been `waiting` the longest, if one is waiting;
2. else the only session, if there is just one;
3. else you choose from a numbered list.

```
$ nost open
1) logs  idle
2) work  idle
number (q to quit):
```

Opening an ended session shows its last screen and returns.

Exit codes: 0, 3 (no such session, or none to open), 8 (incompatible version), 9 (no terminal, or `--read-only` inside a session).

### `nost list`

Lists sessions and their state.

```
nost list [OPTIONS]
```

| Option | Meaning |
|---|---|
| `--group <GROUP>` | Only this group |
| `--json` | JSON for programs, see [the schema](schemas/list.v1.json) |

```
$ nost list
NAME   STATE    REASON  GROUP  LAST ACTIVITY  DIR    COMMAND
build  idle     -       ci     2s ago         ~/app  /bin/bash
web    working  -       -      2s ago         ~/app  sleep 300
```

```
$ nost list --json
{"schema":1,"sessions":[{"name":"build","state":"idle","reason":null,"state_since":1798047030,"group":"ci","last_activity":1798047029,"created":1798047029,"dir":"/home/user/app","command":"/bin/bash","foreground":null,"exit_code":null,"exit_signal":null,"clients":0,"pid":1182641}, ...]}
```

(The second session is cut here.) With no session, it prints `no sessions; create one with 'nost new <name>'`. On a narrow terminal, each session is shown on several lines instead of a table.

Exit codes: 0, 2 (bad group name).

### `nost stop`

Stops a session and all the programs it started.

```
nost stop <NAME|--group <GROUP>>
```

| Option | Meaning |
|---|---|
| `--group <GROUP>` | Stop every session of this group |

```sh
nost stop work
nost stop --group ci
```

```
$ nost stop api
error: no session named 'api'
  hint: nost list
```

Ended sessions stay in the list until you stop them.

Exit codes: 0, 1 (some processes are still running, for example owned by root), 2, 3 (no such session or group).

### `nost detach`

Leaves the current session without stopping it. Run it inside a session. The [keys](#keys-inside-a-session) `Ctrl+\` then `d` do the same.

```sh
nost detach
```

```
$ nost detach
error: not inside a nost session
```

(This message appears when you are outside any session.)

Exit codes: 0, 9 (not inside a session, or not on its terminal).

### `nost rename`

```
nost rename <OLD> <NEW>
```

```sh
nost rename web api
```

```
$ nost rename nothere x
error: no session named 'nothere'
  hint: nost list
```

Exit codes: 0, 2 (bad new name), 3 (no such session), 4 (new name already used), 8.

### `nost copy`

Copies standard input to the clipboard of the device you are sitting at. It uses OSC 52, a terminal code that your local terminal must accept. It has no options.

```sh
cat ~/.ssh/id_ed25519.pub | nost copy
echo hi | nost copy
```

It works inside a session and in a plain SSH shell. It needs a terminal.

- At most 1 MiB.
- A large copy prints a warning, because some terminals drop it.
- It prints nothing on success. It cannot know whether your terminal accepted the copy. Use [`nost doctor`](#nost-doctor) to test.

```
$ echo hi | nost copy
error: no terminal to copy through
  hint: run it from an interactive shell; over ssh, use 'ssh -t'
```

Exit codes: 0, 1 (empty or too large input), 9 (no terminal, or `osc52 = false`).

### `nost doctor`

Checks your locale, `TERM`, runtime directory, prefix key, SSH, survival after logout and clipboard. It has no options.

The clipboard test **replaces your clipboard** with a test word and asks you to paste it back. Press Enter to skip. It waits 30 seconds.

```
$ nost doctor </dev/null
✓ locale: C.UTF-8
✓ TERM: xterm-256color
✓ runtime directory: private
✓ prefix key: ctrl-\, no known conflict
? SSH: not detected (local shell, or the SSH variables were dropped)
✓ logout survival: KillUserProcesses=no, linger on; sessions survive logout
? clipboard: not tested, no interactive terminal; run 'nost doctor' in one
```

`✓` is fine, `✗` is a problem, `?` means not tested or worth a look.

Exit codes: 0, 1 (at least one `✗`).

### `nost completions`

Prints the completion script for `bash`, `zsh` or `fish`. The scripts also complete session names.

```sh
nost completions bash > ~/.local/share/bash-completion/completions/nost
nost completions zsh > ~/.zfunc/_nost
nost completions fish > ~/.config/fish/completions/nost.fish
```

Create the target directory first if it does not exist. For zsh, `~/.zfunc` must be in your `fpath`.

Exit codes: 0, 2 (unknown shell).

## For agents

The full rules for AI agents are in [the agent guide](for-agents.md). The limits of the filtering are in [Security](../SECURITY.md).

### `nost send`

Types into a session.

```
nost send [OPTIONS] <NAME> <TEXT | --key <KEY> | --stdin>
```

| Option | Meaning |
|---|---|
| `TEXT` | Text to type, followed by Enter |
| `--key <KEY>` | A key such as `ctrl-c`, `enter` or `up`. Can be repeated |
| `--stdin` | Read the text from standard input |
| `--no-enter` | Do not press Enter after the text |
| `--limited` | Apply the project policy (the default) |
| `--full` | Skip the policy. Only when the user asks for it |

```sh
nost send build "cargo test" --limited
nost send build --key ctrl-c
printf 'echo one\necho two\n' | nost send build --stdin
nost send build "sleep 30" --no-enter
```

```
$ nost send build "sudo ls" --limited
error: refused by rule 'sudo': use 'nost handoff' for commands that need sudo
  hint: use 'nost handoff', or --full if the user asks for it
```

In limited mode, nothing can be sent while a password is asked, `ctrl-c` included.

Exit codes: 0, 2 (usage, empty or too large input), 3, 5 (refused), 8.

### `nost read`

Prints the text of a session, without escape codes.

```
nost read [OPTIONS] <NAME>
```

| Option | Meaning |
|---|---|
| `--lines <N>` | The last N lines, up to 10000. Default: 50 |
| `--screen` | Only the visible screen |
| `--since-last` | Only what appeared since the previous such read |
| `--json` | JSON for programs |

```
$ nost read build
user@server:~/app$ echo hello
hello
user@server:~/app$
```

```
$ nost read build --lines 2
hello
user@server:~/app$
```

```
$ nost read build --since-last --json
{"schema":1,"name":"build","state":"idle","reason":null,"alternate_screen":false,"truncated":false,"lines":["user@server:~/app$ echo hello","hello","user@server:~/app$"]}
```

Exit codes: 0, 2, 3, 8.

### `nost wait`

Blocks until a condition is met.

```
nost wait [OPTIONS] <--state <STATE> | --match <REGEX> | --idle <DURATION>> <NAME>
```

| Option | Meaning |
|---|---|
| `--state <STATE>` | `working`, `waiting`, `idle`, `done` or `failed`. Several, separated by commas |
| `--match <REGEX>` | A line matching this regular expression. It looks at the output after the last `send` |
| `--idle <DURATION>` | No output for this long |
| `--timeout <DURATION>` | Give up after this long (exit code 6) |

Give exactly one of `--state`, `--match` and `--idle`. Durations are written `500ms`, `30s`, `5m`, `2h`, or as a number of seconds.

```
$ nost wait build --state idle,waiting,done,failed --timeout 10s
idle
$ nost wait q --state waiting --timeout 5s
waiting, prompt: Continue?
$ nost wait t1 --state done,failed --timeout 10s
failed, exit 1
```

It prints the state of the session when the condition is met. With `--match`, that state can still be `working`.

```
$ nost wait build --match nothing-here --timeout 2s
error: timed out waiting for session 'build' (idle)
  hint: nost read build
```

```
$ nost wait t1 --match zzz --timeout 5s
error: the condition was not met before the end of session 't1' (failed, exit 1)
  hint: nost read t1
```

Exit codes: 0 (met), 2, 3, 6 (timeout), 7 (session ended first), 8.

### `nost handoff`

Creates a session with a command that a human finishes, for example to type a password.

```
nost handoff [OPTIONS] <NAME> <COMMAND>
```

| Option | Meaning |
|---|---|
| `COMMAND` | The command, as one quoted string |
| `--prefill` | Type the command without Enter, so the human reviews it first |
| `--note <NOTE>` | Explanation shown to the human |
| `--dir <DIR>` | Directory to start in. Default: current |
| `--limited` | Apply the project policy (the default) |
| `--full` | Skip the policy. Only when the user asks for it |

Without `--prefill`, the command **starts at once**. It only waits if the command itself asks for something.

```
$ nost handoff deploy --limited --prefill --note "Check the host before Enter" "./deploy.sh prod"
session 'deploy' is ready for the human
  note: Check the host before Enter
  command: ./deploy.sh prod
  it is typed without Enter: check it, then press Enter
open it with: nost open deploy
```

```
$ nost list
NAME    STATE    REASON   GROUP  LAST ACTIVITY  DIR    COMMAND
build   idle     -        ci     30s ago        ~/app  /bin/bash
deploy  waiting  handoff  -      0s ago         ~/app  /bin/bash
```

While a handoff is pending, a limited `send` to it is refused. An agent cannot press Enter for you.

```sh
nost handoff install "sudo apt install ripgrep"
```

Exit codes: 0, 2 (bad name or directory, or a multi-line command with `--prefill`), 4, 5 (refused).

### `nost policy show`

Shows the rules that apply to the project of the current directory. See [.nost.toml](#nosttoml).

```
$ nost policy show
root: /home/user/app
policy file: none, defaults apply
--full from agents: allowed
deny rules:
  rm -rf
  git push --force
  git push --mirror
  git reset --hard
  git clean -f
  mkfs*
  dd
  chmod -R
  chown -R
  shred
  wipefs
  fdisk
  parted
  shutdown
  reboot
  poweroff
  halt
  crontab -r
  find -delete
  curl | sh
  wget | sh
allowed paths:
  /home/user/app
```

Exit codes: 0, 5 (invalid `.nost.toml`).

### `nost agent-guide`

Prints [the agent guide](for-agents.md), which is built into the binary.

```sh
nost agent-guide
```

Exit codes: 0.

## Keys inside a session

Press the prefix, `Ctrl+\`, release it, then press one key.

| Keys | Action |
|---|---|
| `Ctrl+\` `d` | Detach. The session keeps running |
| `Ctrl+\` `s` | Switch: a numbered list of sessions with their state |
| `Ctrl+\` `?` | Help |
| `Ctrl+\` `Ctrl+\` | Send `Ctrl+\` to the program |

The switch list looks like this. `*` marks the current session.

```
Sessions
*1 logs idle
 2 work idle
Number: switch  q: close
```

Type a number to switch. With more than 9 sessions, type the number then Enter. Press `q` to close. The screen is then redrawn.

You can change the keys in [config.toml](#configtoml). You can also use commands only: `nost detach` and `nost open <name>`.

## config.toml

The file is `~/.config/nost/config.toml`, or `$XDG_CONFIG_HOME/nost/config.toml`. It is optional, and so is every key. An unknown key or a bad value is an error that names the line:

```
$ nost list
error: invalid config '/home/user/.config/nost/config.toml' line 2: unknown field `prefx`, expected one of `prefix`, `detach`, `switch`, `help`
  hint: fix or remove that line
```

These are the defaults:

```toml
[keys]
prefix = "ctrl-\\"
detach = "d"
switch = "s"
help = "?"

[history]
scrollback = 10000
replay = 2000

[clipboard]
osc52 = true

[session]
term = "xterm-256color"
systemd_scope = false

[waiting]
quiet_ms = 500
idle_ms = 1000
extra_line_patterns = []
extra_screen_patterns = []
```

| Key | Meaning |
|---|---|
| `keys.prefix` | `ctrl-` followed by a letter or one of `\ ] ^ _` |
| `keys.detach`, `keys.switch`, `keys.help` | One character each |
| `history.scrollback` | Lines kept per session, 0 to 100000 |
| `history.replay` | Lines sent again when you enter a session. At most `scrollback` |
| `clipboard.osc52` | Pass copy requests to your terminal. `false` also turns off `nost copy` |
| `session.term` | `TERM` inside sessions |
| `session.systemd_scope` | Start sessions in a systemd scope, see [Troubleshooting](troubleshooting.md) |
| `waiting.quiet_ms` | Silence needed before prompt patterns are checked |
| `waiting.idle_ms` | Silence before a shell at its prompt counts as `idle` |
| `waiting.line_patterns` | Regular expressions for the last line. **Replaces** the built-in ones |
| `waiting.screen_patterns` | Regular expressions for the bottom of the screen. **Replaces** the built-in ones |
| `waiting.extra_line_patterns` | Added to the line patterns |
| `waiting.extra_screen_patterns` | Added to the screen patterns |

The patterns ignore case. The built-in ones are listed in [Concepts](concepts.md#waiting-prompts).

Session settings, such as `history`, `term` and `osc52`, apply to sessions created afterwards.

## .nost.toml

This file sets the rules for agents in `limited` mode. Put it at the root of your project. NOST uses the nearest parent directory that has a `.nost.toml` or a `.git`, else the current directory.

```toml
[policy]
allow_full_from_agents = false
deny = ["npm publish"]
allow_paths = ["~/shared"]
```

| Key | Default | Meaning |
|---|---|---|
| `allow_full_from_agents` | `true` | `false` makes `--full` fail |
| `use_default_deny` | `true` | `false` drops the built-in deny rules |
| `deny` | `[]` | Extra commands to refuse. `\|` joins the commands of a pipeline |
| `allow_paths` | `[]` | Directories allowed besides the project. `~` is your home, a relative path starts at the project root |

With the file above:

```
$ nost send p "npm publish" --limited
error: refused by rule 'npm publish': denied by the policy
  hint: use 'nost handoff', or --full if the user asks for it
$ nost send p "ls" --full
error: refused by rule 'allow_full_from_agents': --full is turned off
  hint: use 'nost handoff', or --full if the user asks for it
```

An unknown key makes the file invalid. Then every limited `send` is refused with exit code 5.

The policy is a guardrail against mistakes, not a sandbox. See [Security](../SECURITY.md).
