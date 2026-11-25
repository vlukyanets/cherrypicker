//! Launching apps so they never belong to the launcher: own systemd scope, clean env
//! and fds, xdg-activation token, terminal apps, D-Bus activation.
//!
//! Apps with `DBusActivatable=true` are started by the session bus ([`dbus`]); the others
//! from their command line (with a terminal for `Terminal=true`), detached, in their own
//! systemd scope ([`scope`]).

pub mod dbus;
pub mod power;
pub mod scope;

use std::fmt;
use std::path::Path;
use std::process::{Command, Stdio};

use cherrypicker_desktop::entry::{Action, DesktopEntry};
use cherrypicker_desktop::exec::{self, ExecContext, ExecError};

/// Terminals and how each takes a command, tried in this order. `xdg-terminal-exec`
/// comes first: it is the standard way to honour the user's choice.
const TERMINALS: [&[&str]; 9] = [
    &["xdg-terminal-exec"],
    &["kitty"],
    &["foot"],
    &["alacritty", "-e"],
    &["wezterm", "start", "--"],
    &["ghostty", "-e"],
    &["konsole", "-e"],
    &["gnome-terminal", "--"],
    &["xterm", "-e"],
];

#[derive(Debug)]
pub enum LaunchError {
    /// The entry (or action) has no `Exec`, and it was not started over D-Bus.
    NoExec,
    Exec(ExecError),
    /// `Terminal=true` but none of the known terminals is installed.
    NoTerminal,
    Spawn(std::io::Error),
    /// Asked the bus to start the app, and the bus or the app said no.
    DBus(String),
}

impl fmt::Display for LaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LaunchError::NoExec => f.write_str("the app has no Exec line to start it with"),
            LaunchError::Exec(error) => write!(f, "{error}"),
            LaunchError::NoTerminal => {
                f.write_str("the app needs a terminal; install xdg-terminal-exec")
            }
            LaunchError::Spawn(error) => write!(f, "could not start the app: {error}"),
            LaunchError::DBus(error) => write!(f, "could not start the app over D-Bus: {error}"),
        }
    }
}

impl std::error::Error for LaunchError {}

/// The command line for `entry`, or for one of its actions. Terminal apps run in
/// `terminal` (a command the app's command line is appended to) when given, otherwise
/// in the first known terminal for which `is_installed` says yes.
pub fn command(
    entry: &DesktopEntry,
    action: Option<&Action>,
    terminal: Option<&[String]>,
    is_installed: impl Fn(&str) -> bool,
) -> Result<Vec<String>, LaunchError> {
    let exec = match action {
        Some(action) => action.exec.as_deref(),
        None => entry.exec.as_deref(),
    }
    .ok_or(LaunchError::NoExec)?;
    let location = entry.path.to_str();
    let icon = action.and_then(|action| action.icon.as_deref()).or(entry.icon.as_deref());
    let context = ExecContext { name: &entry.name, icon, location };
    let argv = exec::expand(exec, &context).map_err(LaunchError::Exec)?;
    if !entry.terminal {
        return Ok(argv);
    }
    in_terminal(argv, terminal, is_installed)
}

/// `argv` run in `terminal` when given, otherwise in the first known terminal for which
/// `is_installed` says yes.
fn in_terminal(
    argv: Vec<String>,
    terminal: Option<&[String]>,
    is_installed: impl Fn(&str) -> bool,
) -> Result<Vec<String>, LaunchError> {
    if let Some(terminal) = terminal.filter(|terminal| !terminal.is_empty()) {
        return Ok(terminal.iter().cloned().chain(argv).collect());
    }
    let terminal = TERMINALS
        .iter()
        .find(|terminal| is_installed(terminal[0]))
        .ok_or(LaunchError::NoTerminal)?;
    Ok(terminal.iter().map(|part| part.to_string()).chain(argv).collect())
}

/// The shell command line for a command picked from the list: `program` with what was
/// typed after the query's first word as its arguments (`ping 1.1.1.1` with `ping`
/// picked), or the query as typed when no program was picked.
pub fn command_line(program: Option<&str>, query: &str) -> String {
    let Some(program) = program else { return query.trim().to_string() };
    let arguments = query.trim().split_once(char::is_whitespace).map(|(_, rest)| rest.trim());
    match arguments {
        Some(arguments) if !arguments.is_empty() => format!("{} {arguments}", quote(program)),
        _ => quote(program),
    }
}

/// `word` as one shell word: as it is when nothing in it is special, else single-quoted.
fn quote(word: &str) -> String {
    let plain = !word.is_empty()
        && word.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._+-/,:@%=".contains(&byte));
    if plain { word.to_string() } else { format!("'{}'", word.replace('\'', r"'\''")) }
}

