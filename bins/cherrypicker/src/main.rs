//! cherrypicker: an application launcher for Wayland.

use std::os::fd::AsFd;
use std::path::Path;
use std::process::ExitCode;
use std::sync::{Arc, LazyLock, OnceLock};

use cherrypicker_desktop::entry::DesktopEntry;
use cherrypicker_desktop::exec::{self, ExecContext};
use cherrypicker_desktop::icon::{IconLookup, icon_dirs};
use cherrypicker_desktop::program::{find_program, programs_on_path};
use cherrypicker_index::{
    Environment, gsettings_icon_theme, icon_theme, load, load_history, save_history,
};
use cherrypicker_launch::dbus::{self, ActivationError};
use cherrypicker_launch::power::{self, PowerAction};
use cherrypicker_launch::{LaunchError, Launched, Scope};
use cherrypicker_match::Haystack;
use cherrypicker_match::frecency::History;
use cherrypicker_ui::launcher::{Choice, Item, Launcher, List};
use cherrypicker_ui::{Face, FontFace, Position};

use crate::cli::Command;
use crate::config::Config;

mod cli;
mod config;
mod single;

/// What is read from disk before the list can be shown.
struct Index {
    entries: Vec<DesktopEntry>,
    history: History,
}

/// Read once, by whoever needs it first: the list, the icons, or the launch.
type SharedIndex = Arc<LazyLock<Index, Box<dyn FnOnce() -> Index + Send>>>;

