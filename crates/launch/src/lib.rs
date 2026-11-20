//! Launching apps so they never belong to the launcher: own systemd scope, clean env
//! and fds, xdg-activation token, terminal apps, D-Bus activation.
//!
//! For now: the command line (with a terminal for `Terminal=true`) and a detached
//! process in its own process group. Scopes and activation tokens come later.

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
    /// The entry (or action) has no `Exec`; D-Bus activation is not supported yet.
    NoExec,
    Exec(ExecError),
    /// `Terminal=true` but none of the known terminals is installed.
    NoTerminal,
    Spawn(std::io::Error),
}

impl fmt::Display for LaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LaunchError::NoExec => {
                f.write_str("the app has no Exec line, and D-Bus activation is not supported yet")
            }
            LaunchError::Exec(error) => write!(f, "{error}"),
            LaunchError::NoTerminal => {
                f.write_str("the app needs a terminal; install xdg-terminal-exec")
            }
            LaunchError::Spawn(error) => write!(f, "could not start the app: {error}"),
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
    if let Some(terminal) = terminal.filter(|terminal| !terminal.is_empty()) {
        return Ok(terminal.iter().cloned().chain(argv).collect());
    }
    let terminal = TERMINALS
        .iter()
        .find(|terminal| is_installed(terminal[0]))
        .ok_or(LaunchError::NoTerminal)?;
    Ok(terminal.iter().map(|part| part.to_string()).chain(argv).collect())
}

/// The variables apps read an activation token from: `XDG_ACTIVATION_TOKEN` (Wayland)
/// and `DESKTOP_STARTUP_ID` (startup notification, read by older toolkits).
const TOKEN_VARIABLES: [&str; 2] = ["XDG_ACTIVATION_TOKEN", "DESKTOP_STARTUP_ID"];

/// Starts `argv` detached: its own process group, no stdio. The launcher exits right
/// after, so the child is not waited for. `activation_token` lets the compositor focus
/// the app's window; without one, a token the launcher itself was started with is not
/// passed on (it was meant for the launcher).
pub fn spawn(
    argv: &[String],
    working_dir: Option<&str>,
    activation_token: Option<&str>,
) -> Result<(), LaunchError> {
    let (program, args) = argv.split_first().ok_or(LaunchError::Exec(ExecError::Empty))?;
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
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
    command.spawn().map(drop).map_err(LaunchError::Spawn)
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
        spawn(&argv, Some("/"), token).expect("spawned");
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

    #[test]
    fn a_configured_terminal_wins() {
        let entry = entry("Terminal=true");
        let terminal = ["foot".to_string(), "--app-id=tui".to_string()];
        let argv = command(&entry, None, Some(&terminal), |_| true).expect("command");
        assert_eq!(argv[..3], ["foot", "--app-id=tui", "btop"]);
    }
}
