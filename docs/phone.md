# Phone and Termux

**Untested.** NOST has not been run from a phone. NOST stays on the server. The phone is only an SSH client.

## Set up Termux (Android)

1. Install Termux, for example from [F-Droid](https://f-droid.org/en/packages/com.termux/). See the [Termux README](https://github.com/termux/termux-app#installation) for other sources. Do not mix sources.
2. Install the SSH client:

   ```sh
   pkg install openssh
   ```

3. Connect and open a session:

   ```sh
   ssh -t user@server nost open work
   ```

## Keys

The default prefix `Ctrl+\` is awkward on a phone. On the server, set a letter in `~/.config/nost/config.toml`:

```toml
[keys]
prefix = "ctrl-g"
```

How to type `Ctrl` in Termux depends on its extra keys row: see the [Termux wiki](https://wiki.termux.dev/wiki/Touch_Keyboard). You can also type `nost detach` or just close Termux: the session keeps running.

## Small screen

- `nost list` shows each session on several lines on a narrow terminal.
- The latest client to attach or type sets the session size. Your PC view may reflow after you use the phone.
- `nost open work --read-only` watches without resizing.
- A smaller replay makes attaching lighter: lower `replay` under `[history]`. It applies to new sessions.

## Copy

The Termux source handles OSC 52 ([TerminalEmulator.java](https://github.com/termux/termux-app/blob/master/terminal-emulator/src/main/java/com/termux/terminal/TerminalEmulator.java)), so `nost copy` should reach the Android clipboard. This is untested. See [copy-paste](copy-paste.md).

## iPhone and iPad

Not checked. Any SSH client with a terminal should be able to run `nost`. OSC 52 support depends on the app.
