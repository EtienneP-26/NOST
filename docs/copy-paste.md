# Copy and paste per terminal

Two different things:

1. **Selecting and pasting** is done by your terminal. NOST does not capture the mouse.
2. **Copy from a remote command** (`cat file | nost copy`) uses OSC 52. Your local terminal must accept it.

Run `nost doctor` to test the second one. It replaces your clipboard with a test word.

**Every terminal below is untested with NOST.** The notes come from each project's documentation or source, read in December 2026.

| Terminal | OSC 52 copy, per its project | Status with NOST |
|---|---|---|
| Windows Terminal | Support added in [pull request 5823](https://github.com/microsoft/terminal/pull/5823) | untested |
| iTerm2 | Enable "Applications in terminal may access clipboard" in [General settings](https://iterm2.com/documentation-preferences-general.html) | untested |
| kitty | [`clipboard_control`](https://sw.kovidgoyal.net/kitty/conf/#opt-kitty.clipboard_control) allows writing by default | untested |
| WezTerm | Setting and clearing the clipboard is allowed, queries are ignored ([escape sequences](https://wezterm.org/escape-sequences.html)) | untested |
| Alacritty | [`osc52`](https://alacritty.org/config-alacritty.html) under `[terminal]`, default `OnlyCopy` | untested |
| GNOME Terminal | Its library VTE has an [open request for OSC 52](https://gitlab.gnome.org/GNOME/vte/-/issues/2495). Expect `nost copy` not to work | untested |
| Termux | Handled in the [source](https://github.com/termux/termux-app/blob/master/terminal-emulator/src/main/java/com/termux/terminal/TerminalEmulator.java) | untested |

Shortcuts and selection settings for each terminal were not checked here. Use your terminal's usual copy and paste.

## Notes

- `nost copy` accepts at most 1 MiB. Some terminals drop large copies.
- A large or multi-line paste may trigger a warning in some terminals, such as Windows Terminal ([settings](https://learn.microsoft.com/windows/terminal/customize-settings/interaction)).
- Inside tmux, run `set -g set-clipboard on` ([tmux wiki](https://github.com/tmux/tmux/wiki/Clipboard)).
- With GNOME Terminal, select the text with the mouse instead.
- Programs in a session can write your clipboard. To turn it off, see [Security](../SECURITY.md#clipboard-osc-52).
