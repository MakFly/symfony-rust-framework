//! Parser for `.env` files following Symfony Dotenv 7.4: comments, `export`,
//! literal single-quoted values, double-quoted values (`\"`, `\n`, `\r`,
//! `\\` and `\$` escapes), unquoted values, and `$NAME`, `${NAME}`,
//! `${NAME:-default}` and `${NAME:=default}` references.
//!
//! As in Symfony, references are not resolved while a file is read: every
//! file is parsed to [`Raw`] values, merged, and [`Resolver`] resolves them
//! against the final merge, so `.env.test` can redefine a variable that a
//! value of `.env` refers to. Command substitution (`$(...)`) is rejected:
//! nothing is ever executed.

use std::collections::HashMap;

use crate::ConfigError;

/// A value as written in a file, references unresolved.
pub(crate) type Raw = Vec<Part>;

#[derive(Clone)]
pub(crate) enum Part {
    Literal(String),
    Var {
        name: String,
        default: Option<String>,
        /// `${NAME:=default}`: later references in the same value see the
        /// default when `NAME` is empty.
        assign: bool,
    },
}

/// A syntax error. The message never quotes the content, which may hold
/// secrets.
pub(crate) struct ParseError {
    pub(crate) line: usize,
    pub(crate) message: String,
}

/// Parses a whole file into its entries, in file order.
pub(crate) fn parse(content: &str) -> Result<Vec<(String, Raw)>, ParseError> {
    let error = |message: &str| ParseError {
        line: 1,
        message: message.to_owned(),
    };
    if content.starts_with('\u{feff}') {
        return Err(error(
            "files starting with a byte-order mark are not supported",
        ));
    }
    if content.contains('\0') {
        return Err(error("files containing NUL bytes are not supported"));
    }
    let content = content.replace("\r\n", "\n").replace('\r', "\n");
    let mut parser = Parser {
        chars: content.chars().collect(),
        pos: 0,
        line: 1,
    };
    let mut entries = Vec::new();
    parser.skip_empty_lines();
    while parser.peek().is_some() {
        let name = parser.name()?;
        let value = parser.value(&name)?;
        entries.push((name, value));
    }
    Ok(entries)
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
    line: usize,
}

impl Parser {
    fn error(&self, message: impl Into<String>) -> ParseError {
        ParseError {
            line: self.line,
            message: message.into(),
        }
    }

    fn peek(&self) -> Option<char> {
        self.peek_at(0)
    }

    fn peek_at(&self, offset: usize) -> Option<char> {
        self.chars.get(self.pos + offset).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += 1;
        if c == '\n' {
            self.line += 1;
        }
        Some(c)
    }

    fn eat(&mut self, expected: char) -> bool {
        let found = self.peek() == Some(expected);
        if found {
            self.bump();
        }
        found
    }

    fn skip_while(&mut self, keep: impl Fn(char) -> bool) {
        while self.peek().is_some_and(&keep) {
            self.bump();
        }
    }

    /// Skips blank lines and comment lines.
    fn skip_empty_lines(&mut self) {
        loop {
            self.skip_while(char::is_whitespace);
            if self.peek() != Some('#') {
                return;
            }
            self.skip_while(|c| c != '\n');
        }
    }

    /// Symfony's `VARNAME_REGEX`: `_*[A-Za-z][A-Za-z0-9_]*`. Leaves the
    /// cursor untouched when there is no name.
    fn var_name(&mut self) -> Option<String> {
        let start = self.pos;
        self.skip_while(|c| c == '_');
        if !self.peek().is_some_and(|c| c.is_ascii_alphabetic()) {
            self.pos = start;
            return None;
        }
        self.skip_while(|c| c.is_ascii_alphanumeric() || c == '_');
        Some(self.chars[start..self.pos].iter().collect())
    }

    /// `[export ]NAME=`, with Symfony's messages.
    fn name(&mut self) -> Result<String, ParseError> {
        let exported = self.chars[self.pos..].starts_with(&['e', 'x', 'p', 'o', 'r', 't'])
            && matches!(self.peek_at(6), Some(' ' | '\t'));
        if exported {
            self.pos += 6;
            self.skip_while(|c| c == ' ' || c == '\t');
        }
        let name = self
            .var_name()
            .ok_or_else(|| self.error("invalid character in variable name"))?;
        match self.peek() {
            None | Some('\n' | '#') if exported => {
                Err(self.error("unable to unset an environment variable"))
            }
            Some(' ' | '\t') => {
                Err(self.error("whitespace characters are not supported after the variable name"))
            }
            Some('=') => {
                self.bump();
                Ok(name)
            }
            _ => Err(self.error("missing = in the environment variable declaration")),
        }
    }

