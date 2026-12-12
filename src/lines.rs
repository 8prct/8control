//! Reading and editing `NAME=value` files: shell rc files (`export NAME=…`)
//! and `.env` files. Edits touch only the lines they must; everything else is
//! kept byte for byte.

use crate::model::{LineStyle, Value};

pub const BLOCK_BEGIN: &str = "# >>> 8control >>>";
pub const BLOCK_END: &str = "# <<< 8control <<<";

#[derive(Debug, PartialEq)]
pub struct Parsed {
    pub name: String,
    pub value: Value,
}

pub fn valid_name(n: &str) -> bool {
    let mut c = n.chars();
    matches!(c.next(), Some(ch) if ch == '_' || ch.is_ascii_alphabetic())
        && c.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

/// Split an assignment line into (text before the name, name, raw value).
fn split(line: &str, style: LineStyle) -> Option<(&str, &str, &str)> {
    let line = line.trim_end_matches(['\n', '\r']);
    let t = line.trim_start();
    if t.starts_with('#') {
        return None;
    }
    let rest = match t.strip_prefix("export") {
        Some(r) if r.starts_with([' ', '\t']) => r.trim_start(),
        _ if style == LineStyle::Shell => return None,
        _ => t,
    };
    let eq = rest.find('=')?;
    let name = &rest[..eq];
    if !valid_name(name) {
        return None;
    }
    let head = &line[..line.len() - rest.len()];
    Some((head, name, &rest[eq + 1..]))
}

/// Variables defined in the file. When a name is set more than once, the last
/// definition wins, as it does when the file is sourced.
pub fn parse(content: &str, style: LineStyle) -> Vec<Parsed> {
    let mut out: Vec<Parsed> = Vec::new();
    for line in content.lines() {
        if let Some((_, name, raw)) = split(line, style) {
            let value = parse_value(raw, style);
            match out.iter_mut().find(|p| p.name == name) {
                Some(p) => p.value = value,
                None => out.push(Parsed { name: name.into(), value }),
            }
        }
    }
    out
}

fn parse_value(raw: &str, style: LineStyle) -> Value {
    let raw = raw.trim();
    match style {
        LineStyle::Shell => {
            if raw.contains("security find-generic-password")
                && raw.contains(&format!("-s {}", crate::platform::secrets::SERVICE))
            {
                return Value::Keychain;
            }
            let (v, expands) = unquote_shell(raw);
            if expands { Value::Expansion(raw.into()) } else { Value::Plain(v) }
        }
        LineStyle::Dotenv => {
            let v = unquote_dotenv(raw);
            if v.contains("${") { Value::Expansion(v) } else { Value::Plain(v) }
        }
    }
}

/// Undo shell quoting for one word. Also reports whether the word uses `$` or
/// backticks outside single quotes (so its value depends on the shell).
fn unquote_shell(raw: &str) -> (String, bool) {
    let mut out = String::new();
    let mut expands = false;
    let mut chars = raw.chars().peekable();
    #[derive(PartialEq)]
    enum M { Bare, Single, Double }
    let mut m = M::Bare;
    while let Some(c) = chars.next() {
        match m {
            M::Single => {
                if c == '\'' { m = M::Bare } else { out.push(c) }
            }
            M::Double => match c {
                '"' => m = M::Bare,
                '\\' => match chars.peek() {
                    Some(&n) if matches!(n, '"' | '\\' | '$' | '`') => {
                        out.push(n);
                        chars.next();
                    }
                    _ => out.push('\\'),
                },
                '$' | '`' => {
                    expands = true;
                    out.push(c)
                }
                _ => out.push(c),
            },
            M::Bare => match c {
                '\'' => m = M::Single,
                '"' => m = M::Double,
                '\\' => {
                    if let Some(n) = chars.next() {
                        out.push(n)
                    }
                }
                c if c.is_whitespace() => break,
                '$' | '`' => {
                    expands = true;
                    out.push(c)
                }
                _ => out.push(c),
            },
        }
    }
    (out, expands)
}

fn unquote_dotenv(raw: &str) -> String {
    if let Some(inner) = raw.strip_prefix('"') {
        let mut esc = false;
        for (i, c) in inner.char_indices() {
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                return unescape_dq(&inner[..i]);
            }
        }
    }
    if let Some(inner) = raw.strip_prefix('\'')
        && let Some(end) = inner.find('\'')
    {
        return inner[..end].into();
    }
    match raw.find(" #") {
        Some(i) => raw[..i].trim_end().into(),
        None => raw.into(),
    }
}

