//! The `Exec` key: quoting and field codes.
//!
//! The value is unescaped as a key-file string first (`Group::string`), and only then
//! split here: the spec defines the two escaping levels in that order.

use std::fmt;

/// What field codes expand to. The launcher never passes files or URLs, so `%f`, `%F`,
/// `%u` and `%U` always expand to nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct ExecContext<'a> {
    /// The translated `Name`, for `%c`.
    pub name: &'a str,
    /// The `Icon` value, for `%i`.
    pub icon: Option<&'a str>,
    /// The path of the `.desktop` file, for `%k`.
    pub location: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecError {
    /// A `"` is never closed.
    UnterminatedQuote,
    /// Nothing is left to run.
    Empty,
}

impl fmt::Display for ExecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExecError::UnterminatedQuote => f.write_str("the Exec line has an unclosed quote"),
            ExecError::Empty => f.write_str("the Exec line is empty"),
        }
    }
}

impl std::error::Error for ExecError {}

/// Splits an `Exec` value into the program and its arguments, with field codes expanded.
pub fn expand(exec: &str, context: &ExecContext<'_>) -> Result<Vec<String>, ExecError> {
    let mut out = Vec::new();
    for arg in tokenize(exec)? {
        match arg.pieces.as_slice() {
            [Piece::Code('i')] => {
                if let Some(icon) = context.icon {
                    out.push("--icon".to_string());
                    out.push(icon.to_string());
                }
            }
            [Piece::Code('f' | 'F' | 'u' | 'U')] => {}
            pieces => {
                let mut text = String::new();
                let mut had_code = false;
                for piece in pieces {
                    match piece {
                        Piece::Text(literal) => text.push_str(literal),
                        Piece::Code(code) => {
                            had_code = true;
                            match code {
                                '%' => text.push('%'),
                                'c' => text.push_str(context.name),
                                'k' => text.push_str(context.location.unwrap_or("")),
                                // Files and URLs are never passed; `%i` inside a longer
                                // argument has no defined meaning; the rest are deprecated
                                // or unknown. The spec says to drop all of them.
                                _ => {}
                            }
                        }
                    }
                }
                // An argument that was only a code expanding to nothing disappears, but
                // an explicit `""` stays an empty argument.
                if !(text.is_empty() && had_code) {
                    out.push(text);
                }
            }
        }
    }
    if out.is_empty() {
        return Err(ExecError::Empty);
    }
    Ok(out)
}

#[derive(Debug)]
enum Piece {
    Text(String),
    /// The character after `%`.
    Code(char),
}

#[derive(Debug, Default)]
struct Arg {
    pieces: Vec<Piece>,
}

impl Arg {
    fn push_char(&mut self, c: char) {
        match self.pieces.last_mut() {
            Some(Piece::Text(text)) => text.push(c),
            _ => self.pieces.push(Piece::Text(c.to_string())),
        }
    }
}

fn tokenize(exec: &str) -> Result<Vec<Arg>, ExecError> {
    let mut args = Vec::new();
    // `Some` once an argument has started, even an empty `""` one.
    let mut current: Option<Arg> = None;
    let mut quoted = false;
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' | '\n' if !quoted => {
                if let Some(arg) = current.take() {
                    args.push(arg);
                }
            }
            '"' => {
                quoted = !quoted;
                current.get_or_insert_default();
            }
            '\\' if quoted => {
                let arg = current.get_or_insert_default();
                let mut rest = chars.clone();
                match rest.next() {
                    Some(escaped @ ('"' | '`' | '$' | '\\')) => {
                        arg.push_char(escaped);
                        chars = rest;
                    }
                    _ => arg.push_char('\\'),
                }
            }
            '%' => {
                let arg = current.get_or_insert_default();
                match chars.next() {
                    Some(code) => arg.pieces.push(Piece::Code(code)),
                    None => arg.push_char('%'),
                }
            }
            _ => current.get_or_insert_default().push_char(c),
        }
    }
    if quoted {
        return Err(ExecError::UnterminatedQuote);
    }
    args.extend(current);
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(exec: &str) -> Vec<String> {
        expand(exec, &ExecContext::default()).expect("valid Exec")
    }

    #[test]
    fn drops_file_and_url_codes() {
        assert_eq!(run("nautilus --new-window %U"), ["nautilus", "--new-window"]);
        assert_eq!(run("firefox %u"), ["firefox"]);
        assert_eq!(run("gimp %F"), ["gimp"]);
        assert_eq!(run("mpv -- %f"), ["mpv", "--"]);
    }

    #[test]
    fn keeps_the_rest_of_an_argument_around_a_code() {
        assert_eq!(run("app --url=%u --x"), ["app", "--url=", "--x"]);
    }

    #[test]
    fn splits_on_any_run_of_blanks() {
        assert_eq!(run("  app \t-a   -b "), ["app", "-a", "-b"]);
    }

    #[test]
    fn honours_quotes_and_their_escapes() {
        assert_eq!(run(r#""/opt/My App/app" --flag"#), ["/opt/My App/app", "--flag"]);
        assert_eq!(
            run(r#"sh -c "echo \"hi\" \$HOME \` \\""#),
            ["sh", "-c", r#"echo "hi" $HOME ` \"#]
        );
        // A backslash before anything else stays as it is.
        assert_eq!(run(r#"app "a\b""#), ["app", r"a\b"]);
        assert_eq!(run(r#"app """#), ["app", ""]);
        assert_eq!(run(r#"app --title="A B""#), ["app", "--title=A B"]);
    }

    #[test]
    fn expands_icon_name_and_location() {
        let context = ExecContext {
            name: "Files Manager",
            icon: Some("org.gnome.Nautilus"),
            location: Some("/x/a.desktop"),
        };
        assert_eq!(
            expand("app %i --title %c --from %k", &context).expect("valid Exec"),
            [
                "app",
                "--icon",
                "org.gnome.Nautilus",
                "--title",
                "Files Manager",
                "--from",
                "/x/a.desktop"
            ]
        );
        let bare = ExecContext { name: "App", icon: None, location: None };
        assert_eq!(expand("app %i %k x", &bare).expect("valid Exec"), ["app", "x"]);
    }

    #[test]
    fn handles_percent_signs() {
        assert_eq!(run("printf 100%%"), ["printf", "100%"]);
        // Deprecated and unknown codes are removed; a trailing `%` is kept.
        assert_eq!(run("app %d %D %n %N %v %m %z x%"), ["app", "x%"]);
    }

    #[test]
    fn rejects_broken_lines() {
        assert_eq!(
            expand(r#"app "open"#, &ExecContext::default()),
            Err(ExecError::UnterminatedQuote)
        );
        assert_eq!(expand("  ", &ExecContext::default()), Err(ExecError::Empty));
        assert_eq!(expand("%U", &ExecContext::default()), Err(ExecError::Empty));
    }
}
