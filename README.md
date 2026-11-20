# cherrypicker

An application launcher for Wayland, written in Rust.

Status: early development. It finds your applications, filters them as you type and
starts the one you pick. Fuzzy matching, icons, input methods and screen reader
support are not there yet.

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
| typing | filter the list (any keyboard layout) |
| Up, Down, Ctrl+P, Ctrl+N | move the selection |
| Page Up, Page Down | move by a page |
| Enter, click | start the selected app |
| Escape | close |

Shortcuts work by key position, so they work the same in any layout.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.