fn unescape_dq(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            Some(o) => {
                out.push('\\');
                out.push(o)
            }
            None => out.push('\\'),
        }
    }
    out
}

fn safe_bare(v: &str) -> bool {
    !v.is_empty() && v.chars().all(|c| c.is_ascii_alphanumeric() || "_-./:@%+,=".contains(c))
}

/// Quote a value so the file gives back exactly `v`.
pub fn quote(v: &str, style: LineStyle) -> String {
    if safe_bare(v) {
        return v.into();
    }
    match style {
        LineStyle::Shell => format!("'{}'", v.replace('\'', r"'\''")),
        LineStyle::Dotenv => format!(
            "\"{}\"",
            v.replace('\\', r"\\").replace('"', "\\\"").replace('\n', r"\n")
        ),
    }
}

/// Right-hand side of a shell line that reads the value from the Keychain.
pub fn keychain_rhs(name: &str) -> String {
    format!(
        "\"$(security find-generic-password -s {} -a {name} -w 2>/dev/null)\"",
        crate::platform::secrets::SERVICE
    )
}

fn eol(l: &str) -> &str {
    if l.ends_with("\r\n") {
        "\r\n"
    } else if l.ends_with('\n') {
        "\n"
    } else {
        ""
    }
}

fn defines(l: &str, style: LineStyle, name: &str) -> bool {
    split(l, style).is_some_and(|(_, n, _)| n == name)
}

/// Set `name` to the already-quoted `rhs`. Updates the last definition in
/// place; a new shell variable goes into the 8control block, a new `.env`
/// variable at the end.
pub fn set(content: &str, style: LineStyle, name: &str, rhs: &str) -> String {
    let mut lines: Vec<String> = content.split_inclusive('\n').map(String::from).collect();
    if let Some(i) = lines.iter().rposition(|l| defines(l, style, name)) {
        let (head, _, _) = split(&lines[i], style).expect("line matched above");
        let new = format!("{head}{name}={rhs}{}", eol(&lines[i]));
        lines[i] = new;
        return lines.concat();
    }
    let new_line = match style {
        LineStyle::Shell => format!("export {name}={rhs}\n"),
        LineStyle::Dotenv => format!("{name}={rhs}\n"),
    };
    if style == LineStyle::Shell
        && let Some(end) = lines.iter().position(|l| l.trim_end() == BLOCK_END)
    {
        lines.insert(end, new_line);
        return lines.concat();
    }
    let mut s = lines.concat();
    if !s.is_empty() && !s.ends_with('\n') {
        s.push('\n');
    }
    if style == LineStyle::Shell {
        if !s.is_empty() {
            s.push('\n');
        }
        s += &format!("{BLOCK_BEGIN}\n{new_line}{BLOCK_END}\n");
    } else {
        s += &new_line;
    }
    s
}

/// Remove every definition of `name`.
pub fn delete(content: &str, style: LineStyle, name: &str) -> String {
    content
        .split_inclusive('\n')
        .filter(|l| !defines(l, style, name))
        .collect()
}

