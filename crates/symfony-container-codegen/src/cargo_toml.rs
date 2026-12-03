//! The part of a `Cargo.toml` the build scripts need: `[lib] name` and the
//! dependency keys that rename a package.
//!
//! No TOML crate is allowed in this workspace, so this is a small parser of
//! TOML 1.0 documents: tables, array tables, dotted and quoted keys, every
//! string form, arrays and inline tables (both may span lines). It keeps
//! strings (multi-line ones too) and booleans and flattens everything into full key paths, so
//! `[dependencies.mailer] package = "x"`, `[dependencies] mailer.package =
//! "x"` and `mailer = { package = "x" }` all give
//! `dependencies.mailer.package = "x"`. Cargo has already validated the file
//! when a build script runs; syntax this parser does not know stops the build
//! with its line number instead of being skipped.

use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Value {
    Str(String),
    Bool(bool),
    Other,
}

#[derive(Debug, Default)]
pub(crate) struct Document {
    /// Every `[table]` and `[[array table]]` header, in order.
    tables: Vec<Vec<String>>,
    /// Every scalar with its full key path.
    entries: Vec<(Vec<String>, Value)>,
}

/// A dependency entry: its key and what it says about the package.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Dependency {
    pub key: String,
    /// `package = "..."`: the key renames this package.
    pub package: Option<String>,
    /// `workspace = true`: the entry is inherited from `[workspace.dependencies]`.
    pub workspace: bool,
    /// `<target>` of `[target.<target>.dependencies]`.
    pub target: Option<String>,
}

pub(crate) fn parse(text: &str) -> Result<Document, String> {
    let mut parser = Parser {
        chars: text.chars().collect(),
        pos: 0,
        document: Document::default(),
    };
    match parser.document() {
        Ok(()) => Ok(parser.document),
        Err(message) => Err(format!("line {}: {message}", parser.line())),
    }
}

impl Document {
    pub(crate) fn string(&self, path: &[&str]) -> Option<&str> {
        self.entries.iter().find_map(|(key, value)| match value {
            Value::Str(value) if key.iter().eq(path) => Some(value.as_str()),
            _ => None,
        })
    }

    /// Whether this file declares `[workspace]`.
    pub(crate) fn is_workspace_root(&self) -> bool {
        self.tables
            .iter()
            .chain(self.entries.iter().map(|(key, _)| key))
            .any(|path| path.first().is_some_and(|first| first == "workspace"))
    }

    /// The entries of `[dependencies]` and `[target.<cfg>.dependencies]`.
    /// Build and dev dependencies are left out: only normal dependencies
    /// hand their `links` metadata to the build script.
    pub(crate) fn dependencies(&self) -> Vec<Dependency> {
        self.collect_dependencies(|path| match path {
            ["dependencies", ..] => Some(1),
            ["target", _, "dependencies", ..] => Some(3),
            _ => None,
        })
    }

    /// [`Document::dependencies`] plus `[dev-dependencies]` and
    /// `[target.<cfg>.dev-dependencies]`: every crate the code of the
    /// package (library, binaries, tests) may name. Build dependencies are
    /// left out: the attribute macros and the generated container are
    /// never compiled into a build script.
    pub(crate) fn code_dependencies(&self) -> Vec<Dependency> {
        self.collect_dependencies(|path| match path {
            ["dependencies" | "dev-dependencies", ..] => Some(1),
            ["target", _, "dependencies" | "dev-dependencies", ..] => Some(3),
            _ => None,
        })
    }

    /// The entries of `[workspace.dependencies]`.
    pub(crate) fn workspace_dependencies(&self) -> Vec<Dependency> {
        self.collect_dependencies(|path| match path {
            ["workspace", "dependencies", ..] => Some(2),
            _ => None,
        })
    }

    /// `table` gives the length of the table path when an entry sits in a
    /// dependency table.
    fn collect_dependencies(&self, table: impl Fn(&[&str]) -> Option<usize>) -> Vec<Dependency> {
        let mut found: BTreeMap<Vec<&str>, Dependency> = BTreeMap::new();
        for (path, value) in &self.entries {
            let path: Vec<&str> = path.iter().map(String::as_str).collect();
            let Some(rest) = table(&path).map(|len| &path[len..]) else {
                continue;
            };
            let Some((&key, field)) = rest.split_first() else {
                continue;
            };
            // The table path up to the key tells `[dependencies] a` from
            // `[target.x.dependencies] a`.
            let id = path[..path.len() - field.len()].to_vec();
            let target = match path.as_slice() {
                ["target", target, ..] => Some((*target).to_owned()),
                _ => None,
            };
            let dependency = found.entry(id).or_insert_with(|| Dependency {
                key: key.to_owned(),
                target,
                ..Dependency::default()
            });
            match (field, value) {
                (["package"], Value::Str(package)) => dependency.package = Some(package.clone()),
                (["workspace"], Value::Bool(workspace)) => dependency.workspace = *workspace,
                _ => {}
            }
        }
        found.into_values().collect()
    }
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
    document: Document,
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn starts_with(&self, text: &str) -> bool {
        text.chars()
            .enumerate()
            .all(|(offset, char)| self.chars.get(self.pos + offset) == Some(&char))
    }

