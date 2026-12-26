//! POSIX-style splitting and quoting of argument lists.
//!
//! Only word splitting and quoting are supported. `$VAR`, globs and `#` stay literal, so an
//! argument such as `#fff` or `$HOME` is never silently dropped or rewritten.

use crate::error::{AimError, Result};

/// Splits a user-typed argument string using POSIX shell quoting rules.
///
/// Fails on an unterminated quote or a trailing backslash instead of guessing.
pub fn parse_shell_args(raw: &str) -> Result<Vec<String>> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_word = false;
    let mut chars = raw.chars();

    while let Some(ch) = chars.next() {
        match ch {
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => current.push(c),
                        None => return Err(syntax_error("unterminated single quote")),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(c @ ('"' | '\\' | '$' | '`')) => current.push(c),
                            Some('\n') => {}
                            Some(c) => {
                                current.push('\\');
                                current.push(c);
                            }
                            None => return Err(syntax_error("unterminated double quote")),
                        },
                        Some(c) => current.push(c),
                        None => return Err(syntax_error("unterminated double quote")),
                    }
                }
            }
            '\\' => match chars.next() {
                Some('\n') => {}
                Some(c) => {
                    in_word = true;
                    current.push(c);
                }
                None => return Err(syntax_error("trailing backslash")),
            },
            c if c.is_ascii_whitespace() => {
                if in_word {
                    args.push(std::mem::take(&mut current));
                    in_word = false;
                }
            }
            c => {
                in_word = true;
                current.push(c);
            }
        }
    }

    if in_word {
        args.push(current);
    }
    Ok(args)
}

/// Joins arguments into one editable line that [`parse_shell_args`] parses back unchanged.
#[must_use]
pub fn format_shell_args(args: &[String]) -> String {
    args.iter()
        .map(|arg| quote_shell_arg(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Quotes one argument only when a POSIX shell would otherwise alter it.
#[must_use]
pub fn quote_shell_arg(arg: &str) -> String {
    let is_plain = |c: char| {
        c.is_alphanumeric()
            || matches!(c, '-' | '_' | '.' | '/' | ':' | '=' | '@' | '%' | '+' | ',')
    };
    if !arg.is_empty() && arg.chars().all(is_plain) {
        arg.to_owned()
    } else {
        single_quote(arg)
    }
}

/// Wraps `s` in single quotes, escaping embedded single quotes.
#[must_use]
pub(crate) fn single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn syntax_error(reason: &str) -> AimError {
    AimError::Operation(format!("invalid argument list: {reason}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(raw: &str) -> Vec<String> {
        match parse_shell_args(raw) {
            Ok(v) => v,
            Err(e) => panic!("{raw:?} failed to parse: {e}"),
        }
    }

    #[test]
    fn splits_quotes_and_escapes_like_a_shell() {
        assert_eq!(parse(r#"--title="a b" -x"#), ["--title=a b", "-x"]);
        assert_eq!(parse(r"'a b' c\ d"), ["a b", "c d"]);
        assert_eq!(parse(r#""q\"x" '' "\n""#), ["q\"x", "", "\\n"]);
        assert_eq!(parse("--color #fff $HOME"), ["--color", "#fff", "$HOME"]);
        assert_eq!(parse("  \t "), [""; 0]);
    }

    #[test]
    fn rejects_unbalanced_input() {
        for raw in ["'abc", "\"abc", "abc\\", "\"abc\\"] {
            assert!(parse_shell_args(raw).is_err(), "{raw:?} must be rejected");
        }
    }

    #[test]
    fn formatting_round_trips() {
        let args: Vec<String> = [
            "--title=a b",
            "",
            "it's",
            "$HOME",
            "#x",
            "a\"b",
            "back\\slash",
            "çığ",
            "--class=foo",
            "new\nline",
            "~",
            "*",
        ]
        .map(str::to_owned)
        .to_vec();
        assert_eq!(parse(&format_shell_args(&args)), args);
        assert_eq!(format_shell_args(&args[8..9]), "--class=foo");
    }
}
