//! Putting a launched app into its own systemd scope, so it does not belong to the
//! launcher: not killed with it, not counted against it, shown under its own name by
//! `systemctl --user` and by OOM killers that work per cgroup.
//!
//! The naming follows the XDG convention for applications under systemd:
//! `app-<launcher>-<escaped app id>-<random>.scope` in `app.slice`.

use std::time::{Duration, Instant};

use zbus::Variant as Value;

/// Longer than any healthy systemd answer; the app is held back until then.
const METHOD_TIMEOUT: Duration = Duration::from_secs(2);
/// How long the move into the scope may take before the app is released anyway.
const MOVE_TIMEOUT: Duration = Duration::from_secs(1);
/// Unit names may not be longer than this, the `.scope` suffix included.
const MAX_UNIT_NAME: usize = 255;

/// The scope's unit name for an app (`firefox`, `org.gnome.Nautilus`) started as `pid`.
pub fn unit_name(app_id: &str, pid: u32) -> String {
    let suffix = format!("-{pid}.scope");
    let prefix = "app-cherrypicker-";
    let mut escaped = escape(app_id);
    let room = MAX_UNIT_NAME - prefix.len() - suffix.len();
    if escaped.len() > room {
        // Cut on a character boundary that does not split an `\xNN` escape.
        let mut cut = room;
        while !escaped.is_char_boundary(cut)
            || escaped[..cut].rfind('\\').is_some_and(|at| cut - at < 4)
        {
            cut -= 1;
        }
        escaped.truncate(cut);
    }
    format!("{prefix}{escaped}{suffix}")
}

/// systemd's unit name escaping: ASCII letters, digits, `:`, `_` and `.` (not leading)
/// stay; every other byte becomes `\xNN`. The `-` is escaped too, since it separates
/// the parts of the name.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (index, byte) in text.bytes().enumerate() {
        let keep = byte.is_ascii_alphanumeric()
            || byte == b':'
            || byte == b'_'
            || (byte == b'.' && index > 0);
        if keep {
            out.push(byte as char);
        } else {
            out.push_str(&format!("\\x{byte:02x}"));
        }
    }
    out
}

/// Asks the user's systemd to create the scope `unit` holding `pid`.
pub fn start(unit: &str, description: &str, pid: u32) -> Result<(), String> {
    zbus::block_on(async {
        let connection = zbus::connection::Builder::session()
            .method_timeout(METHOD_TIMEOUT)
            .build()
            .await
            .map_err(|error| format!("cannot reach the session bus: {error}"))?;
        let properties: Vec<(&str, Value<'_>)> = vec![
            ("PIDs", Value::from(vec![pid])),
            ("Description", Value::from(description)),
            ("Slice", Value::from("app.slice")),
            // A scope whose app failed is removed too, not kept around as failed.
            ("CollectMode", Value::from("inactive-or-failed")),
        ];
        let auxiliary: Vec<(&str, Vec<(&str, Value<'_>)>)> = Vec::new();
        connection
            .call_method(
                Some("org.freedesktop.systemd1"),
                "/org/freedesktop/systemd1",
                Some("org.freedesktop.systemd1.Manager"),
                "StartTransientUnit",
                &(unit, "fail", properties, auxiliary),
            )
            .await
            .map(drop)
            .map_err(|error| format!("systemd refused the scope: {error}"))
    })
}

/// Waits until `pid` is in the cgroup of `unit`; false after `MOVE_TIMEOUT`.
pub fn wait_until_in(unit: &str, pid: u32) -> bool {
    let path = format!("/proc/{pid}/cgroup");
    let needle = format!("/{unit}");
    let deadline = Instant::now() + MOVE_TIMEOUT;
    while Instant::now() < deadline {
        match std::fs::read_to_string(&path) {
            Ok(cgroups) if cgroups.lines().any(|line| line.ends_with(&needle)) => return true,
            Ok(_) => std::thread::sleep(Duration::from_millis(2)),
            Err(_) => return false,
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_like_systemd() {
        assert_eq!(unit_name("firefox", 42), "app-cherrypicker-firefox-42.scope");
        assert_eq!(
            unit_name("org.gnome.Nautilus", 7),
            "app-cherrypicker-org.gnome.Nautilus-7.scope"
        );
        assert_eq!(unit_name("kde4-kate", 1), "app-cherrypicker-kde4\\x2dkate-1.scope");
        assert_eq!(unit_name(".hidden app", 1), "app-cherrypicker-\\x2ehidden\\x20app-1.scope");
        assert_eq!(
            unit_name("файл", 1),
            "app-cherrypicker-\\xd1\\x84\\xd0\\xb0\\xd0\\xb9\\xd0\\xbb-1.scope"
        );
    }

    #[test]
    fn keeps_names_within_the_limit_without_splitting_escapes() {
        for length in 200..260 {
            let name = unit_name(&"a-".repeat(length), 4_000_000);
            assert!(name.len() <= MAX_UNIT_NAME, "{} > {MAX_UNIT_NAME}", name.len());
            assert!(name.ends_with("-4000000.scope"));
            let body = &name["app-cherrypicker-".len()..name.len() - "-4000000.scope".len()];
            // Every backslash still starts a whole `\xNN`.
            for (at, _) in body.match_indices('\\') {
                assert!(body.len() >= at + 4 && body[at + 1..].starts_with('x'), "{body}");
            }
        }
    }

    /// Needs a user systemd and a session bus; run with `--ignored` on a desktop.
    #[test]
    #[ignore = "needs a user systemd"]
    fn moves_a_process_into_a_new_scope() {
        let mut child = std::process::Command::new("sleep").arg("5").spawn().expect("sleep runs");
        let pid = child.id();
        let unit = unit_name("cherrypicker-test", pid);
        start(&unit, "cherrypicker test", pid).expect("scope started");
        assert!(wait_until_in(&unit, pid));
        let _ = child.kill();
        let _ = child.wait();
    }
}