    fn line(&self) -> usize {
        let end = self.pos.min(self.chars.len());
        1 + self.chars[..end].iter().filter(|&&c| c == '\n').count()
    }

    fn expect(&mut self, char: char) -> Result<(), String> {
        if self.peek() == Some(char) {
            self.pos += 1;
            Ok(())
        } else {
            Err(format!("expected `{char}`"))
        }
    }

    /// Skips spaces and tabs; with `lines`, also line breaks and comments.
    fn skip(&mut self, lines: bool) {
        while let Some(char) = self.peek() {
            match char {
                ' ' | '\t' => self.pos += 1,
                '\r' | '\n' if lines => self.pos += 1,
                '#' if lines => self.skip_comment(),
                _ => break,
            }
        }
    }

    fn skip_comment(&mut self) {
        while self.peek().is_some_and(|char| char != '\n') {
            self.pos += 1;
        }
    }

    fn document(&mut self) -> Result<(), String> {
        let mut table = Vec::new();
        loop {
            self.skip(true);
            match self.peek() {
                None => return Ok(()),
                Some('[') => {
                    self.pos += 1;
                    let array = self.peek() == Some('[');
                    if array {
                        self.pos += 1;
                    }
                    table = self.key()?;
                    self.expect(']')?;
                    if array {
                        self.expect(']')?;
                    }
                    self.document.tables.push(table.clone());
                }
                Some(_) => {
                    let mut path = table.clone();
                    path.extend(self.key()?);
                    self.expect('=')?;
                    self.skip(false);
                    self.value(path)?;
                }
            }
            self.end_of_line()?;
        }
    }

    fn end_of_line(&mut self) -> Result<(), String> {
        self.skip(false);
        if self.peek() == Some('#') {
            self.skip_comment();
        }
        match self.peek() {
            None | Some('\n') => Ok(()),
            Some('\r') if self.chars.get(self.pos + 1) == Some(&'\n') => Ok(()),
            Some(_) => Err("expected the end of the line".to_owned()),
        }
    }

    /// A dotted key such as `a`, `a.b` or `"a.b".'c'`, with the spaces around it.
    fn key(&mut self) -> Result<Vec<String>, String> {
        let mut segments = Vec::new();
        loop {
            self.skip(false);
            let segment = match self.peek() {
                Some('"') => self.basic_string()?,
                Some('\'') => self.literal_string()?,
                _ => {
                    let start = self.pos;
                    while self
                        .peek()
                        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                    {
                        self.pos += 1;
                    }
                    if start == self.pos {
                        return Err("expected a key".to_owned());
                    }
                    self.chars[start..self.pos].iter().collect()
                }
            };
            segments.push(segment);
            self.skip(false);
            if self.peek() != Some('.') {
                return Ok(segments);
            }
            self.pos += 1;
        }
    }

    fn value(&mut self, path: Vec<String>) -> Result<(), String> {
        let value = match self.peek() {
            Some('"') if self.starts_with("\"\"\"") => Value::Str(self.multiline_string('"')?),
            Some('\'') if self.starts_with("'''") => Value::Str(self.multiline_string('\'')?),
            Some('"') => Value::Str(self.basic_string()?),
            Some('\'') => Value::Str(self.literal_string()?),
            Some('{') => return self.inline_table(path),
            Some('[') => return self.array(),
            _ => self.bare_value()?,
        };
        self.document.entries.push((path, value));
        Ok(())
    }

    fn basic_string(&mut self) -> Result<String, String> {
        self.pos += 1;
        let mut value = String::new();
        loop {
            match self.peek() {
                None | Some('\n') => return Err("unterminated string".to_owned()),
                Some('"') => {
                    self.pos += 1;
                    return Ok(value);
                }
                Some('\\') => {
                    self.pos += 1;
                    value.push(self.escape()?);
                }
                Some(char) => {
                    self.pos += 1;
                    value.push(char);
                }
            }
        }
    }

