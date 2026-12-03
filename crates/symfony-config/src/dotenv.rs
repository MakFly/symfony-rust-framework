//! Parser for `.env` files in Symfony's Dotenv format: comments, `export`,
//! literal single-quoted values, double-quoted values with escapes, unquoted
//! values, and `$NAME` or `${NAME}` expansion.

use std::collections::HashMap;

/// Parses `content` and merges its entries into `into`.
///
/// As in Symfony, `$NAME` resolves to the real variable, else to a value
/// already in `into` (earlier files and earlier lines of this one), else to
/// an empty string. On a syntax error, returns the line where the entry
/// starts; the content itself is never returned, it may hold secrets.
pub(crate) fn parse(
    content: &str,
    real: &HashMap<String, String>,
    into: &mut HashMap<String, String>,
) -> Result<(), usize> {
    let mut parser = Parser {
        chars: content.chars().collect(),
        pos: 0,
        line: 1,
    };
    loop {
        parser.skip_while(char::is_whitespace);
        match parser.peek() {
            None => return Ok(()),
            Some('#') => {
                parser.skip_while(|c| c != '\n');
                continue;
            }
            Some(_) => {}
        }
        let line = parser.line;
        let mut name = parser.name();
        if name == "export" && matches!(parser.peek(), Some(' ' | '\t')) {
            parser.skip_while(|c| c == ' ' || c == '\t');
            name = parser.name();
        }
        if name.is_empty() || !parser.eat('=') {
            return Err(line);
        }
        let value = parser.value(real, into).map_err(|()| line)?;
        into.insert(name, value);
    }
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
    line: usize,
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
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

    fn skip_while(&mut self, keep: impl Fn(char) -> bool) -> String {
        let mut skipped = String::new();
        while let Some(c) = self.peek().filter(|&c| keep(c)) {
            skipped.push(c);
            self.bump();
        }
        skipped
    }

    /// A variable name: a letter or `_`, then letters, digits or `_`.
    fn name(&mut self) -> String {
        if !self
            .peek()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        {
            return String::new();
        }
        self.skip_while(|c| c.is_ascii_alphanumeric() || c == '_')
    }

    /// Reads a value up to the end of the line, or past it inside quotes.
    fn value(
        &mut self,
        real: &HashMap<String, String>,
        vars: &HashMap<String, String>,
    ) -> Result<String, ()> {
        let mut out = String::new();
        loop {
            match self.peek() {
                None | Some('\n') => return Ok(out),
                Some('\'') => {
                    self.bump();
                    loop {
                        match self.bump().ok_or(())? {
                            '\'' => break,
                            c => out.push(c),
                        }
                    }
                }
                Some('"') => {
                    self.bump();
                    loop {
                        match self.bump().ok_or(())? {
                            '"' => break,
                            '\\' => match self.bump().ok_or(())? {
                                'n' => out.push('\n'),
                                'r' => out.push('\r'),
                                't' => out.push('\t'),
                                c @ ('"' | '\\' | '$') => out.push(c),
                                c => {
                                    out.push('\\');
                                    out.push(c);
                                }
                            },
                            '$' => self.expand(&mut out, real, vars)?,
                            c => out.push(c),
                        }
                    }
                }
                Some(' ' | '\t') => {
                    let spaces = self.skip_while(|c| c == ' ' || c == '\t');
                    if matches!(self.peek(), None | Some('\n' | '#')) {
                        self.skip_while(|c| c != '\n');
                        return Ok(out);
                    }
                    out.push_str(&spaces);
                }
                Some('\\') => {
                    self.bump();
                    if self.eat('$') {
                        out.push('$');
                    } else {
                        out.push('\\');
                    }
                }
                Some('$') => {
                    self.bump();
                    self.expand(&mut out, real, vars)?;
                }
                Some(c) => {
                    self.bump();
                    out.push(c);
                }
            }
        }
    }

    /// Expands the variable after a `$` already consumed. A `$` not followed
    /// by a name stays literal.
    fn expand(
        &mut self,
        out: &mut String,
        real: &HashMap<String, String>,
        vars: &HashMap<String, String>,
    ) -> Result<(), ()> {
        let braced = self.eat('{');
        let name = self.name();
        if braced && (name.is_empty() || !self.eat('}')) {
            return Err(());
        }
        if name.is_empty() {
            out.push('$');
            return Ok(());
        }
        let value = real.get(&name).or_else(|| vars.get(&name));
        out.push_str(value.map_or("", String::as_str));
        Ok(())
    }
}
