# Working on cherrypicker

cherrypicker is an application launcher for Wayland in Rust (a fuzzel / rofi / wofi /
Noctalia launcher alternative): a layer-shell window that finds desktop applications
and launches them correctly.

Status: a first usable version (fuzzy search and icons; no IME). The architecture
below is the plan; update this file when the code diverges from it.

## Stack

- Rust, edition 2024, stable toolchain (`rust-toolchain.toml`). Licence `MIT OR Apache-2.0`.
- UI: egui (its AccessKit tree is exported over AT-SPI with `accesskit_unix`), drawn on
  the CPU by our own rasterizer (`crates/ui/src/raster.rs`) into `wl_shm` buffers. No
  GL: EGL loads the GPU drivers, about 70 MB of memory for a window that redraws only
  when something changes.
- Wayland: our own client code on the raw protocol bindings (`wayland-client`,
  `wayland-protocols`, `wayland-protocols-wlr`) and `xkbcommon`. No client toolkits or
  windowing frameworks: no smithay-client-toolkit, winit, eframe, iced, GTK, Qt.
- Scope of the first version: desktop applications (plus their actions) and a list of
  the open windows to switch to (wlr-foreign-toplevel-management). Calculator, emoji
  and the like come later, if ever.

## Repository rules

- Everything in the repository is in English: code, comments, docs, commit messages.
- The default branch is `master`.
- Design specs and implementation plans are not kept in the repository (no `docs/` folder).
- Commit messages follow Conventional Commits (`feat(match): …`, `fix(launch): …`,
  `ci: …`, `!` for breaking changes). The body explains why, not what the diff shows.
  An agent may add a `Co-Authored-By:` line; no other trailers (no session links).
- One logical change per commit. Every commit builds and passes the checks below.
- Pushing is done when the owner asks. Tags and releases need the owner's explicit
  approval every time.
- The package version (`workspace.package.version`) is the owner's: never bump it.
- Never put personal data (e-mails, names, machine paths, lists of installed apps)
  into the repository, logs, test fixtures or requests to external services.

## Before every commit

```sh
cargo fmt --all
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
```

Linux only. No other platforms are a goal.

## Architecture (planned)

| Crate | Role | May depend on |
|---|---|---|
| `crates/desktop` (`cherrypicker-desktop`) | XDG base dirs, `.desktop` parsing, desktop-file-ID shadowing, `Exec` field codes, actions, icon theme lookup | — |
| `crates/match` (`cherrypicker-match`) | Query normalisation, keyboard-layout transliteration, fuzzy scoring, frecency. Pure | — |
| `crates/index` (`cherrypicker-index`) | Builds the entry list, on-disk cache and launch history, invalidation by mtime / inotify | desktop, match |
| `crates/launch` (`cherrypicker-launch`) | Spawning: transient systemd scope over D-Bus, clean env and fds, xdg-activation token, terminal apps, D-Bus activation | desktop |
| `crates/ui` (`cherrypicker-ui`) | Wayland client (layer-shell, outputs, scale), egui drawn on the CPU into `wl_shm`, keyboard (xkb), text-input-v3 (IME), AccessKit | match |
| `bins/cherrypicker` | CLI, config, glue | all |

Internal crates are added as dependencies when the code first uses them (cargo warns
about unused ones).

- `match` is pure: no I/O, no clock (time is passed in), no Wayland. Ranking bugs are
  reproduced as unit tests there, with the query and the candidate list in the test.
- `desktop` parsing is pure over strings; the file-system walk is a thin layer on top,
  so the spec cases are tested without touching the real `/usr/share`.
- The UI never blocks: the window appears before the index is ready and keystrokes typed
  meanwhile are kept and applied.
- A launched app must never belong to the launcher: its own systemd scope, no inherited
  fds, no launcher-specific env vars. Closing or crashing cherrypicker must not touch it.
- Shortcuts are bound to physical keys (keycodes), so they work in any layout.

## Decisions that need the owner

Ask before changing any of these, and before other choices that are hard to revert
(new heavy dependencies, a resident daemon, data formats on disk, plugin interfaces,
publishing):

- Every new dependency: prefer protocol bindings and small focused crates over
  frameworks; ask before adding anything that brings its own event loop or toolkit.
- Cold start with an on-disk cache, no resident daemon.
- Typing in the wrong layout still finds the app (`ашкуащч` → Firefox); both the
  localized and the untranslated names are searched.
- Ranking is frecency with decay, not a plain launch counter.
- Extensions talk to cherrypicker over a process/stdin protocol, not loaded `.so` files.
- One config file (TOML) for behaviour and theme; no CSS.
- Screen reader support (AT-SPI) is a goal: no other Wayland launcher has it.
- Fuzzy matching is our own (in `match`), not a matcher crate: the ranking is tuned for
  a launcher and the layout transliteration plugs into it.
- Launch history (frecency) is a plain TSV file in `$XDG_STATE_HOME/cherrypicker/`,
  bounded in size.
- Launched apps go into their own systemd scope through zbus (StartTransientUnit).
- The CJK fallback font is found with `fc-match` off the startup path; the config can
  name a file instead.
- Config: `$XDG_CONFIG_HOME/cherrypicker/config.toml`, read with `toml` + `serde`.

## How changes are made

- Find the root cause before fixing anything. Reproduce first; do not stack guesses.
- Test-driven: write the test, see it fail for the expected reason, then fix.
  Every bug fix comes with a regression test. A test that passes before the fix
  proves nothing; check that it fails on the old code.
- Tests must not depend on timing luck: wait for a condition, not for a fixed sleep.
  A flaky test is a bug to investigate, not to retry.
- Pure logic (ranking, parsing, `Exec` expansion, layout mapping) goes into functions
  that can be unit-tested without a compositor.
- Startup time is a feature: measure it (time to first frame) when touching the
  startup path, and say the numbers in the commit body.
- Keep scope tight: do what was asked, mention other problems found instead of
  silently fixing them in the same commit.
- Verify before claiming: run the checks, look at real output. Say plainly what was
  not verified (e.g. not looked at by eye on a real compositor, not tried with fcitx5).
- When the user-visible behaviour changes, update README.md and TESTING.md.

## Code style

- `rustfmt.toml` sets `use_small_heuristics = "Max"`; run `cargo fmt`.
- Doc comments say why and what for; no comments that repeat the code.
- No `unwrap()` outside tests; `expect("…")` only for real invariants.
- User-facing texts are short, concrete English sentences that tell what to do next.
- Files the app writes are bounded: the cache and the history have a size limit.