    fn escape(&mut self) -> Result<char, String> {
        let char = self.peek().ok_or("unterminated string")?;
        self.pos += 1;
        let digits = match char {
            'b' => return Ok('\u{8}'),
            't' => return Ok('\t'),
            'n' => return Ok('\n'),
            'f' => return Ok('\u{c}'),
            'r' => return Ok('\r'),
            '"' | '\\' => return Ok(char),
            'u' => 4,
            'U' => 8,
            _ => return Err(format!("unknown escape `\\{char}`")),
        };
        let end = self.pos + digits;
        let hex: String = self
            .chars
            .get(self.pos..end)
            .ok_or("short escape")?
            .iter()
            .collect();
        self.pos = end;
        u32::from_str_radix(&hex, 16)
            .ok()
            .and_then(char::from_u32)
            .ok_or_else(|| format!("invalid escape `\\{char}{hex}`"))
    }

    fn literal_string(&mut self) -> Result<String, String> {
        self.pos += 1;
        let start = self.pos;
        while self.peek().is_some_and(|char| char != '\'' && char != '\n') {
            self.pos += 1;
        }
        let value = self.chars[start..self.pos].iter().collect();
        self.expect('\'')?;
        Ok(value)
    }

    /// A `"""` (with escapes) or `'''` (raw) string.
    fn multiline_string(&mut self, quote: char) -> Result<String, String> {
        self.pos += 3;
        // A line break right after the opening delimiter is not content.
        if self.starts_with("\r\n") {
            self.pos += 2;
        } else if self.peek() == Some('\n') {
            self.pos += 1;
        }
        let mut value = String::new();
        loop {
            match self.peek() {
                None => return Err("unterminated multi-line string".to_owned()),
                Some(char) if char == quote => {
                    let run = self.chars[self.pos..]
                        .iter()
                        .take_while(|&&c| c == quote)
                        .count();
                    if run >= 3 {
                        // Up to two quotes may sit right before the closing delimiter.
                        value.extend(std::iter::repeat_n(quote, (run - 3).min(2)));
                        self.pos += 3 + (run - 3).min(2);
                        return Ok(value);
                    }
                    value.extend(std::iter::repeat_n(quote, run));
                    self.pos += run;
                }
                Some('\\') if quote == '"' => {
                    self.pos += 1;
                    // A backslash ending a line trims the whitespace that follows.
                    let rest = &self.chars[self.pos..];
                    let blank = rest.iter().take_while(|c| c.is_whitespace()).count();
                    if rest[..blank].contains(&'\n') {
                        self.pos += blank;
                    } else {
                        value.push(self.escape()?);
                    }
                }
                Some(char) => {
                    self.pos += 1;
                    value.push(char);
                }
            }
        }
    }

    fn inline_table(&mut self, path: Vec<String>) -> Result<(), String> {
        self.pos += 1;
        loop {
            self.skip(true);
            if self.peek() == Some('}') {
                self.pos += 1;
                return Ok(());
            }
            let mut key = path.clone();
            key.extend(self.key()?);
            self.expect('=')?;
            self.skip(false);
            self.value(key)?;
            self.skip(true);
            match self.peek() {
                Some(',') => self.pos += 1,
                Some('}') => {}
                _ => return Err("expected `,` or `}`".to_owned()),
            }
        }
    }

    /// Skips an array: no field this crate reads is an array.
    fn array(&mut self) -> Result<(), String> {
        self.pos += 1;
        loop {
            self.skip(true);
            if self.peek() == Some(']') {
                self.pos += 1;
                return Ok(());
            }
            let kept = self.document.entries.len();
            self.value(Vec::new())?;
            self.document.entries.truncate(kept);
            self.skip(true);
            match self.peek() {
                Some(',') => self.pos += 1,
                Some(']') => {}
                _ => return Err("expected `,` or `]`".to_owned()),
            }
        }
    }

