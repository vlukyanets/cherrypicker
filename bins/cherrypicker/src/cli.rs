//! The command line: the launcher by default, or a dmenu-style picker for scripts.

pub const USAGE: &str = "\
Usage: cherrypicker [--dmenu [--prompt TEXT]]

  (no options)        open the launcher; run again to close it
  --dmenu             pick one of the lines read from stdin and print it to stdout;
                      exit status 1 when closed without picking
  -p, --prompt TEXT   in dmenu mode, the text shown in the empty search field
  -h, --help          show this help
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Launcher,
    Dmenu { prompt: Option<String> },
    Help,
}

/// Reads the arguments after the program name.
pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Command, String> {
    let mut dmenu = false;
    let mut prompt = None;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dmenu" => dmenu = true,
            "-p" | "--prompt" => {
                prompt = Some(args.next().ok_or_else(|| format!("{arg} needs a text after it"))?);
            }
            "-h" | "--help" => return Ok(Command::Help),
            _ => match arg.strip_prefix("--prompt=") {
                Some(text) => prompt = Some(text.to_string()),
                None => return Err(format!("unknown option {arg}")),
            },
        }
    }
    match (dmenu, prompt) {
        (true, prompt) => Ok(Command::Dmenu { prompt }),
        (false, None) => Ok(Command::Launcher),
        (false, Some(_)) => Err("--prompt works only with --dmenu".into()),
    }
}

/// The lines to pick from: one per input line, without empty ones (there is nothing to
/// show or find in those). Invalid UTF-8 is shown with replacement characters.
pub fn dmenu_lines(input: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(input)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(str::to_string)
        .collect()
}

/// What dmenu mode prints: the line picked, or what was typed when it was picked with
/// Shift+Enter or matched no line.
pub fn dmenu_answer<'a>(picked_line: Option<&'a str>, query: &'a str, alternate: bool) -> &'a str {
    match picked_line {
        Some(line) if !alternate => line,
        _ => query,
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
        assert_eq!(parse_args(&[]), Ok(Command::Launcher));
        assert_eq!(parse_args(&["--dmenu"]), Ok(Command::Dmenu { prompt: None }));
        let prompt = Some("Pick one".to_string());
        assert_eq!(parse_args(&["--dmenu", "-p", "Pick one"]), Ok(Command::Dmenu { prompt }));
        let prompt = Some("x".to_string());
        assert_eq!(parse_args(&["--prompt=x", "--dmenu"]), Ok(Command::Dmenu { prompt }));
        assert_eq!(parse_args(&["--help"]), Ok(Command::Help));
    }

    #[test]
    fn says_what_is_wrong() {
        assert_eq!(parse_args(&["--dmenu", "-p"]), Err("-p needs a text after it".into()));
        assert_eq!(parse_args(&["--frobnicate"]), Err("unknown option --frobnicate".into()));
        assert!(parse_args(&["-p", "x"]).is_err());
    }

    #[test]
    fn takes_every_non_empty_line() {
        assert_eq!(dmenu_lines(b"one\n\n  \ntwo words\r\nthree"), ["one", "two words", "three"]);
        assert_eq!(dmenu_lines(b"bad \xff byte\n"), ["bad \u{fffd} byte"]);
    }

    #[test]
    fn prints_the_line_or_what_was_typed() {
        assert_eq!(dmenu_answer(Some("firefox"), "fi", false), "firefox");
        assert_eq!(dmenu_answer(Some("firefox"), "fi", true), "fi");
        assert_eq!(dmenu_answer(None, "something new", false), "something new");
    }
}