fn main() -> ExitCode {
    let command = match cli::parse(std::env::args().skip(1)) {
        Ok(command) => command,
        Err(error) => {
            eprintln!("cherrypicker: {error}\n\n{}", cli::USAGE);
            return ExitCode::from(2);
        }
    };
    let env = Environment::from_process();
    match command {
        Command::Help => {
            print!("{}", cli::USAGE);
            ExitCode::SUCCESS
        }
        Command::Dmenu(options) => dmenu(&options, &env),
        Command::Version => {
            println!("cherrypicker {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Command::Launcher(tab) => launcher(env, tab),
    }
}

/// Finds the configured font on another thread, while the window is being set up
/// (fc-match takes about as long as that); the launcher waits for it before its first
/// frame. Without one, or when it is not found (said on stderr), the built-in font draws.
fn find_font(config: &Config) -> impl FnOnce() -> Option<FontFace> + 'static {
    let ui = &config.ui;
    let (font, pattern, index) = (ui.font.clone(), ui.font_pattern.clone(), ui.font_index);
    if font.is_none() && (pattern.is_some() || index.is_some()) {
        eprintln!("cherrypicker: font_pattern and font_index apply to a font; set font too");
    }
    if pattern.is_some() && index.is_some() {
        eprintln!("cherrypicker: font_pattern chooses the face; font_index is not used");
    }
    let search = font.map(|name| {
        std::thread::spawn(move || {
            let face = match &pattern {
                Some(pattern) => Face::Pattern(pattern),
                None => Face::Index(index.unwrap_or(0)),
            };
            cherrypicker_ui::find_font(&name, face)
                .inspect_err(|error| eprintln!("cherrypicker: {error}; using the built-in font"))
                .ok()
        })
    });
    move || search?.join().ok().flatten()
}

/// Reads `config.toml`; a broken file is reported and the defaults are used, so the
/// window always opens.
fn load_config(env: &Environment) -> Config {
    let Some(home) = env.config_home() else { return Config::default() };
    let path = config::path(&home);
    let (mut config, error) = Config::load(&path);
    if let Some(error) = error {
        eprintln!("cherrypicker: {}: {error}\nUsing the default settings.", path.display());
    }
    config.expand_home(env.home());
    config
}

/// Picks one of the lines on stdin and prints it: for scripts, like dmenu. Read while
/// the window opens. Not part of the launcher's open-or-close toggle: a script's picker
/// neither closes the launcher nor is closed by its key.
fn dmenu(options: &cli::Dmenu, env: &Environment) -> ExitCode {
    let config = load_config(env);
    // Each item's line number in the input, for --index; set when the input is read.
    let numbers: Arc<OnceLock<Vec<usize>>> = Arc::default();
    let read_numbers = Arc::clone(&numbers);
    let mut lines = List::loading("Lines", move || {
        let mut input = Vec::new();
        let _ = std::io::Read::read_to_end(&mut std::io::stdin().lock(), &mut input);
        let lines = cli::dmenu_lines(&input);
        let _ = read_numbers.set(lines.iter().map(|(number, _)| *number).collect());
        lines.iter().map(|(_, line)| Item::new(line)).collect()
    })
    .with_hint(options.prompt.as_deref().unwrap_or("Search"))
    .with_messages("Reading the input…", "No matching lines");
    if !options.only_match {
        lines = lines.taking_query("Enter returns the text as typed");
    }
    let mut picker = Launcher::new()
        .list(lines)
        .with_style(config.style())
        .with_fallback_font(config.fallback_font())
        .with_font(find_font(&config));
    if options.password {
        picker = picker.hiding_the_query();
    }
    let mut placement = config.placement();
    if options.bottom {
        placement.position = Position::Bottom;
    }
    if let Err(error) = cherrypicker_ui::run(&mut picker, placement, None) {
        eprintln!("cherrypicker: {error}");
        return ExitCode::FAILURE;
    }
    let Some(chosen) = picker.chosen() else { return ExitCode::from(1) };
    let picked = chosen.item.zip(picker.item(chosen)).map(|(index, item)| {
        let number = numbers.get().and_then(|numbers| numbers.get(index)).copied();
        (number.unwrap_or(index), item.title.as_str())
    });
    match cli::dmenu_answer(options, picked, &chosen.query, chosen.alternate) {
        Some(answer) => {
            println!("{answer}");
            ExitCode::SUCCESS
        }
        None => ExitCode::from(1),
    }
}

/// The launcher: apps, windows, commands and power actions.
fn launcher(env: Environment, tab: Option<cli::Tab>) -> ExitCode {
    // Started while open, the launcher closes: one key binding opens and closes it.
    let instance = match env.runtime_dir().map(|dir| single::claim(&dir)) {
        Some(Ok(single::Instance::ClosedOther)) => return ExitCode::SUCCESS,
        Some(Ok(single::Instance::First(guard))) => Some(guard),
        Some(Err(error)) => {
            eprintln!("cherrypicker: could not tell whether the launcher is already open: {error}");
            None
        }
        None => None,
    };
    let config = load_config(&env);
    let history_path = env.history_path();
    let index_env = env.clone();
    let index_history_path = history_path.clone();
    let index: SharedIndex = Arc::new(LazyLock::new(Box::new(move || {
        let env = index_env;
        Index {
            entries: load(&env.data_dirs(), &env.locales(), &env.desktops(), env.path.as_deref()),
            history: index_history_path.as_deref().map(load_history).unwrap_or_default(),
        }
    })));
    // Read while the window is being set up: usually done by the first frame.
    let early_index = Arc::clone(&index);
    let _ = std::thread::Builder::new().name("index".into()).spawn(move || {
        LazyLock::force(&early_index);
    });
    let items_index = Arc::clone(&index);
    let icons_index = Arc::clone(&index);
    let icon_env = env.clone();
    let configured_theme = config.icons.theme.clone();
    let power_icon_env = env.clone();
    let power_theme = config.icons.theme.clone();
    // The window shows while the apps are read on another thread.
    let apps = List::loading("Apps", move || {
        let index = LazyLock::force(&items_index);
        let now = unix_now();
        index
            .entries
            .iter()
            .map(|entry| item(entry, index.history.weight(&entry.id, now)))
            .collect()
    })
    .with_hint("Search applications")
    .with_messages("Loading applications…", "No matching applications")
    .with_icons(move |size, scale| {
        let lookup = icon_lookup(&icon_env, configured_theme.as_deref());
        let find = |name: &Option<String>| lookup.find(name.as_deref()?, size, scale);
        LazyLock::force(&icons_index).entries.iter().map(|entry| find(&entry.icon)).collect()
    });
    let path_var = env.path.clone();
    // Read when the tab is first shown: the apps should not wait for the whole PATH.
    let commands = List::loading("Commands", move || {
        programs_on_path(path_var.as_deref()).iter().map(|name| Item::new(name)).collect()
    })
    .with_hint("Run a command")
    .with_messages("Reading the programs on PATH…", "No matching commands")
    .matching_first_word()
    .taking_query("Enter runs it as typed");
    // What logind allows, asked when the tab is first shown; the icons and the action
    // picked are looked up in it.
    let power_actions: Arc<OnceLock<Vec<PowerAction>>> = Arc::default();
    let listed_actions = Arc::clone(&power_actions);
    let icon_actions = Arc::clone(&power_actions);
    let own_power = config.power.own();
    let power = List::loading("Power", move || {
        listed_actions
            .get_or_init(|| power::available(&own_power))
            .iter()
            .map(|&action| power_item(action))
            .collect()
    })
    .with_hint("Lock, suspend, restart…")
    .with_messages("Asking what this system allows…", "No matching power actions")
    .with_icons(move |size, scale| {
        let lookup = icon_lookup(&power_icon_env, power_theme.as_deref());
        let actions = icon_actions.get().map_or(&[][..], Vec::as_slice);
        let find = |action: &PowerAction| {
            action.icons().iter().find_map(|name| lookup.find(name, size, scale))
        };
        actions.iter().map(find).collect()
    });
    // The list indexes below follow this order.
    let launcher = Launcher::new().list(apps).windows().list(commands).list(power);
    let launcher = match tab {
        None | Some(cli::Tab::Apps) => launcher,
        Some(cli::Tab::Windows) => launcher.starting_on_windows(),
        Some(cli::Tab::Commands) => launcher.starting_on_list(COMMANDS),
        Some(cli::Tab::Power) => launcher.starting_on_list(POWER),
    };
    let mut launcher = launcher
        .with_style(config.style())
        .with_fallback_font(config.fallback_font())
        .with_font(find_font(&config));
    let close_when_readable = instance.as_ref().map(|guard| guard.listener.as_fd());
    let exit = match cherrypicker_ui::run(&mut launcher, config.placement(), close_when_readable) {
        Ok(exit) => exit,
        Err(error) => {
            eprintln!("cherrypicker: {error}");
            return ExitCode::FAILURE;
        }
    };
    // The window is closed: a new launcher may open while this one starts the app.
    drop(instance);
    let Some(chosen) = launcher.chosen() else {
        return ExitCode::SUCCESS;
    };
    let token = exit.activation_token.as_deref();
    match chosen.list {
        APPS => launch_app(chosen, &env, &config, &index, history_path.as_deref(), token),
        COMMANDS => {
            let program = launcher.item(chosen).map(|item| item.title.as_str());
            run_command(program, chosen, &env, &config, token)
        }
        POWER => {
            let action = chosen.item.and_then(|item| power_actions.get()?.get(item));
            action.map_or(ExitCode::SUCCESS, |&action| run_power(action, &env, &config))
        }
        _ => ExitCode::SUCCESS,
    }
}

/// The lists, in the order they are added to the launcher.
const APPS: usize = 0;
const COMMANDS: usize = 1;
const POWER: usize = 2;

/// The icon theme's files, from the configured theme or the desktop's.
fn icon_lookup(env: &Environment, configured_theme: Option<&str>) -> IconLookup {
    let theme = configured_theme.map_or_else(
        || icon_theme(env.config_home().as_deref(), gsettings_icon_theme),
        str::to_string,
    );
    IconLookup::new(icon_dirs(env.home(), &env.data_dirs()), &theme)
}

fn power_item(action: PowerAction) -> Item {
    Item {
        haystack: Haystack::new(action.title(), action.keywords().iter().copied()),
        confirm: action.confirm().map(str::to_string),
        ..Item::new(action.title())
    }
}

/// Locks, logs out or powers off: by the configured command when there is one,
/// otherwise through logind.
fn run_power(action: PowerAction, env: &Environment, config: &Config) -> ExitCode {
    let done = match config.power.command(action) {
        Some(argv) => {
            let scope = Scope { app_id: &argv[0], description: action.title() };
            let home = env.home().and_then(Path::to_str);
            cherrypicker_launch::spawn(argv, home, None, Some(scope))
                .map(drop)
                .map_err(|error| error.to_string())
        }
        None => power::run(action),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("cherrypicker: {}: {error}", action.title());
            ExitCode::FAILURE
        }
    }
}

