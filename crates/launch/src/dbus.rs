//! Starting apps with `DBusActivatable=true` through `org.freedesktop.Application`, as
//! the desktop entry spec asks. The bus starts the app if it is not running (in its own
//! systemd unit), and a running app opens a window itself instead of a second copy
//! being started, which some apps (GNOME's among them) do not handle.

use std::collections::HashMap;
use std::time::Duration;

use cherrypicker_desktop::entry::DesktopEntry;
use zbus::DBusError;
use zbus::Variant as Value;

/// Covers an app that takes a while to start: the bus answers once the app has taken its
/// name. The launcher's window is closed by then, so the wait is not seen.
const ACTIVATION_TIMEOUT: Duration = Duration::from_secs(30);
/// The longest bus name the D-Bus specification allows.
const MAX_BUS_NAME: usize = 255;

/// Why an app was not started over D-Bus.
#[derive(Debug)]
pub enum ActivationError {
    /// Nothing on the bus can start it (no service file, no session bus): the app may be
    /// started from its command line instead.
    NotActivatable(String),
    /// The bus or the app refused or did not answer. The app may be starting anyway, so
    /// starting its command line too could open it twice.
    Failed(String),
}

/// The bus name to activate `entry` by, if it asks for D-Bus activation and its desktop
/// file ID is a valid bus name (the spec requires that; others are started by `Exec`).
pub fn bus_name(entry: &DesktopEntry) -> Option<&str> {
    if !entry.dbus_activatable {
        return None;
    }
    let name = entry.id.strip_suffix(".desktop")?;
    is_bus_name(name).then_some(name)
}

/// A well-known bus name: two or more `.`-separated elements of ASCII letters, digits,
/// `_` and `-`, none empty or starting with a digit.
fn is_bus_name(name: &str) -> bool {
    let mut elements = 0;
    for element in name.split('.') {
        let valid_chars = element
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-');
        if !valid_chars || element.is_empty() || element.as_bytes()[0].is_ascii_digit() {
            return false;
        }
        elements += 1;
    }
    elements >= 2 && name.len() <= MAX_BUS_NAME
}

/// The object path an app serves `org.freedesktop.Application` at: the bus name with `.`
/// as `/` and `-` (not allowed in paths) as `_`.
fn object_path(bus_name: &str) -> String {
    let path: String = bus_name
        .chars()
        .map(|char| {
            if char == '.' {
                '/'
            } else if char == '-' {
                '_'
            } else {
                char
            }
        })
        .collect();
    format!("/{path}")
}

/// What the app gets to focus its window: the xdg-activation token, under both names
/// apps read it by (GLib reads `activation-token`, older code `desktop-startup-id`).
fn platform_data(activation_token: Option<&str>) -> HashMap<&'static str, Value<'_>> {
    let mut data = HashMap::new();
    if let Some(token) = activation_token {
        data.insert("activation-token", Value::from(token));
        data.insert("desktop-startup-id", Value::from(token));
    }
    data
}

/// Errors that mean the app was not and will not be started over the bus (no or a
/// broken service file, or an app without the interface), so its command line should
/// start it. Any other error may come from an app that is starting or running.
fn means_not_activatable(error_name: &str) -> bool {
    matches!(
        error_name,
        "org.freedesktop.DBus.Error.ServiceUnknown"
            | "org.freedesktop.DBus.Error.NameHasNoOwner"
            | "org.freedesktop.DBus.Error.UnknownObject"
            | "org.freedesktop.DBus.Error.UnknownInterface"
            | "org.freedesktop.DBus.Error.UnknownMethod"
    ) || error_name.starts_with("org.freedesktop.DBus.Error.Spawn.")
}