    /// A boolean, number or date.
    fn bare_value(&mut self) -> Result<Value, String> {
        let start = self.pos;
        while self
            .peek()
            .is_some_and(|char| !matches!(char, ',' | '}' | ']' | '#' | '\r' | '\n'))
        {
            self.pos += 1;
        }
        let text: String = self.chars[start..self.pos].iter().collect();
        match text.trim() {
            "" => Err("expected a value".to_owned()),
            "true" => Ok(Value::Bool(true)),
            "false" => Ok(Value::Bool(false)),
            _ => Ok(Value::Other),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dependency(key: &str, package: Option<&str>, workspace: bool) -> Dependency {
        Dependency {
            key: key.to_owned(),
            package: package.map(str::to_owned),
            workspace,
            target: None,
        }
    }

    fn in_target(target: &str, dependency: Dependency) -> Dependency {
        Dependency {
            target: Some(target.to_owned()),
            ..dependency
        }
    }

    #[test]
    fn every_way_of_writing_a_renamed_dependency_is_read() {
        let document = parse(
            "[dependencies]\n\
             a = { package = \"pa\", path = \"../a\", features = [\"x\", \"y,z\"] }\n\
             b.package = 'pb'\n\
             c = \"1.0\" # package = \"pc\"\n\
             [dependencies.d]\n\
             package = \"pd\"\n\
             [dependencies . \"e\"]\n\
             workspace = true\n",
        )
        .unwrap();
        assert_eq!(
            document.dependencies(),
            [
                dependency("a", Some("pa"), false),
                dependency("b", Some("pb"), false),
                dependency("c", None, false),
                dependency("d", Some("pd"), false),
                dependency("e", None, true),
            ]
        );
    }

    #[test]
    fn quoted_header_segments_keep_their_dots() {
        let document = parse(
            "[target.'cfg(target_feature = \"sse4.2\")'.dependencies.mailer]\n\
             package = \"bundle\"\n\
             [target.\"cfg(unix)\".dependencies]\n\
             clock = { package = \"time-bundle\" }\n",
        )
        .unwrap();
        assert_eq!(
            document.dependencies(),
            [
                in_target(
                    "cfg(target_feature = \"sse4.2\")",
                    dependency("mailer", Some("bundle"), false)
                ),
                in_target("cfg(unix)", dependency("clock", Some("time-bundle"), false)),
            ]
        );
    }

    #[test]
    fn a_dependency_keyed_package_is_still_a_dependency() {
        let inline = parse("[dependencies]\npackage = { package = \"bundle\" }\n").unwrap();
        let table = parse("[dependencies.package]\npackage = \"bundle\"\n").unwrap();
        let dotted = parse("[dependencies]\npackage.package = \"bundle\"\n").unwrap();
        for document in [inline, table, dotted] {
            assert_eq!(
                document.dependencies(),
                [dependency("package", Some("bundle"), false)]
            );
        }
    }

    #[test]
    fn workspace_dependencies_are_read_from_the_workspace_table() {
        let document = parse(
            "[workspace]\nmembers = [\n  \"app\", # the app\n  \"bundle\",\n]\n\n\
             [workspace.dependencies]\nmailer = { package = \"bundle\", path = \"bundle\" }\n",
        )
        .unwrap();
        assert!(document.is_workspace_root());
        assert!(document.dependencies().is_empty());
        assert_eq!(
            document.workspace_dependencies(),
            [dependency("mailer", Some("bundle"), false)]
        );
    }

    #[test]
    fn other_tables_are_not_dependencies() {
        let document = parse(
            "[package.metadata.release]\ncomponent = { package = \"bundle\" }\n\
             [dev-dependencies]\nmailer = { package = \"bundle\" }\n",
        )
        .unwrap();
        assert!(document.dependencies().is_empty());
        assert!(!document.is_workspace_root());
    }

    #[test]
    fn strings_and_scalars_are_read() {
        let document = parse(
            "[package]\nname = \"a\\u0062c\"\ndescription = \"\"\"\nmulti \"two\" \"\"quotes\"\"\"\n\
             version = \"1.0\"\npublish = false\n[[bin]]\nname = 'main'\n\
             [lib]\nname = \"mailer\" # public API\ndate = 1979-05-27 07:32:00\n",
        )
        .unwrap();
        assert_eq!(document.string(&["package", "name"]), Some("abc"));
        assert_eq!(document.string(&["lib", "name"]), Some("mailer"));
        assert_eq!(document.string(&["bin", "name"]), Some("main"));
    }

    #[test]
    fn unknown_syntax_names_its_line() {
        assert_eq!(
            parse("[package]\nname = \"a\" \"b\"\n").unwrap_err(),
            "line 2: expected the end of the line"
        );
    }

    #[test]
    fn multi_line_strings_keep_their_value() {
        let document = parse(
            "[dependencies]\npackage = { package = '''my-bundle''', path = \"../b\" }\n\
             mailer = { package = \"\"\"\nmy-\\\n   bundle\"\"\" }\n\
             [package]\ndescription = \"\"\"say \"\"hi\"\"\"\"\"\n",
        )
        .unwrap();
        assert_eq!(
            document.dependencies(),
            [
                dependency("mailer", Some("my-bundle"), false),
                dependency("package", Some("my-bundle"), false),
            ]
        );
        assert_eq!(
            document.string(&["package", "description"]),
            Some("say \"\"hi\"\"")
        );
    }
}