/// The argv running the shell command `line` with `/bin/sh`, so `~`, `$VAR` and pipes
/// work as typed; in a terminal (see [`command`]) when `terminal_wanted`.
pub fn shell_command(
    line: &str,
    terminal_wanted: bool,
    terminal: Option<&[String]>,
    is_installed: impl Fn(&str) -> bool,
) -> Result<Vec<String>, LaunchError> {
    if line.trim().is_empty() {
        return Err(LaunchError::Exec(ExecError::Empty));
    }
    let argv = vec!["/bin/sh".to_string(), "-c".to_string(), line.to_string()];
    if terminal_wanted { in_terminal(argv, terminal, is_installed) } else { Ok(argv) }
}

/// The variables apps read an activation token from: `XDG_ACTIVATION_TOKEN` (Wayland)
/// and `DESKTOP_STARTUP_ID` (startup notification, read by older toolkits).
const TOKEN_VARIABLES: [&str; 2] = ["XDG_ACTIVATION_TOKEN", "DESKTOP_STARTUP_ID"];

/// The systemd scope to start an app in.
#[derive(Debug, Clone, Copy)]
pub struct Scope<'a> {
    /// The app id: the desktop file ID without `.desktop`.
    pub app_id: &'a str,
    /// Shown by `systemctl --user status`; the app's name.
    pub description: &'a str,
}

/// What happened besides the app starting.
#[derive(Debug, Default)]
pub struct Launched {
    /// Why the app could not be put into its own scope; it runs anyway.
    pub scope_error: Option<String>,
}

/// Holds the process until the scope is set up, then becomes the app in place (`exec`
/// keeps the PID, so the app starts inside the scope). `read` also returns at EOF, so
/// the app starts even if the launcher dies first.
const GATE_SCRIPT: &str = r#"read -r _; exec "$0" "$@" </dev/null"#;