    /// The value after `=`: quoted and unquoted segments up to the end of
    /// the line, or past it inside quotes.
    fn value(&mut self, name: &str) -> Result<Raw, ParseError> {
        let start = self.pos;
        self.skip_while(|c| c == ' ' || c == '\t');
        if matches!(self.peek(), None | Some('\n' | '#')) {
            self.skip_while(|c| c != '\n');
            self.skip_empty_lines();
            return Ok(Raw::new());
        }
        if self.pos != start {
            return Err(self.error("whitespace is not supported before the value"));
        }

        let mut value = Value::default();
        loop {
            match self.peek() {
                Some('\'') => self.single_quoted(&mut value)?,
                Some('"') => self.double_quoted(name, &mut value)?,
                _ => {
                    self.unquoted(name, &mut value)?;
                    if self.peek() == Some('#') {
                        break;
                    }
                }
            }
            if matches!(self.peek(), None | Some('\n')) {
                break;
            }
        }
        self.skip_empty_lines();
        Ok(value.parts)
    }

    fn single_quoted(&mut self, value: &mut Value) -> Result<(), ParseError> {
        self.bump();
        loop {
            match self.bump() {
                None => return Err(self.error("missing quote to end the value")),
                Some('\'') => return Ok(()),
                Some(c) => value.push(c),
            }
        }
    }

    fn double_quoted(&mut self, name: &str, value: &mut Value) -> Result<(), ParseError> {
        self.bump();
        loop {
            match self.bump() {
                None => return Err(self.error("missing quote to end the value")),
                Some('"') => return Ok(()),
                Some('\\') => match self.peek() {
                    Some(c @ ('\\' | '$' | '"')) => {
                        self.bump();
                        value.push(c);
                    }
                    Some('n') => {
                        self.bump();
                        value.push('\n');
                    }
                    Some('r') => {
                        self.bump();
                        value.push('\r');
                    }
                    _ => value.push('\\'),
                },
                Some('$') => self.reference(name, value, true)?,
                Some(c) => value.push(c),
            }
        }
    }

    /// Stops at a quote, the end of the line, or a `#` after whitespace.
    /// Trailing whitespace is trimmed; inner whitespace needs quotes unless
    /// the segment holds a `$`, as in Symfony.
    fn unquoted(&mut self, name: &str, value: &mut Value) -> Result<(), ParseError> {
        let mut prev = self.chars[self.pos - 1];
        let mut pending = String::new();
        let mut inner_space = false;
        let mut dollar = false;
        while let Some(c) = self.peek() {
            if matches!(c, '\n' | '"' | '\'') || (c == '#' && matches!(prev, ' ' | '\t')) {
                break;
            }
            self.bump();
            prev = c;
            if c == ' ' || c == '\t' {
                pending.push(c);
                continue;
            }
            if !pending.is_empty() {
                inner_space = true;
                value.push_str(&pending);
                pending.clear();
            }
            match c {
                '\\' => match self.peek() {
                    Some(next @ ('"' | '\'' | '\\' | '$')) => {
                        self.bump();
                        prev = next;
                        dollar |= next == '$';
                        value.push(next);
                    }
                    _ => value.push('\\'),
                },
                '$' => {
                    dollar = true;
                    self.reference(name, value, false)?;
                }
                c => value.push(c),
            }
        }
        if inner_space && !dollar {
            return Err(self.error("a value containing spaces must be surrounded by quotes"));
        }
        Ok(())
    }

    /// After an unescaped `$`. `in_double_quotes` is set when the reference
    /// sits inside a double-quoted segment.
    fn reference(
        &mut self,
        name: &str,
        value: &mut Value,
        in_double_quotes: bool,
    ) -> Result<(), ParseError> {
        if self.peek() == Some('(') {
            return Err(self.error(format!("command substitution in {name} is not supported")));
        }
        if !self.eat('{') {
            match self.var_name() {
                Some(var) => value.parts.push(Part::Var {
                    name: var,
                    default: None,
                    assign: false,
                }),
                None => value.push('$'),
            }
            return Ok(());
        }
        let Some(var) = self.var_name() else {
            value.push_str("${");
            return Ok(());
        };
        let mut default = None;
        let assign = self.peek_at(1) == Some('=');
        if self.peek() == Some(':') && matches!(self.peek_at(1), Some('-' | '=')) {
            self.pos += 2;
            default = Some(self.default_value(&var, in_double_quotes)?);
        }
        if !self.eat('}') {
            return Err(self.error("unclosed braces on variable expansion"));
        }
        let assign = assign && default.is_some();
        value.parts.push(Part::Var {
            name: var,
            default,
            assign,
        });
        Ok(())
    }