/// Starts the app (or its action) picked from the apps and records it in the history.
fn launch_app(
    chosen: &Choice,
    env: &Environment,
    config: &Config,
    index: &SharedIndex,
    history_path: Option<&Path>,
    token: Option<&str>,
) -> ExitCode {
    // Something was chosen only from a list that was read, so this does not wait.
    let Index { entries, history } = LazyLock::force(index);
    let mut history = history.clone();
    let Some(entry) = chosen.item.and_then(|item| entries.get(item)) else {
        return ExitCode::SUCCESS;
    };
    let action = chosen.action.and_then(|action| entry.actions.get(action));
    let is_installed = |program: &str| find_program(program, env.path.as_deref()).is_some();
    let terminal = config.launch.terminal.as_deref();
    let app_id = entry.id.strip_suffix(".desktop").unwrap_or(&entry.id);
    let scope = Scope { app_id, description: &entry.name };
    let from_command_line = || {
        cherrypicker_launch::command(entry, action, terminal, is_installed).and_then(|argv| {
            cherrypicker_launch::spawn(&argv, entry.working_dir.as_deref(), token, Some(scope))
        })
    };
    let launched = match dbus::bus_name(entry) {
        Some(name) => match dbus::activate(name, action.map(|action| action.id.as_str()), token) {
            Ok(()) => Ok(Launched::default()),
            // Many entries ask for D-Bus activation without installing a service for it.
            Err(ActivationError::NotActivatable(reason)) => match from_command_line() {
                Err(LaunchError::NoExec) => Err(LaunchError::DBus(reason)),
                other => other,
            },
            Err(ActivationError::Failed(reason)) => Err(LaunchError::DBus(reason)),
        },
        None => from_command_line(),
    };
    match launched {
        Ok(launched) => {
            if let Some(error) = launched.scope_error {
                eprintln!(
                    "cherrypicker: {} runs without its own systemd scope: {error}",
                    entry.name
                );
            }
            history.record_launch(&entry.id, unix_now());
            if let Some(path) = history_path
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

/// Runs the command picked (`program`, with the typed arguments) or typed, through the
/// shell in the home directory; in a terminal when picked with Shift+Enter.
fn run_command(
    program: Option<&str>,
    chosen: &Choice,
    env: &Environment,
    config: &Config,
    token: Option<&str>,
) -> ExitCode {
    let line = cherrypicker_launch::command_line(program, &chosen.query);
    let is_installed = |program: &str| find_program(program, env.path.as_deref()).is_some();
    let terminal = config.launch.terminal.as_deref();
    // The scope is named after the program, as an app's is after its ID.
    let first_word = line.split_whitespace().next().unwrap_or("command");
    let app_id = program.unwrap_or_else(|| first_word.rsplit('/').next().unwrap_or(first_word));
    let scope = Scope { app_id, description: &line };
    let home = env.home().and_then(Path::to_str);
    let launched =
        cherrypicker_launch::shell_command(&line, chosen.alternate, terminal, is_installed)
            .and_then(|argv| cherrypicker_launch::spawn(&argv, home, token, Some(scope)));
    match launched {
        Ok(launched) => {
            if let Some(error) = launched.scope_error {
                eprintln!("cherrypicker: {line} runs without its own systemd scope: {error}");
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("cherrypicker: {line}: {error}");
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
        actions: entry.actions.iter().map(|action| action.name.clone()).collect(),
        // What its windows report as their app id: mostly the desktop file ID, for
        // older apps the class in StartupWMClass.
        app_ids: [entry.id.strip_suffix(".desktop"), entry.startup_wm_class.as_deref()]
            .into_iter()
            .flatten()
            .map(str::to_string)
            .collect(),
        confirm: None,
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
