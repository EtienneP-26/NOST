# Getting started

NOST keeps your terminal sessions running on a remote machine. You can close your SSH connection and come back later. NOST runs on Linux.

Install it on the **remote machine**. Your PC or phone only needs a terminal and SSH.

## Install

### Release binary

Releases are on the [releases page](https://github.com/EtienneP-26/NOST/releases). Version 0.1.0 is being prepared: if the page is empty, use `cargo` below.

The archives are:

- `nost-v0.1.0-x86_64-unknown-linux-musl.tar.gz` for most PCs and servers;
- `nost-v0.1.0-aarch64-unknown-linux-musl.tar.gz` for 64-bit ARM.

`uname -m` tells you which one you need. Download the archive and the `SHA256SUMS` file into the same empty directory. Then check the archive:

```sh
sha256sum -c SHA256SUMS --ignore-missing
```

The line for your archive must end with `OK`. If it does not, do not use the file.

Extract it, then copy the `nost` program into a directory of your `PATH`, such as `~/.local/bin`:

```sh
tar -xzf nost-v0.1.0-x86_64-unknown-linux-musl.tar.gz
```

### With cargo

You need Rust 1.89 or newer.

```sh
cargo install --git https://github.com/EtienneP-26/NOST
```

NOST is **not published on crates.io yet**. `cargo install nost` is not the way to install it.

### Check the install

```sh
nost --version
nost doctor
```

Run `nost doctor` in your SSH terminal. It checks your settings and your clipboard. The clipboard test replaces your clipboard with a test word. See [doctor](commands.md#nost-doctor).

## Your first session

1. Connect to your machine. `user@server` is an example.

   ```sh
   ssh user@server
   ```

2. Create a session named `work`. You are now inside it.

   ```sh
   nost new work
   ```

3. Run something.

   ```
   user@server:~/app$ echo hello from work
   hello from work
   user@server:~/app$
   ```

4. Leave without stopping it: press `Ctrl+\`, release, then press `d`. You can also type `nost detach`.

5. Check that it is still there.

   ```
   $ nost list
   NAME  STATE  REASON  GROUP  LAST ACTIVITY  DIR    COMMAND
   work  idle   -       -      6s ago         ~/app  /bin/bash
   ```

6. Close the SSH connection with `exit`. The session keeps running.

`Ctrl+\` is hard to type on some keyboards, such as French AZERTY or a phone. You can [change it](commands.md#configtoml):

```toml
[keys]
prefix = "ctrl-g"
```

## Coming back

Connect again, then enter your session:

```sh
ssh user@server
nost open work
```

You see the screen and the recent history again. `nost open` without a name picks the session that waits for you, or shows a list:

```
$ nost open
1) logs  idle
2) work  idle
number (q to quit):
```

In one step from your PC:

```sh
ssh -t user@server nost open work
```

`-t` gives NOST a terminal. It was tested over a real OpenSSH connection to a Debian container. If the server answers that `nost` is not found, use the full path, such as `~/.local/bin/nost`.

### Several sessions

Inside a session:

- `nost new logs` creates a second one and switches to it;
- `nost open work` switches back;
- `Ctrl+\` then `s` shows the list.

### If sessions disappear after logout

Run `nost doctor` and read the `logout survival` line. See [Troubleshooting](troubleshooting.md#my-sessions-are-gone-after-logout). Sessions never survive a reboot.

## Copy and paste

- **Select with your mouse or finger**, as in any terminal. NOST does not capture the mouse.
- **Paste** as usual.
- **Copy from a command** on the remote machine, to your local clipboard:

  ```sh
  cat ~/.ssh/id_ed25519.pub | nost copy
  ```

The last one needs a local terminal that accepts OSC 52. Real terminals such as Windows Terminal, iTerm2 or Termux have not been tested yet. `nost doctor` tells you if it works. See [Troubleshooting](troubleshooting.md#copy-does-not-reach-my-local-clipboard).

## When you are done

```sh
nost stop work
```

This stops every program in the session.

## Next steps

- [Concepts](concepts.md): states, groups, history.
- [Command reference](commands.md).
- [Troubleshooting](troubleshooting.md).
- Using an AI agent? Read [the agent guide](for-agents.md) and [Security](../SECURITY.md).