    /// The default of `${VAR:-...}` up to `}`. In an unquoted value, Symfony
    /// joins quoted segments before resolving, so `${VAR:-"a b"}` and
    /// `${VAR:-'a b'}` give `a b`. The characters Symfony refuses in a
    /// default (`'`, `"`, `{`, `$`) are rejected once the quotes are removed;
    /// a `}` inside quotes is rejected too, since it would end the default.
    fn default_value(&mut self, var: &str, in_double_quotes: bool) -> Result<String, ParseError> {
        let unsupported = |parser: &Self, c: char| {
            parser.error(format!(
                "unsupported character \"{c}\" in the default value of variable ${var}"
            ))
        };
        let mut text = String::new();
        loop {
            match self.peek() {
                None | Some('}' | '\n') => return Ok(text),
                Some(quote @ ('\'' | '"')) if !in_double_quotes => {
                    self.bump();
                    loop {
                        let c = self
                            .bump()
                            .ok_or_else(|| self.error("missing quote to end the value"))?;
                        match c {
                            c if c == quote => break,
                            '\\' if quote == '"' => match self.peek() {
                                Some(escaped @ ('\\' | '$')) => {
                                    self.bump();
                                    text.push(escaped);
                                }
                                Some('"') => return Err(unsupported(self, '"')),
                                Some('n') => {
                                    self.bump();
                                    text.push('\n');
                                }
                                Some('r') => {
                                    self.bump();
                                    text.push('\r');
                                }
                                _ => text.push('\\'),
                            },
                            '\'' | '"' | '{' | '}' => return Err(unsupported(self, c)),
                            '$' if quote == '"' => return Err(unsupported(self, c)),
                            c => text.push(c),
                        }
                    }
                }
                Some(c @ ('\'' | '"' | '{' | '$')) => return Err(unsupported(self, c)),
                Some(c) => {
                    self.bump();
                    text.push(c);
                }
            }
        }
    }
}

#[derive(Default)]
struct Value {
    parts: Raw,
}

impl Value {
    fn push(&mut self, c: char) {
        match self.parts.last_mut() {
            Some(Part::Literal(text)) => text.push(c),
            _ => self.parts.push(Part::Literal(c.to_string())),
        }
    }

    fn push_str(&mut self, s: &str) {
        s.chars().for_each(|c| self.push(c));
    }
}

/// Resolves merged values: a real variable is literal and wins; a file value
/// has its references resolved against the same merge. A reference to the
/// variable being defined (`X=${X:-default}`) sees an empty value, as in
/// Symfony. An undefined reference is empty; `${NAME:-d}` and `${NAME:=d}`
/// then give `d`, and `:=` also sets `NAME` for the rest of the value.
pub(crate) struct Resolver<'a> {
    real: &'a HashMap<String, String>,
    files: &'a HashMap<String, Raw>,
    done: HashMap<String, String>,
    visiting: Vec<String>,
}

impl<'a> Resolver<'a> {
    pub(crate) fn new(real: &'a HashMap<String, String>, files: &'a HashMap<String, Raw>) -> Self {
        Self {
            real,
            files,
            done: HashMap::new(),
            visiting: Vec::new(),
        }
    }

