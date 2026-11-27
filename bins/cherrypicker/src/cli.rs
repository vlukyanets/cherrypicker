//! The command line: the launcher by default, or a dmenu-style picker for scripts.

pub const USAGE: &str = "\
Usage: cherrypicker [--tab TAB | --dmenu [OPTION]...]

  (no options)        open the launcher; run again to close it
  --tab TAB           open the launcher on a tab: apps, windows, commands or power
  -d, --dmenu         pick one of the lines read from stdin and print it to stdout;
                      exit status 1 when closed without picking
  -v, --version       print the version
  -h, --help          show this help

With --dmenu:
  -p, --prompt TEXT   the text shown in the empty search field
  --index             print the number of the picked line (the first is 0), or -1
                      for text typed in
  --only-match        pick only from the lines: never print what was typed
                      (also -no-custom, --require-match)
  --password          show dots for what is typed, as for a password
  -b                  open at the bottom of the screen, as dmenu does
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// The launcher, on this tab or the first.
    Launcher(Option<Tab>),
    Dmenu(Dmenu),
    Version,
    Help,
}

/// The launcher's tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Apps,
    Windows,
    Commands,
    Power,
}

impl Tab {
    fn parse(name: &str) -> Result<Tab, String> {
        match name.to_ascii_lowercase().as_str() {
            "apps" => Ok(Tab::Apps),
            "windows" => Ok(Tab::Windows),
            "commands" => Ok(Tab::Commands),
            "power" => Ok(Tab::Power),
            _ => Err(format!(
                "there is no tab {name:?}; the tabs are apps, windows, commands, power"
            )),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Dmenu {
    pub prompt: Option<String>,
    pub index: bool,
    pub only_match: bool,
    pub password: bool,
    /// At the bottom of the screen, whatever the config says.
    pub bottom: bool,
}

/// dmenu's options for its look and placement; they take a value. Like `IGNORED`,
/// accepted so that scripts written for dmenu run, and left out of `USAGE`: they do
/// nothing here.
const IGNORED_WITH_VALUE: [&str; 9] =
    ["-l", "--lines", "-m", "-fn", "-nb", "-nf", "-sb", "-sf", "-w"];
/// dmenu's flags for case-insensitive matching (always so here) and grabbing the
/// keyboard (a layer shell window gets it as it opens).
const IGNORED: [&str; 3] = ["-i", "--insensitive", "-f"];

/// Reads the arguments after the program name.
pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Command, String> {
    let mut dmenu = false;
    let mut tab = None;
    let mut options = Dmenu::default();
    // The first option given that needs --dmenu, to name it if --dmenu is missing.
    let mut dmenu_option: Option<String> = None;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let mut value = || {
            inline_value
                .clone()
                .or_else(|| args.next())
                .ok_or_else(|| format!("{name} needs a value after it"))
        };
        match name {
            "-d" | "--dmenu" => {
                dmenu = true;
                continue;
            }
            "--tab" => {
                tab = Some(Tab::parse(&value()?)?);
                continue;
            }
            "-h" | "--help" => return Ok(Command::Help),
            "-v" | "--version" => return Ok(Command::Version),
            "-p" | "--prompt" => options.prompt = Some(value()?),
            "--index" => options.index = true,
            "--only-match" | "--require-match" | "-no-custom" => options.only_match = true,
            // fuzzel's --password=CHARACTER: the field shows dots whatever it says.
            "--password" | "-password" => options.password = true,
            "-b" => options.bottom = true,
            name if IGNORED_WITH_VALUE.contains(&name) => drop(value()?),
            name if IGNORED.contains(&name) => {}
            _ => return Err(format!("unknown option {arg}")),
        }
        dmenu_option.get_or_insert_with(|| name.to_string());
    }
    match (dmenu, dmenu_option) {
        (true, _) if tab.is_some() => Err("--tab is for the launcher, not --dmenu".into()),
        (true, _) => Ok(Command::Dmenu(options)),
        (false, None) => Ok(Command::Launcher(tab)),
        (false, Some(option)) => Err(format!("{option} works only with --dmenu")),
    }
}

/// The lines to pick from, each with its number in the input (from 0), without empty
/// ones (there is nothing to show or find in those). Invalid UTF-8 is shown with
/// replacement characters.
pub fn dmenu_lines(input: &[u8]) -> Vec<(usize, String)> {
    String::from_utf8_lossy(input)
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(number, line)| (number, line.to_string()))
        .collect()
}

/// What dmenu mode prints for a pick: the line, or what was typed when it was picked
/// with Shift+Enter or matched no line; with `--index` the line's number, -1 for typed
/// text. `None`: nothing is picked yet (`--only-match` takes no typed text).
pub fn dmenu_answer(
    options: &Dmenu,
    picked: Option<(usize, &str)>,
    query: &str,
    alternate: bool,
) -> Option<String> {
    let line = picked.filter(|_| !alternate || options.only_match);
    match (line, options.index) {
        (Some((number, _)), true) => Some(number.to_string()),
        (Some((_, line)), false) => Some(line.to_string()),
        (None, _) if options.only_match => None,
        (None, true) => Some("-1".to_string()),
        (None, false) => Some(query.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_args(args: &[&str]) -> Result<Command, String> {
        parse(args.iter().map(|arg| arg.to_string()))
    }

    #[test]
    fn reads_the_options() {
        assert_eq!(parse_args(&[]), Ok(Command::Launcher(None)));
        assert_eq!(parse_args(&["--tab", "power"]), Ok(Command::Launcher(Some(Tab::Power))));
        assert_eq!(parse_args(&["--tab=Windows"]), Ok(Command::Launcher(Some(Tab::Windows))));
        assert_eq!(parse_args(&["--dmenu"]), Ok(Command::Dmenu(Dmenu::default())));
        let prompt = Some("Pick one".to_string());
        let picker = Dmenu { prompt, ..Dmenu::default() };
        assert_eq!(parse_args(&["--dmenu", "-p", "Pick one"]), Ok(Command::Dmenu(picker)));
        let picker = Dmenu { prompt: Some("x".to_string()), ..Dmenu::default() };
        assert_eq!(parse_args(&["--prompt=x", "-d"]), Ok(Command::Dmenu(picker)));
        assert_eq!(parse_args(&["--help"]), Ok(Command::Help));
        assert_eq!(parse_args(&["-v"]), Ok(Command::Version));
    }

    #[test]
    fn reads_the_options_of_fuzzel_and_rofi() {
        let picker = Dmenu { index: true, only_match: true, password: true, ..Dmenu::default() };
        let args = ["--dmenu", "--index", "--only-match", "--password"];
        assert_eq!(parse_args(&args), Ok(Command::Dmenu(picker.clone())));
        let args = ["--dmenu", "--index", "-no-custom", "--password=*"];
        assert_eq!(parse_args(&args), Ok(Command::Dmenu(picker)));
    }

    /// A script written for dmenu runs unchanged; its look is the config's.
    #[test]
    fn takes_dmenus_look_and_placement_and_ignores_it() {
        let args = [
            "-dmenu",
            "-i",
            "-l",
            "10",
            "-b",
            "-f",
            "-m",
            "0",
            "-fn",
            "monospace:size=10",
            "-nb",
            "#222",
            "-nf",
            "#bbb",
            "-sb",
            "#005577",
            "-sf",
            "#eee",
            "-w",
            "0x1",
            "--lines=5",
            "-p",
            "Run:",
        ];
        assert!(parse_args(&args).is_err(), "-dmenu is rofi's spelling; not taken");
        let picker = Dmenu { prompt: Some("Run:".to_string()), bottom: true, ..Dmenu::default() };
        assert_eq!(parse_args(&args[1..]).map(|_| ()), Err("-i works only with --dmenu".into()));
        let mut with_dmenu = vec!["--dmenu"];
        with_dmenu.extend(&args[1..]);
        assert_eq!(parse_args(&with_dmenu), Ok(Command::Dmenu(picker)));
    }

    #[test]
    fn says_what_is_wrong() {
        assert_eq!(parse_args(&["--dmenu", "-p"]), Err("-p needs a value after it".into()));
        assert_eq!(parse_args(&["--dmenu", "-l"]), Err("-l needs a value after it".into()));
        assert_eq!(parse_args(&["--frobnicate"]), Err("unknown option --frobnicate".into()));
        assert_eq!(parse_args(&["-p", "x"]), Err("-p works only with --dmenu".into()));
        assert_eq!(parse_args(&["--index"]), Err("--index works only with --dmenu".into()));
        let no_tab = "there is no tab \"clock\"; the tabs are apps, windows, commands, power";
        assert_eq!(parse_args(&["--tab", "clock"]), Err(no_tab.into()));
        assert_eq!(parse_args(&["--tab"]), Err("--tab needs a value after it".into()));
        let dmenu = Err("--tab is for the launcher, not --dmenu".into());
        assert_eq!(parse_args(&["--dmenu", "--tab", "apps"]), dmenu);
    }

    #[test]
    fn takes_every_non_empty_line_with_its_number() {
        let lines = dmenu_lines(b"one\n\n  \ntwo words\r\nthree");
        assert_eq!(lines, [(0, "one".into()), (3, "two words".into()), (4, "three".into())]);
        assert_eq!(dmenu_lines(b"bad \xff byte\n"), [(0, "bad \u{fffd} byte".into())]);
    }

    #[test]
    fn prints_the_line_or_what_was_typed() {
        let plain = Dmenu::default();
        let answer = |options, picked, alternate| dmenu_answer(options, picked, "fi", alternate);
        assert_eq!(answer(&plain, Some((2, "firefox")), false).as_deref(), Some("firefox"));
        assert_eq!(answer(&plain, Some((2, "firefox")), true).as_deref(), Some("fi"));
        assert_eq!(answer(&plain, None, false).as_deref(), Some("fi"));

        let index = Dmenu { index: true, ..Dmenu::default() };
        assert_eq!(answer(&index, Some((2, "firefox")), false).as_deref(), Some("2"));
        assert_eq!(answer(&index, Some((2, "firefox")), true).as_deref(), Some("-1"));
        assert_eq!(answer(&index, None, false).as_deref(), Some("-1"));

        let only = Dmenu { only_match: true, ..Dmenu::default() };
        assert_eq!(answer(&only, Some((2, "firefox")), true).as_deref(), Some("firefox"));
        assert_eq!(answer(&only, None, false), None);
    }
}
