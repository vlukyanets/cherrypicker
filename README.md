# cherrypicker

An application launcher for Wayland, written in Rust.

Status: early development. It finds your applications with their icons, matches them
fuzzily as you type and starts the one you pick. Input methods and screen reader
support are not there yet.

Matching works like fzf: `ffx` finds Firefox, `vsc` Visual Studio Code. Words in the
query match separately, in any order. The name counts most; generic names, keywords
and the program name (`nautilus` finds Files) count too.

Apps you start often and recently rank higher, and come first when the query is empty.
The history is in `~/.local/state/cherrypicker/history` (or under `$XDG_STATE_HOME`), one
app per line; it fades by half every week and can be deleted at any time.

Icons come from your icon theme: `gtk-icon-theme-name` in GTK's `settings.ini`
(`~/.config/gtk-4.0` or `gtk-3.0`), otherwise the GNOME setting read with `gsettings`,
otherwise `hicolor`. PNG and SVG icons are shown; XPM and gzipped SVG are not.

## Requirements

- A Wayland compositor with the wlr-layer-shell protocol (niri, Sway, Hyprland, river,
  KDE Plasma, …).
- fontconfig: `fc-match` finds fonts by name and for characters the built-in fonts
  lack; libfontconfig picks the face of a font file named in `font` by `font_pattern`.
- libxkbcommon. No GPU is used: the window is drawn on the CPU, which keeps memory
  around 25 MB.
- For apps with `Terminal=true`: `xdg-terminal-exec`, or one of kitty, foot, alacritty,
  wezterm, ghostty, konsole, gnome-terminal, xterm.

## Build and run

```sh
cargo build --release
./target/release/cherrypicker
```

Bind it to a key in your compositor, for example in niri:

```kdl
binds {
    Mod+D { spawn "/path/to/cherrypicker"; }
}
```

`cherrypicker --tab power` opens it on the Power tab (or `windows`, `commands`,
`apps`), for a key of its own:

```kdl
binds {
    Mod+Shift+E { spawn "/path/to/cherrypicker" "--tab" "power"; }
}
```

Pressing the key again closes the launcher: a new cherrypicker closes the open one
and exits. They find each other through `cherrypicker.lock` and `cherrypicker.sock` in
`$XDG_RUNTIME_DIR`; there is no daemon.

## Starting apps

Every app starts in its own systemd scope (`app-cherrypicker-<app>-<pid>.scope` in
`app.slice`), so it is not part of the launcher: a crash or an out-of-memory kill of
one does not take the other down, and `systemctl --user` shows the app by name. Without
a user systemd, apps still start, just without a scope. The compositor gets an
activation token, so the new window gets focus.

Apps whose desktop file says `DBusActivatable=true` (Nautilus and other GNOME apps,
for example) are asked over D-Bus to open a window, as the desktop entry spec says: a
running app shows its window instead of a second copy starting, and one that is not
running is started by the session bus in its own systemd unit. If the app installs no
D-Bus service, it is started from its `Exec` line like any other.

## dmenu mode

`cherrypicker --dmenu` shows the lines it reads from stdin and prints the one you pick
to stdout, for scripts:

```sh
printf 'Firefox\nFiles\nTerminal\n' | cherrypicker --dmenu --prompt "Open"
cliphist list | cherrypicker --dmenu | cliphist decode | wl-copy
```

Shift+Enter, or Enter when no line matches, prints what you typed instead. Escape
exits with status 1 and prints nothing. The window opens while stdin is still being
read. A dmenu picker stays out of the launcher's toggle: it does not close an open
launcher, and the launcher key does not close it.

Options for scripts, as fuzzel and rofi have them:

| Option | Does |
|---|---|
| `-p`, `--prompt TEXT` | shows TEXT in the empty search field |
| `--index` | prints the number of the picked line in the input (from 0), or -1 for typed text |
| `--only-match` (`-no-custom`, `--require-match`) | picks only from the lines; what you type alone is never printed |
| `--password` | shows dots for what you type: `cherrypicker --dmenu --password -p Passphrase </dev/null` |
| `-b` | opens at the bottom of the screen, as dmenu does |

dmenu's other options for its look and placement (`-i`, `-f`, `-l`, `-m`, `-fn`, `-nb`,
`-nf`, `-sb`, `-sf`, `-w`) are accepted and do nothing, so scripts written for dmenu
run unchanged; the look comes from the settings below.

## Settings

Optional, in `~/.config/cherrypicker/config.toml` (or under `$XDG_CONFIG_HOME`). Every
key has a default; this file lists them all:

