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
- OpenGL ES 3 through EGL (Mesa), libwayland and libxkbcommon.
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

## Keys

| Key | Action |
|---|---|
| typing | search (any keyboard layout) |
| Up, Down, Ctrl+P, Ctrl+N | move the selection |
| Page Up, Page Down | move by a page |
| Enter, click | start the selected app |
| Escape | close |

Shortcuts work by key position, so they work the same in any layout.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.