/// Starts `argv` detached: its own process group, no stdio. The launcher exits right
/// after, so the child is not waited for. `activation_token` lets the compositor focus
/// the app's window; without one, a token the launcher itself was started with is not
/// passed on (it was meant for the launcher).
///
/// With a `scope`, the app is started through a `/bin/sh` gate that waits until systemd
/// has moved it into its own scope, so the app never runs as part of the launcher; if
/// that fails, it starts anyway and the reason is in [`Launched::scope_error`]. (Waiting
/// in `pre_exec` instead would deadlock: `Command::spawn` waits for the `exec`.)
pub fn spawn(
    argv: &[String],
    working_dir: Option<&str>,
    activation_token: Option<&str>,
    scope: Option<Scope<'_>>,
) -> Result<Launched, LaunchError> {
    let (program, args) = argv.split_first().ok_or(LaunchError::Exec(ExecError::Empty))?;
    let gate = match scope {
        Some(_) => Some(
            rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)
                .map_err(|error| LaunchError::Spawn(error.into()))?,
        ),
        None => None,
    };
    let mut command = match &gate {
        Some(_) => {
            let mut command = Command::new("/bin/sh");
            command.arg("-c").arg(GATE_SCRIPT).arg(program);
            command
        }
        None => Command::new(program),
    };
    command.args(args).stdout(Stdio::null()).stderr(Stdio::null());
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    for variable in TOKEN_VARIABLES {
        match activation_token {
            Some(token) => command.env(variable, token),
            None => command.env_remove(variable),
        };
    }
    if let Some(dir) = working_dir.filter(|dir| Path::new(dir).is_dir()) {
        command.current_dir(dir);
    }
    let (Some(scope), Some((gate_read, gate_write))) = (scope, gate) else {
        command.stdin(Stdio::null()).spawn().map_err(LaunchError::Spawn)?;
        return Ok(Launched::default());
    };
    let child = command.stdin(Stdio::from(gate_read)).spawn().map_err(LaunchError::Spawn)?;
    let pid = child.id();
    let unit = scope::unit_name(scope.app_id, pid);
    let scope_error = match scope::start(&unit, scope.description, pid) {
        Ok(()) if scope::wait_until_in(&unit, pid) => None,
        Ok(()) => Some(format!("{unit} was created but the app did not move into it in time")),
        Err(error) => Some(error),
    };
    // Opens the gate; closing our end right after also means EOF for the `read`.
    let _ = rustix::io::write(&gate_write, b"\n");
    drop(gate_write);
    Ok(Launched { scope_error })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cherrypicker_desktop::locale::Locales;

    fn entry(extra: &str) -> DesktopEntry {
        let text = format!(
            "[Desktop Entry]\nType=Application\nName=Top\nIcon=top-icon\nExec=btop --title %c %i %U\nActions=a;\n{extra}\n\
             [Desktop Action a]\nName=A\nExec=btop --action\n"
        );
        DesktopEntry::parse(
            &text,
            "top.desktop",
            Path::new("/apps/top.desktop"),
            &Locales::default(),
        )
        .expect("valid entry")
    }

    #[test]
    fn expands_the_exec_line() {
        let argv = command(&entry(""), None, None, |_| false).expect("command");
        assert_eq!(argv, ["btop", "--title", "Top", "--icon", "top-icon"]);
    }

    #[test]
    fn uses_the_action_exec() {
        let entry = entry("");
        let argv = command(&entry, Some(&entry.actions[0]), None, |_| false).expect("command");
        assert_eq!(argv, ["btop", "--action"]);
    }

    #[test]
    fn wraps_terminal_apps_in_the_first_installed_terminal() {
        let entry = entry("Terminal=true");
        let argv =
            command(&entry, None, None, |program| program == "alacritty" || program == "xterm")
                .expect("command");
        assert_eq!(argv[..3], ["alacritty", "-e", "btop"]);
        let argv = command(&entry, None, None, |program| {
            program == "xdg-terminal-exec" || program == "kitty"
        })
        .expect("command");
        assert_eq!(argv[..2], ["xdg-terminal-exec", "btop"]);
        assert!(matches!(command(&entry, None, None, |_| false), Err(LaunchError::NoTerminal)));
    }

    fn environment_of_child(token: Option<&str>) -> String {
        let dir = tempfile::tempdir().expect("temp dir");
        let out = dir.path().join("env");
        let script =
            format!("echo \"$XDG_ACTIVATION_TOKEN|$DESKTOP_STARTUP_ID|$PWD\" > {}", out.display());
        let argv = ["sh".to_string(), "-c".to_string(), script];
        spawn(&argv, Some("/"), token, None).expect("spawned");
        // The child is detached; wait for its file instead of for the child.
        for _ in 0..200 {
            if let Ok(text) = std::fs::read_to_string(&out)
                && text.ends_with('\n')
            {
                return text;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the child did not write its environment");
    }

    /// One test for both cases: `set_var` must not run while another thread spawns.
    #[test]
    fn passes_the_activation_token_but_not_one_meant_for_the_launcher() {
        assert_eq!(environment_of_child(Some("tok-1")), "tok-1|tok-1|/\n");
        // SAFETY: no other test in this crate spawns processes or reads the environment,
        // and this one is sequential.
        unsafe { std::env::set_var("XDG_ACTIVATION_TOKEN", "stale") };
        assert_eq!(environment_of_child(None), "||/\n");
    }

    /// Needs a user systemd and a session bus; run with `--ignored` on a desktop.
    #[test]
    #[ignore = "needs a user systemd"]
    fn the_app_is_in_its_scope_before_it_runs() {
        let dir = tempfile::tempdir().expect("temp dir");
        let out = dir.path().join("cgroup");
        let script = format!("cat /proc/self/cgroup > {}.part && mv {0}.part {0}", out.display());
        let argv = ["sh".to_string(), "-c".to_string(), script];
        let scope = Scope { app_id: "cherrypicker-spawn-test", description: "cherrypicker test" };
        let launched = spawn(&argv, None, None, Some(scope)).expect("spawned");
        assert_eq!(launched.scope_error, None);
        for _ in 0..200 {
            if let Ok(cgroup) = std::fs::read_to_string(&out) {
                assert!(
                    cgroup.contains("/app.slice/app-cherrypicker-cherrypicker\\x2dspawn\\x2dtest-"),
                    "{cgroup}"
                );
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the child did not write its cgroup");
    }

    #[test]
    fn a_picked_command_gets_the_typed_arguments() {
        assert_eq!(command_line(Some("ping"), "pin 1.1.1.1  -c 3 "), "ping 1.1.1.1  -c 3");
        assert_eq!(command_line(Some("htop"), "  hto "), "htop");
        assert_eq!(command_line(None, " ls ~ | wc -l "), "ls ~ | wc -l");
    }

    #[test]
    fn program_names_the_shell_would_change_are_quoted() {
        assert_eq!(command_line(Some("["), "[ -d /tmp ]"), "'[' -d /tmp ]");
        assert_eq!(command_line(Some("it's"), "it"), r"'it'\''s'");
        assert_eq!(command_line(Some("x86_64-linux-gnu-gcc-14"), "gcc"), "x86_64-linux-gnu-gcc-14");
    }

    #[test]
    fn commands_run_in_the_shell_and_in_a_terminal_on_request() {
        let argv = shell_command("ls ~", false, None, |_| true).expect("command");
        assert_eq!(argv, ["/bin/sh", "-c", "ls ~"]);
        let argv = shell_command("htop", true, None, |program| program == "foot").expect("command");
        assert_eq!(argv, ["foot", "/bin/sh", "-c", "htop"]);
        assert!(matches!(shell_command(" ", false, None, |_| true), Err(LaunchError::Exec(_))));
    }

    #[test]
    fn a_configured_terminal_wins() {
        let entry = entry("Terminal=true");
        let terminal = ["foot".to_string(), "--app-id=tui".to_string()];
        let argv = command(&entry, None, Some(&terminal), |_| true).expect("command");
        assert_eq!(argv[..3], ["foot", "--app-id=tui", "btop"]);
    }
}