```toml
[ui]
theme = "dark"       # or "light"
# font = "JetBrains Mono"   # a name as `fc-list : family` shows it, or a font file
                            # (`~/` is your home); the built-in Hack when unset
# font_pattern = "style=Medium"   # the face, in fontconfig's syntax (`weight=bold`,
                            # `style=Light:width=condensed`): added to a name, or
                            # chosen among the faces of a font file (a .ttc has several)
# font_index = 0            # or the face of a font file by its number, which is quicker:
                            # `fc-query -f '%{index} %{style}\n' FILE` lists them
font_size = 16       # list titles; the search field and the details scale with it
# For characters the built-in fonts lack (Chinese, Japanese, Thai, …). When unset,
# fc-match finds one, only once such a character is on screen.
# fallback_font = "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc"
fallback_font_index = 0   # the face inside a .ttc collection
# Colours replace the theme's, as "#rrggbb" or "#rrggbbaa". The dark theme's are:
# background = "#1e1f24"
# border = "#3a3c45"
# selected = "#344a7a"
# hovered = "#2a2c34"
# text = "#eceef2"
# dim_text = "#9a9eaa"
# and the light theme's: background "#f4f5f7", border "#c4c8d0", selected "#c9d7f3",
# hovered "#e4e7ec", text "#1c1e24", dim_text "#5d6270".

[window]
width = 640
height = 440
corner_radius = 14
position = "center"   # or top, bottom, left, right, top-left, top-right, bottom-left,
                      # bottom-right; panels keep their room
margin = 0            # the distance from the screen edges it keeps to

[list]
row_height = 48
icon_size = 32
rows_per_notch = 2   # how far one mouse wheel notch scrolls

[icons]
# theme = "Papirus-Dark"   # detected from GTK settings when unset

[launch]
# terminal = ["foot"]      # for Terminal=true apps; the app's command is appended

[power]
# Commands of your own for the Power tab; logind is used when unset.
# lock = ["swaylock", "-f"]
# logout = ["niri", "msg", "action", "quit"]
# suspend = ["systemctl", "suspend"]
# hibernate = ["systemctl", "hibernate"]
# reboot = ["systemctl", "reboot"]
# poweroff = ["systemctl", "poweroff"]
```

A mistake in the file is reported on stderr and the defaults are used, so the launcher
always opens.

## Keys

| Key | Action |
|---|---|
| typing | search (any keyboard layout) |
| Up, Down, Ctrl+P, Ctrl+N | move the selection |
| Page Up, Page Down | move by a page |
| Ctrl+V, Shift+Insert | paste from the clipboard (line breaks become spaces) |
| Enter, click | start the selected app, or bring up the selected window |
| Shift+Enter | run the selected command in a terminal |
| Tab, Shift+Tab, click on a tab | switch between the apps, the open windows, the commands and the power actions |
| Right at the end of the query, right click, click on › | list the app's actions |
| Escape, Left at the start of the query, Backspace in an empty query | back from the actions to the apps |
| Escape | close |

Apps marked with › have actions ("New Private Window" in Firefox, "New Window" in a
terminal); the query then searches the actions, and Enter starts the selected one.

Tab lists the open windows, with the name and icon of their app; Enter brings the
selected one up, on whatever workspace it is. The query stays as it was, so `fire` and
Tab shows whether Firefox is already open. The windows come from the
wlr-foreign-toplevel-management protocol (niri, Sway, Hyprland, labwc, Wayfire); on
compositors without it (GNOME, KDE Plasma) there is no window list.

The Commands tab lists the programs on your `PATH`. The first word of the query finds
the program and the rest are its arguments: `ping 1.1.1.1` runs `ping 1.1.1.1`. A
command that is not listed (a path, a pipe) runs as typed. Commands run through
`/bin/sh` in your home directory, in their own systemd scope like apps; Shift+Enter runs
one in a terminal instead (the terminal closes when the command ends).

The Power tab locks the screen, suspends, hibernates, logs out, restarts and shuts
down through systemd-logind, offering only what logind allows on this machine. Log out,
restart and shut down ask for a second Enter. Locking through logind needs a locker that
listens for it (swayidle and hypridle do); otherwise set your own `lock` command in the
`[power]` section below. Any action can have a command of its own there; one that has
is offered even when logind would not allow it.

Shortcuts work by key position, so they work the same in any layout.

The launcher does not take the keyboard from other windows: click another window to
type or copy there, then click the launcher to go on (to paste what you copied, say).
It stays open until you start an app or press Escape.

The window does not wait for the app list: the list is read while the window opens.
When the disk is slow (the first start after boot) the list shows up a moment later,
and what you typed meanwhile, Enter included, applies to it.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.