    pub(crate) fn get(&mut self, name: &str) -> Result<Option<String>, ConfigError> {
        if let Some(value) = self.real.get(name).or_else(|| self.done.get(name)) {
            return Ok(Some(value.clone()));
        }
        let Some(raw) = self.files.get(name) else {
            return Ok(None);
        };
        if self.visiting.iter().any(|v| v == name) {
            return Err(ConfigError::Invalid {
                name: name.to_owned(),
                reason: format!("circular reference through {}", self.visiting.join(", ")),
            });
        }
        self.visiting.push(name.to_owned());
        let mut out = String::new();
        // `${VAR:=default}` assignments, seen by later references of this
        // value. They stay local to it: in Symfony their reach into other
        // variables depends on resolution order.
        let mut assigned: HashMap<&str, &str> = HashMap::new();
        for part in raw {
            match part {
                Part::Literal(text) => out.push_str(text),
                Part::Var {
                    name: var,
                    default,
                    assign,
                } => {
                    let mut value = if var == name {
                        String::new()
                    } else {
                        self.get(var)?.unwrap_or_default()
                    };
                    if value.is_empty()
                        && let Some(set) = assigned.get(var.as_str())
                    {
                        value = (*set).to_owned();
                    }
                    match default {
                        Some(default) if value.is_empty() => {
                            out.push_str(default);
                            if *assign {
                                assigned.insert(var, default);
                            }
                        }
                        _ => out.push_str(&value),
                    }
                }
            }
        }
        self.visiting.pop();
        self.done.insert(name.to_owned(), out.clone());
        Ok(Some(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Parses one file and resolves it with no real variable.
    fn load(content: &str) -> Result<HashMap<String, String>, String> {
        let real = HashMap::new();
        let files: HashMap<String, Raw> = parse(content)
            .map_err(|err| format!("{} on line {}", err.message, err.line))?
            .into_iter()
            .collect();
        let mut resolver = Resolver::new(&real, &files);
        Ok(files
            .keys()
            .map(|name| (name.clone(), resolver.get(name).unwrap().unwrap()))
            .collect())
    }

    #[test]
    fn crlf_line_endings_are_normalized() {
        let vars = load("APP_ENV=prod\r\nQUOTED=\"a\"\r\nOLD_MAC=b\rLAST=c").unwrap();

        assert_eq!(vars["APP_ENV"], "prod");
        assert_eq!(vars["QUOTED"], "a");
        assert_eq!(vars["OLD_MAC"], "b");
        assert_eq!(vars["LAST"], "c");
    }

    #[test]
    fn default_operators_apply_when_the_reference_is_empty() {
        let vars = load(
            "SET=1\nPORT=${HTTP_PORT:-8080}\nWORKERS=${MAX:=4}\nKEPT=${SET:-0}\nSELF=${SELF:-x}\n",
        )
        .unwrap();

        assert_eq!(vars["PORT"], "8080");
        assert_eq!(vars["WORKERS"], "4");
        assert_eq!(vars["KEPT"], "1");
        assert_eq!(vars["SELF"], "x");
        assert_eq!(
            load("A=${B:-x$y}").unwrap_err(),
            "unsupported character \"$\" in the default value of variable $B on line 1"
        );
    }

    #[test]
    fn assign_default_is_seen_by_later_references_in_the_value() {
        let vars = load("PAIR=${HOST:=localhost}:$HOST\nSELF=${SELF:=a}$SELF\n").unwrap();

        assert_eq!(vars["PAIR"], "localhost:localhost");
        assert_eq!(vars["SELF"], "aa");
    }

    #[test]
    fn quoted_default_values_lose_their_quotes() {
        let vars = load(
            "DATABASE_URL=${DATABASE_URL:-\"sqlite::memory:\"}\nNAME=${NAME:-'a b'}\nMIXED=${M:-x\"y\"z}\n",
        )
        .unwrap();

        assert_eq!(vars["DATABASE_URL"], "sqlite::memory:");
        assert_eq!(vars["NAME"], "a b");
        assert_eq!(vars["MIXED"], "xyz");
    }

    #[test]
    fn comment_right_after_equals_is_an_empty_value() {
        let vars = load("SMTP_PASSWORD=# disabled\nNEXT=1\n").unwrap();

        assert_eq!(vars["SMTP_PASSWORD"], "");
        assert_eq!(vars["NEXT"], "1");
    }

    #[test]
    fn unquoted_spaces_are_rejected() {
        assert_eq!(
            load("QUEUE=jobs RETRIES=3\n").unwrap_err(),
            "a value containing spaces must be surrounded by quotes on line 1"
        );
        assert_eq!(
            load("QUEUE= jobs\n").unwrap_err(),
            "whitespace is not supported before the value on line 1"
        );
        let vars = load("TRAILING=jobs   # comment\nWITH_REF=$TRAILING x\n").unwrap();
        assert_eq!(vars["TRAILING"], "jobs");
        assert_eq!(vars["WITH_REF"], "jobs x");
    }

    #[test]
    fn double_quotes_keep_unknown_escapes() {
        let vars = load(r#"TOOLS="C:\tools\n\"x\"\$HOME\\""#).unwrap();

        assert_eq!(vars["TOOLS"], "C:\\tools\n\"x\"$HOME\\");
    }

    #[test]
    fn escaped_quote_in_unquoted_value_is_literal() {
        let vars = load(r#"LABEL=worker\"blue"#).unwrap();

        assert_eq!(vars["LABEL"], "worker\"blue");
    }

    #[test]
    fn command_substitution_is_rejected_and_never_run() {
        assert_eq!(
            load("A=1\nNODE=$(hostname)\n").unwrap_err(),
            "command substitution in NODE is not supported on line 2"
        );
        assert_eq!(
            load("NODE=\"$(hostname)\"").unwrap_err(),
            "command substitution in NODE is not supported on line 1"
        );
        assert_eq!(load(r"NODE=\$(hostname)").unwrap()["NODE"], "$(hostname)");
    }

    #[test]
    fn nul_bytes_are_rejected() {
        assert_eq!(
            load("DATA_DIR=/srv\0/data\n").unwrap_err(),
            "files containing NUL bytes are not supported on line 1"
        );
    }
}
