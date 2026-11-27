# Testing cherrypicker

## Automated

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
```

Tests that need a user systemd and a session bus (starting apps in their own scope,
D-Bus activation) or logind (what the power tab offers) are ignored by default; on a desktop, run them with:

```sh
cargo test -p cherrypicker-launch -- --ignored
```

## By hand

The window needs a real compositor. Run `cargo run --release` from a terminal and check:

1. A dark panel opens in the middle of the screen with the search field focused and
   the first app selected. Icons appear within a moment, from your icon theme. On an
   output with a fractional scale (1.25, 1.5) the panel has the same size as on one
   with scale 1, relative to other windows, and text and icons are sharp.
   With `[ui]` `theme = "light"` in the config the panel is light with dark text, the
   search field white; `font_size = 20` makes all the text larger. `font = "Noto Sans"`
   (any family from `fc-list : family`) draws the text in that font from the first
   frame; a name no font has prints a message and keeps the built-in one. A font
   file with `font_pattern`, e.g. `font = "/usr/share/fonts/inter/Inter.ttc"` and
   `font_pattern = "style=Bold"`, draws that face of the collection; so does
   `font_index` with the number `fc-query -f '%{index} %{style}\n'` gives it. A font
   copied to `~/.local/share/fonts` and named as `font = "~/.local/share/fonts/…"`
   is found. With `[window]` `position = "top"` and `margin = 40` the panel opens at the
   top, 40 pixels below a top bar (not over it); `"bottom-right"` puts it in that
   corner.
2. Typing filters the list; Backspace held down repeats.
3. Typing in another layout (e.g. Russian) enters that text; Ctrl+A still selects all.
   Ctrl+V pastes text copied elsewhere (try `printf 'fire\nfox' | wl-copy`: it
   becomes `fire fox`), in any layout.
4. Up/Down and Page Up/Page Down move the selection and keep it in view; the mouse
   wheel scrolls.
5. Enter starts the selected app and the launcher closes; so does a click on a row.
6. Firefox has a › at the right of its row. Right at the end of the query (or a right
   click, a click on the ›) lists its actions under "‹ Firefox"; typing `priv` leaves
   "New Private Window", and Enter opens a private window. Escape goes back to the
   apps with the query as it was; a second Escape closes the launcher.
   Tab and Shift+Tab switch between Apps and Windows (on niri, Sway, Hyprland; no
   Windows tab on GNOME or KDE). Windows lists the open windows with their app's icon
   and name, the query kept; Enter on a window on another workspace focuses it there.
   Tab as the very first key, then typing: the text goes into the field.
   The Commands tab lists the programs on `PATH`. `notify-send hi there` shows a
   notification; `htop` with Shift+Enter opens it in a terminal; `ls ~ | wc -l >
   /tmp/n` (not listed) runs as typed and writes the file.
   The Power tab lists Lock, Suspend, Hibernate (only with swap to resume from), Log
   Out, Restart, Shut Down, with icons. Enter on Shut Down shows "Press Enter again to
   shut down" and does nothing yet; Up then Down takes that back. Lock locks the screen
   (with a `lock` command in `[power]`, that command runs instead). An action with a
   command of its own in `[power]` (`hibernate = ["notify-send", "hibernate"]`, say) is
   listed even where logind does not allow it, and runs that command.
7. A `Terminal=true` app (btop, htop) opens in a terminal. A started app has its own
   scope: `systemctl --user list-units 'app-cherrypicker-*'` lists it, and it keeps
   running after `pkill cherrypicker`.
   A `DBusActivatable=true` app with a D-Bus service (Nautilus) opens a window, and
   starting it again while it runs brings up that window rather than a second process
   (`pgrep -c nautilus` stays 1); its cgroup is `app-dbus-…` (see `/proc/<pid>/cgroup`).
8. Running cherrypicker again while it is open closes it, and the second one exits
   too; a third run opens it again. After `pkill -9 cherrypicker` it still opens.
   `cherrypicker --tab power` opens on the Power tab, `--tab windows` on the windows
   (on GNOME and KDE, which do not list them, on the apps); Tab goes on from there,
   and the windows have their apps' names and icons.
9. `printf 'one\ntwo\nthree\n' | cherrypicker --dmenu -p Pick` shows the three lines
   under "Pick"; `tw` and Enter prints `two`, Shift+Enter prints `tw`, Escape prints
   nothing and `echo $?` says 1. With the launcher open, a dmenu picker opens too and
   neither closes the other. With `--index`, `tw` and Enter prints `1`; with
   `--only-match`, Enter on `xyz` does nothing; with `--password`, the field shows dots;
   with `-b`, the picker opens at the bottom of the screen.
   `dmenu`-style options (`-i -l 10 -nb '#222'`) are taken without complaint.
10. Escape closes the launcher without starting anything. With the launcher open, click
   another window: it gets the keyboard (copy a word there with Ctrl+C); click the
   launcher again and Ctrl+V pastes that word.
11. After starting an app, `~/.local/state/cherrypicker/history` has a line for it, and
   the next time it is near the top of the list.
12. With a cold disk cache (`sync; echo 3 | sudo tee /proc/sys/vm/drop_caches`), type
   `fire` and Enter right after starting: the window opens at once, perhaps with
   "Loading applications…", and Firefox starts once the list is read.
13. While the window is open and idle, even with the mouse over it, the process uses no
   CPU:
   `awk '{print $14+$15}' /proc/$(pgrep -n cherrypicker)/stat` stays the same.
