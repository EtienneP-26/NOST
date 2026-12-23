# SSH recipes

`user@server` is an example. Creating, losing the connection, reopening, switching and copying were tested over OpenSSH to a Debian container. The `ControlMaster` and `~/.ssh/config` recipes were not.

## Open a session in one command

```sh
ssh -t user@server nost open work
```

`-t` asks for a terminal, which NOST needs. If `nost` is not found, the non-interactive `PATH` is different: use `~/.local/bin/nost` or the full path.

To create a session this way:

```sh
ssh -t user@server nost new work
```

It fails with code 4 if the name exists.

## List without entering

```sh
ssh user@server nost list
```

## A host alias

In `~/.ssh/config` on your PC:

```
Host box
    HostName server.example.com
    User user
    ServerAliveInterval 30
```

`ServerAliveInterval` helps your client notice a dead connection.

## Reuse one connection (ControlMaster)

Later connections reuse the first one and open faster. These are OpenSSH options, documented in [ssh_config(5)](https://man.openbsd.org/ssh_config). Unix clients only: support in Windows OpenSSH was not checked.

```
Host box
    ControlMaster auto
    ControlPath ~/.ssh/cm-%C
    ControlPersist 10m
```

## A local shortcut

```sh
nb() { ssh -t box nost open "$@"; }
```

`nb work` opens `work`. `nb` alone picks the waiting session, the only one, or shows a list.

## Agent forwarding

A session keeps the `SSH_AUTH_SOCK` it started with. See [Troubleshooting](troubleshooting.md#ssh-or-git-stops-working-after-i-reconnect).
