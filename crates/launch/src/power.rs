//! Locking, logging out, suspending, restarting and shutting down through systemd-logind,
//! for the power tab. Any of them can be done by a command of one's own instead (the
//! screen locker of a shell, a compositor's quit); that is up to the caller.

use std::time::Duration;

/// logind answers at once; the suspend or shutdown itself happens after the reply.
const METHOD_TIMEOUT: Duration = Duration::from_secs(5);

const LOGIND: &str = "org.freedesktop.login1";
const MANAGER_PATH: &str = "/org/freedesktop/login1";
const MANAGER: &str = "org.freedesktop.login1.Manager";
/// The caller's session, or when the caller is in none (started by a compositor that
/// runs as a user service, say), the user's graphical session.
const SESSION_PATH: &str = "/org/freedesktop/login1/session/auto";
const SESSION: &str = "org.freedesktop.login1.Session";

/// What the power tab offers, in the order it lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerAction {
    Lock,
    Suspend,
    Hibernate,
    LogOut,
    Restart,
    ShutDown,
}

impl PowerAction {
    pub const ALL: [PowerAction; 6] = [
        PowerAction::Lock,
        PowerAction::Suspend,
        PowerAction::Hibernate,
        PowerAction::LogOut,
        PowerAction::Restart,
        PowerAction::ShutDown,
    ];

    pub fn title(self) -> &'static str {
        match self {
            PowerAction::Lock => "Lock",
            PowerAction::Suspend => "Suspend",
            PowerAction::Hibernate => "Hibernate",
            PowerAction::LogOut => "Log Out",
            PowerAction::Restart => "Restart",
            PowerAction::ShutDown => "Shut Down",
        }
    }

    /// Other words it is found by.
    pub fn keywords(self) -> &'static [&'static str] {
        match self {
            PowerAction::Lock => &["screen"],
            PowerAction::Suspend => &["sleep"],
            PowerAction::Hibernate => &["sleep", "disk"],
            PowerAction::LogOut => &["logout", "sign out", "exit", "quit"],
            PowerAction::Restart => &["reboot"],
            PowerAction::ShutDown => &["shutdown", "power off", "turn off"],
        }
    }

    /// Icon names to try in turn: the freedesktop name, then ones themes without it have
    /// (Adwaita has a moon and a refresh arrow, not suspend and reboot).
    pub fn icons(self) -> &'static [&'static str] {
        match self {
            PowerAction::Lock => &["system-lock-screen"],
            PowerAction::Suspend => &["system-suspend", "weather-clear-night"],
            PowerAction::Hibernate => {
                &["system-hibernate", "system-suspend-hibernate", "weather-clear-night"]
            }
            PowerAction::LogOut => &["system-log-out"],
            PowerAction::Restart => &["system-reboot", "system-restart", "view-refresh"],
            PowerAction::ShutDown => &["system-shutdown"],
        }
    }

    /// What a first Enter shows, for the actions that end the session's work: they ask
    /// for a second one.
    pub fn confirm(self) -> Option<&'static str> {
        match self {
            PowerAction::LogOut => Some("Press Enter again to log out"),
            PowerAction::Restart => Some("Press Enter again to restart"),
            PowerAction::ShutDown => Some("Press Enter again to shut down"),
            _ => None,
        }
    }

    /// The logind method that says whether the action is allowed here, for those it
    /// can deny; and the one that does it.
    fn manager_methods(self) -> Option<(&'static str, &'static str)> {
        match self {
            PowerAction::Suspend => Some(("CanSuspend", "Suspend")),
            PowerAction::Hibernate => Some(("CanHibernate", "Hibernate")),
            PowerAction::Restart => Some(("CanReboot", "Reboot")),
            PowerAction::ShutDown => Some(("CanPowerOff", "PowerOff")),
            PowerAction::Lock | PowerAction::LogOut => None,
        }
    }
}