/// Rename every definition of `old` to `new`, keeping the values.
pub fn rename(content: &str, style: LineStyle, old: &str, new: &str) -> String {
    content
        .split_inclusive('\n')
        .map(|l| match split(l, style) {
            Some((head, n, raw)) if n == old => format!("{head}{new}={raw}{}", eol(l)),
            _ => l.to_string(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use LineStyle::*;

    fn val(content: &str, style: LineStyle, name: &str) -> Option<Value> {
        parse(content, style).into_iter().find(|p| p.name == name).map(|p| p.value)
    }

    #[test]
    fn parses_shell() {
        let rc = "# comment\nexport A=1\nexport B='x y'\nexport C=\"a \\\"q\\\"\"\nexport D=\"$HOME/bin\"\nexport E=plain # note\nF=notexported\nexport A=2\n";
        assert_eq!(val(rc, Shell, "A"), Some(Value::Plain("2".into())));
        assert_eq!(val(rc, Shell, "B"), Some(Value::Plain("x y".into())));
        assert_eq!(val(rc, Shell, "C"), Some(Value::Plain("a \"q\"".into())));
        assert_eq!(val(rc, Shell, "D"), Some(Value::Expansion("\"$HOME/bin\"".into())));
        assert_eq!(val(rc, Shell, "E"), Some(Value::Plain("plain".into())));
        assert_eq!(val(rc, Shell, "F"), None);
        let kc = format!("export T={}\n", keychain_rhs("T"));
        assert_eq!(val(&kc, Shell, "T"), Some(Value::Keychain));
    }

    #[test]
    fn parses_dotenv() {
        let env = "A=1\nexport B=two\nC=\"line\\nnext\"\nD='lit $x'\nE=v # c\n# X=1\n";
        assert_eq!(val(env, Dotenv, "A"), Some(Value::Plain("1".into())));
        assert_eq!(val(env, Dotenv, "B"), Some(Value::Plain("two".into())));
        assert_eq!(val(env, Dotenv, "C"), Some(Value::Plain("line\nnext".into())));
        assert_eq!(val(env, Dotenv, "D"), Some(Value::Plain("lit $x".into())));
        assert_eq!(val(env, Dotenv, "E"), Some(Value::Plain("v".into())));
        assert_eq!(val(env, Dotenv, "X"), None);
    }

    #[test]
    fn quoting_round_trips() {
        for v in ["simple", "with space", "it's", "a\"b", "$NOT_EXPANDED", "x\\y", ""] {
            let line = format!("export V={}\n", quote(v, Shell));
            assert_eq!(val(&line, Shell, "V"), Some(Value::Plain(v.into())), "shell {v}");
            let line = format!("V={}\n", quote(v, Dotenv));
            assert_eq!(val(&line, Dotenv, "V"), Some(Value::Plain(v.into())), "dotenv {v}");
        }
    }

    #[test]
    fn set_updates_in_place_and_keeps_the_rest() {
        let rc = "# top\n  export A=1 \nexport PATH=/x\n";
        assert_eq!(set(rc, Shell, "A", "9"), "# top\n  export A=9\nexport PATH=/x\n");
    }

    #[test]
    fn set_adds_to_managed_block() {
        let rc = "export PATH=/x";
        let once = set(rc, Shell, "A", "1");
        assert_eq!(once, format!("export PATH=/x\n\n{BLOCK_BEGIN}\nexport A=1\n{BLOCK_END}\n"));
        let twice = set(&once, Shell, "B", "2");
        assert_eq!(
            twice,
            format!("export PATH=/x\n\n{BLOCK_BEGIN}\nexport A=1\nexport B=2\n{BLOCK_END}\n")
        );
        assert_eq!(set("", Dotenv, "A", "1"), "A=1\n");
    }

    #[test]
    fn delete_and_rename() {
        let env = "A=1\nB=2\nA=3\n";
        assert_eq!(delete(env, Dotenv, "A"), "B=2\n");
        assert_eq!(rename(env, Dotenv, "A", "Z"), "Z=1\nB=2\nZ=3\n");
    }
}
