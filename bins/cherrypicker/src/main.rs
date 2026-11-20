//! cherrypicker: an application launcher for Wayland.

use std::path::Path;
use std::process::ExitCode;

use cherrypicker_desktop::entry::DesktopEntry;
use cherrypicker_desktop::exec::{self, ExecContext};
use cherrypicker_desktop::icon::{IconLookup, icon_dirs};
use cherrypicker_desktop::program::find_program;
use cherrypicker_index::{
    Environment, gsettings_icon_theme, icon_theme, load, load_history, save_history,
};
use cherrypicker_launch::Scope;
use cherrypicker_match::Haystack;
use cherrypicker_ui::launcher::{Item, Launcher};

use crate::config::Config;

mod config;

fn main() -> ExitCode {
    let env = Environment::from_process();
    let config = match env.config_home() {
        Some(home) => {
            let path = config::path(&home);
            let (config, error) = Config::load(&path);
            if let Some(error) = error {
                eprintln!("cherrypicker: {}: {error}\nUsing the default settings.", path.display());
            }
            config
        }
        None => Config::default(),
    };
    let entries = load(&env.data_dirs(), &env.locales(), &env.desktops(), env.path.as_deref());
    let icon_names: Vec<Option<String>> = entries.iter().map(|entry| entry.icon.clone()).collect();
    let icon_env = env.clone();
    let history_path = env.history_path();
    let mut history = history_path.as_deref().map(load_history).unwrap_or_default();
    let now = unix_now();
    let items = entries.iter().map(|entry| item(entry, history.weight(&entry.id, now))).collect();
    let configured_theme = config.icons.theme.clone();
    let mut launcher = Launcher::new(items)
        .with_style(config.style())
        .with_fallback_font(config.fallback_font())
        .with_icons(move |size, scale| {
            let theme = configured_theme.clone().unwrap_or_else(|| {
                icon_theme(icon_env.config_home().as_deref(), gsettings_icon_theme)
            });
            let lookup = IconLookup::new(icon_dirs(icon_env.home(), &icon_env.data_dirs()), &theme);
            let find = |name: &Option<String>| lookup.find(name.as_deref()?, size, scale);
            icon_names.iter().map(find).collect()
        });
    let (width, height) = config.window_size();
    let exit = match cherrypicker_ui::run(&mut launcher, width, height) {
        Ok(exit) => exit,
        Err(error) => {
            eprintln!("cherrypicker: {error}");
            return ExitCode::FAILURE;
        }
    };
    let Some(entry) = launcher.chosen().and_then(|index| entries.get(index)) else {
        return ExitCode::SUCCESS;
    };
    let is_installed = |program: &str| find_program(program, env.path.as_deref()).is_some();
    let terminal = config.launch.terminal.as_deref();
    let app_id = entry.id.strip_suffix(".desktop").unwrap_or(&entry.id);
    let scope = Scope { app_id, description: &entry.name };
    let launched =
        cherrypicker_launch::command(entry, None, terminal, is_installed).and_then(|argv| {
            cherrypicker_launch::spawn(
                &argv,
                entry.working_dir.as_deref(),
                exit.activation_token.as_deref(),
                Some(scope),
            )
        });
    match launched {
        Ok(launched) => {
            if let Some(error) = launched.scope_error {
                eprintln!(
                    "cherrypicker: {} runs without its own systemd scope: {error}",
                    entry.name
                );
            }
            history.record_launch(&entry.id, unix_now());
            if let Some(path) = &history_path
                && let Err(error) = save_history(path, &history, unix_now())
            {
                eprintln!(
                    "cherrypicker: could not save the launch history to {}: {error}",
                    path.display()
                );
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("cherrypicker: {}: {error}", entry.name);
            ExitCode::FAILURE
        }
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

fn item(entry: &DesktopEntry, weight: f64) -> Item {
    let others = [
        Some(entry.untranslated_name.as_str()),
        entry.generic_name.as_deref(),
        entry.untranslated_generic_name.as_deref(),
    ]
    .into_iter()
    .flatten()
    .chain(entry.keywords.iter().map(String::as_str))
    .chain(entry.untranslated_keywords.iter().map(String::as_str));
    let mut haystack = Haystack::new(&entry.name, others);
    // The program name finds the app too: "nautilus" should find Files.
    if let Some(program) = program_name(entry) {
        haystack = haystack.with_program(&program);
    }
    Item {
        title: entry.name.clone(),
        detail: entry.generic_name.clone().or_else(|| entry.comment.clone()),
        haystack,
        weight,
    }
}

/// The file name of the program `Exec` runs, past a leading `env VAR=value`.
fn program_name(entry: &DesktopEntry) -> Option<String> {
    let argv = exec::expand(entry.exec.as_deref()?, &ExecContext::default()).ok()?;
    let mut args = argv.iter().map(String::as_str);
    let mut program = args.next()?;
    if Path::new(program).file_name().is_some_and(|name| name == "env") {
        program = args.find(|arg| !arg.contains('=') && !arg.starts_with('-'))?;
    }
    Some(Path::new(program).file_name()?.to_str()?.to_string())
}