/// Asks the app owning `bus_name` (started by the bus if needed) to open a window, or to
/// run its desktop action `action` (the action's ID from the desktop file).
pub fn activate(
    bus_name: &str,
    action: Option<&str>,
    activation_token: Option<&str>,
) -> Result<(), ActivationError> {
    let path = object_path(bus_name);
    let data = platform_data(activation_token);
    zbus::block_on(async {
        let connection = zbus::connection::Builder::session()
            .method_timeout(ACTIVATION_TIMEOUT)
            .build()
            .await
            .map_err(|error| {
                ActivationError::NotActivatable(format!("cannot reach the session bus: {error}"))
            })?;
        let interface = Some("org.freedesktop.Application");
        let reply = match action {
            Some(action) => {
                let parameters: Vec<Value<'_>> = Vec::new();
                connection
                    .call_method(
                        Some(bus_name),
                        path.as_str(),
                        interface,
                        "ActivateAction",
                        &(action, parameters, &data),
                    )
                    .await
            }
            None => {
                connection
                    .call_method(Some(bus_name), path.as_str(), interface, "Activate", &(&data,))
                    .await
            }
        };
        reply.map(drop).map_err(|error| {
            // zbus reports the errors the D-Bus spec defines as `FDO`, others as `MethodError`.
            let name = match &error {
                zbus::Error::FDO(error) => Some(error.name().to_string()),
                zbus::Error::MethodError(name, _, _) => Some(name.to_string()),
                _ => None,
            };
            match name {
                Some(name) if means_not_activatable(&name) => {
                    ActivationError::NotActivatable(error.to_string())
                }
                _ => ActivationError::Failed(error.to_string()),
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use cherrypicker_desktop::locale::Locales;

    use super::*;

    fn entry(id: &str, extra: &str) -> DesktopEntry {
        let text = format!("[Desktop Entry]\nType=Application\nName=App\nExec=app\n{extra}\n");
        DesktopEntry::parse(&text, id, Path::new("/apps/app.desktop"), &Locales::default())
            .expect("valid entry")
    }

    #[test]
    fn only_entries_that_ask_for_it_are_activated() {
        let activatable = entry("org.gnome.Nautilus.desktop", "DBusActivatable=true");
        assert_eq!(bus_name(&activatable), Some("org.gnome.Nautilus"));
        assert_eq!(bus_name(&entry("org.gnome.Nautilus.desktop", "")), None);
        assert_eq!(bus_name(&entry("org.gnome.Nautilus.desktop", "DBusActivatable=false")), None);
    }

    #[test]
    fn ids_that_are_not_bus_names_are_started_by_exec() {
        for id in ["firefox.desktop", "kde4-kate.desktop", "org.2048.Game.desktop", ".a.b.desktop"]
        {
            assert_eq!(bus_name(&entry(id, "DBusActivatable=true")), None, "{id}");
        }
        let id = format!("org.{}.desktop", "a".repeat(MAX_BUS_NAME));
        assert_eq!(bus_name(&entry(&id, "DBusActivatable=true")), None);
        let dashed = entry("org.example.my-app.desktop", "DBusActivatable=true");
        assert_eq!(bus_name(&dashed), Some("org.example.my-app"));
    }

    #[test]
    fn the_object_path_follows_the_bus_name() {
        assert_eq!(object_path("org.gnome.Nautilus"), "/org/gnome/Nautilus");
        assert_eq!(object_path("org.example.my-app"), "/org/example/my_app");
    }

    #[test]
    fn the_activation_token_is_passed_under_both_names() {
        let data = platform_data(Some("tok-1"));
        assert_eq!(data.len(), 2);
        assert_eq!(data["activation-token"], Value::from("tok-1"));
        assert_eq!(data["desktop-startup-id"], Value::from("tok-1"));
        assert!(platform_data(None).is_empty());
    }

    #[test]
    fn only_a_missing_service_or_interface_falls_back_to_exec() {
        assert!(means_not_activatable("org.freedesktop.DBus.Error.ServiceUnknown"));
        assert!(means_not_activatable("org.freedesktop.DBus.Error.UnknownMethod"));
        assert!(means_not_activatable("org.freedesktop.DBus.Error.Spawn.ChildExited"));
        assert!(!means_not_activatable("org.freedesktop.DBus.Error.NoReply"));
        assert!(!means_not_activatable("org.freedesktop.DBus.Error.Failed"));
    }

    /// Needs a session bus; run with `--ignored` on a desktop.
    #[test]
    #[ignore = "needs a session bus"]
    fn a_name_nothing_provides_is_not_activatable() {
        let result = activate("org.example.CherrypickerNoSuchApp", None, None);
        assert!(matches!(result, Err(ActivationError::NotActivatable(_))), "{result:?}");
    }
}