/// Whether logind's answer to `Can…` lets the user do it: `yes`, or `challenge` (polkit
/// asks for a password); not `no` or `na` (not supported, no swap to hibernate to…).
fn allows(answer: &str) -> bool {
    matches!(answer, "yes" | "challenge")
}

fn connect() -> Result<zbus::Connection, String> {
    zbus::block_on(zbus::connection::Builder::system().method_timeout(METHOD_TIMEOUT).build())
        .map_err(|error| format!("cannot reach the system bus: {error}"))
}

/// The actions to offer, in [`PowerAction::ALL`] order: those done by commands of
/// one's own (`own`) always, the others when logind allows them. Without logind only
/// lock and log out are left of those.
pub fn available(own: &[PowerAction]) -> Vec<PowerAction> {
    let asks_logind = |action: &PowerAction| action.manager_methods().is_some();
    let needs_logind =
        PowerAction::ALL.iter().any(|action| !own.contains(action) && asks_logind(action));
    let connection = if needs_logind { connect().ok() } else { None };
    offered(own, |action| {
        let Some((can, _)) = action.manager_methods() else { return true };
        let Some(connection) = &connection else { return false };
        zbus::block_on(connection.call_method(Some(LOGIND), MANAGER_PATH, Some(MANAGER), can, &()))
            .ok()
            .and_then(|reply| reply.body().deserialize::<String>().ok())
            .is_some_and(|answer| allows(&answer))
    })
}

fn offered(own: &[PowerAction], mut allowed: impl FnMut(PowerAction) -> bool) -> Vec<PowerAction> {
    PowerAction::ALL
        .into_iter()
        .filter(|&action| own.contains(&action) || allowed(action))
        .collect()
}

/// Does `action` through logind. Suspend, restart and the like may ask for a password
/// through polkit first.
pub fn run(action: PowerAction) -> Result<(), String> {
    let connection = connect()?;
    let reply = match action.manager_methods() {
        // `true`: polkit may ask, rather than the call being refused outright.
        Some((_, method)) => zbus::block_on(connection.call_method(
            Some(LOGIND),
            MANAGER_PATH,
            Some(MANAGER),
            method,
            &(true,),
        )),
        None => {
            let method = if action == PowerAction::Lock { "Lock" } else { "Terminate" };
            zbus::block_on(connection.call_method(
                Some(LOGIND),
                SESSION_PATH,
                Some(SESSION),
                method,
                &(),
            ))
        }
    };
    reply.map(drop).map_err(|error| format!("logind refused: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_logind_allows_or_lets_polkit_ask_for_is_offered() {
        assert!(allows("yes"));
        assert!(allows("challenge"));
        assert!(!allows("no"));
        assert!(!allows("na"));
    }

    #[test]
    fn an_own_command_is_offered_even_when_logind_says_no() {
        let mut asked = Vec::new();
        let offered = offered(&[PowerAction::Hibernate], |action| {
            asked.push(action);
            action.manager_methods().is_none()
        });
        assert_eq!(offered, [PowerAction::Lock, PowerAction::Hibernate, PowerAction::LogOut]);
        assert!(!asked.contains(&PowerAction::Hibernate), "logind is not asked about it");
    }

    #[test]
    fn what_ends_the_session_asks_twice() {
        let asking: Vec<_> =
            PowerAction::ALL.into_iter().filter(|action| action.confirm().is_some()).collect();
        assert_eq!(asking, [PowerAction::LogOut, PowerAction::Restart, PowerAction::ShutDown]);
    }

    /// Needs a system bus with logind; run with `--ignored` on a desktop. Only asks, does
    /// nothing.
    #[test]
    #[ignore = "needs logind"]
    fn logind_says_what_is_allowed() {
        let actions = available(&[]);
        assert_eq!(actions[0], PowerAction::Lock);
        assert!(actions.contains(&PowerAction::LogOut));
    }
}
