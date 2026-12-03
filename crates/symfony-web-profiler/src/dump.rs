//! Values as VarDumper's `HtmlDumper` prints them for the profiler's
//! `profiler_dump()` Twig function.

use std::cell::Cell;
use std::fmt::Write as _;

use serde_json::Value;

/// Numbers the dumps of one page: each `<pre>` has its own id.
#[derive(Debug, Default)]
pub struct Dumper {
    next: Cell<u32>,
}

impl Dumper {
    /// `value` as `profiler_dump(value, maxDepth: max_depth)` prints it:
    /// the whole value, nested arrays collapsed by the page's script past
    /// `max_depth`.
    pub fn dump(&self, value: &Value, max_depth: u32) -> String {
        let id = self.next.get();
        self.next.set(id + 1);
        let mut out = format!("<pre class=sf-dump id=sf-dump-{id} data-indent-pad=\"  \">");
        write_value(&mut out, value, 0);
        let _ = write!(
            out,
            "</pre><script>Sfdump(\"sf-dump-{id}\", {{\"maxDepth\":{max_depth}}})</script>"
        );
        out
    }
}

fn write_value(out: &mut String, value: &Value, depth: usize) {
    match value {
        Value::Null => out.push_str("<span class=sf-dump-const>null</span>"),
        Value::Bool(flag) => {
            let _ = write!(out, "<span class=sf-dump-const>{flag}</span>");
        }
        Value::Number(number) => {
            let text = match number.as_f64() {
                Some(float) if !number.is_i64() && !number.is_u64() => php_float(float),
                _ => number.to_string(),
            };
            let _ = write!(out, "<span class=sf-dump-num>{text}</span>");
        }
        Value::String(text) => write_string(out, text, depth),
        Value::Array(items) => write_array(
            out,
            items.len(),
            items
                .iter()
                .enumerate()
                .map(|(index, item)| (format!("<span class=sf-dump-index>{index}</span>"), item)),
            depth,
        ),
        Value::Object(map) => write_array(
            out,
            map.len(),
            map.iter().map(|(key, item)| (key_html(key), item)),
            depth,
        ),
    }
}

/// A PHP float as `var_dump` writes it: `2.0`, `0.1`, `1.0E+25`.
fn php_float(float: f64) -> String {
    if float.is_finite() && float.abs() >= 1e15 {
        let text = format!("{float:E}");
        let (mantissa, exponent) = text.split_once('E').unwrap_or((&text, "0"));
        let mantissa = if mantissa.contains('.') {
            mantissa.to_owned()
        } else {
            format!("{mantissa}.0")
        };
        let sign = if exponent.starts_with('-') { "" } else { "+" };
        format!("{mantissa}E{sign}{exponent}")
    } else if float.is_finite() && float.fract() == 0.0 {
        format!("{float:.1}")
    } else {
        float.to_string()
    }
}

/// A key: an integer-like key is a PHP integer key, printed bare.
fn key_html(key: &str) -> String {
    let is_int = key == "0"
        || (!key.starts_with('0')
            && !key.starts_with("-0")
            && key.parse::<i64>().is_ok_and(|n| n.to_string() == key));
    if is_int {
        format!("<span class=sf-dump-key>{key}</span>")
    } else {
        format!("\"<span class=sf-dump-key>{}</span>\"", escape(key))
    }
}

fn write_array<'a>(
    out: &mut String,
    len: usize,
    items: impl Iterator<Item = (String, &'a Value)>,
    depth: usize,
) {
    if len == 0 {
        out.push_str("[]");
        return;
    }
    let state = if depth == 0 { "expanded" } else { "compact" };
    let _ = writeln!(
        out,
        "<span class=sf-dump-note>array:{len}</span> [<samp data-depth={} class=sf-dump-{state}>",
        depth + 1
    );
    let indent = "  ".repeat(depth + 1);
    for (key, item) in items {
        let _ = write!(out, "{indent}{key} => ");
        write_value(out, item, depth + 1);
        out.push('\n');
    }
    let _ = write!(out, "{}</samp>]", "  ".repeat(depth));
}

fn write_string(out: &mut String, text: &str, depth: usize) {
    if text.is_empty() {
        out.push_str("\"\"");
        return;
    }
    if text.contains('\n') {
        let indent = "  ".repeat(depth);
        // Each line's title is the whole string's length, as in Symfony.
        let length = text.chars().count();
        out.push_str("\"\"\"\n");
        let mut lines = text.split_inclusive('\n').peekable();
        while let Some(line) = lines.next() {
            out.push_str(&indent);
            write_str_span(out, line, length);
            out.push('\n');
            if lines.peek().is_none() && line.ends_with('\n') {
                out.push_str(&indent);
            }
        }
        let _ = write!(out, "{indent}\"\"\"");
        return;
    }
    out.push('"');
    write_str_span(out, text, text.chars().count());
    out.push('"');
}

/// One `sf-dump-str` span; `length` (in characters) is its title.
fn write_str_span(out: &mut String, text: &str, length: usize) {
    if length > 1 {
        let _ = write!(
            out,
            "<span class=sf-dump-str title=\"{length} characters\">"
        );
    } else {
        out.push_str("<span class=sf-dump-str>");
    }
    for c in text.chars() {
        match c {
            '\n' => out.push_str("<span class=\"sf-dump-default sf-dump-ns\">\\n</span>"),
            '\t' => out.push_str("<span class=\"sf-dump-default\">\\t</span>"),
            '\r' => out.push_str("<span class=\"sf-dump-default\">\\r</span>"),
            '\0' => out.push_str("<span class=\"sf-dump-default\">\\0</span>"),
            c if c.is_control() => {
                let _ = write!(
                    out,
                    "<span class=\"sf-dump-default\">\\x{:02X}</span>",
                    c as u32
                );
            }
            c => push_escaped(out, c),
        }
    }
    out.push_str("</span>");
}

fn push_escaped(out: &mut String, c: char) {
    match c {
        '&' => out.push_str("&amp;"),
        '<' => out.push_str("&lt;"),
        '>' => out.push_str("&gt;"),
        '"' => out.push_str("&quot;"),
        '\'' => out.push_str("&#039;"),
        c if c.is_ascii() => out.push(c),
        c => {
            let _ = write!(out, "&#{};", c as u32);
        }
    }
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        push_escaped(&mut out, c);
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::Dumper;

    /// Strips the numbered wrapper to compare the dumped value alone.
    fn body(dumper: &Dumper, value: serde_json::Value) -> String {
        let html = dumper.dump(&value, 1);
        let start = html.find('>').unwrap() + 1;
        let end = html.find("</pre>").unwrap();
        html[start..end].to_owned()
    }

    /// Each case's expected text is what Symfony 8.1's `HtmlDumper` prints
    /// for the same PHP value.
    #[test]
    fn dumps_values_as_symfony_html_dumper() {
        let dumper = Dumper::default();
        let cases = [
            (json!(null), "<span class=sf-dump-const>null</span>"),
            (json!(42), "<span class=sf-dump-num>42</span>"),
            (json!(2.0), "<span class=sf-dump-num>2.0</span>"),
            (json!(1.0e25), "<span class=sf-dump-num>1.0E+25</span>"),
            (json!("x"), "\"<span class=sf-dump-str>x</span>\""),
            (
                json!("hello <b>"),
                "\"<span class=sf-dump-str title=\"9 characters\">hello &lt;b&gt;</span>\"",
            ),
            (json!("é"), "\"<span class=sf-dump-str>&#233;</span>\""),
            (json!([]), "[]"),
            (
                json!({"name": "world", "nested": {"a": 1}}),
                "<span class=sf-dump-note>array:2</span> [<samp data-depth=1 class=sf-dump-expanded>\n  \"<span class=sf-dump-key>name</span>\" => \"<span class=sf-dump-str title=\"5 characters\">world</span>\"\n  \"<span class=sf-dump-key>nested</span>\" => <span class=sf-dump-note>array:1</span> [<samp data-depth=2 class=sf-dump-compact>\n    \"<span class=sf-dump-key>a</span>\" => <span class=sf-dump-num>1</span>\n  </samp>]\n</samp>]",
            ),
            (
                json!("a\nb"),
                "\"\"\"\n<span class=sf-dump-str title=\"3 characters\">a<span class=\"sf-dump-default sf-dump-ns\">\\n</span></span>\n<span class=sf-dump-str title=\"3 characters\">b</span>\n\"\"\"",
            ),
        ];
        for (value, expected) in cases {
            assert_eq!(body(&dumper, value.clone()), expected, "{value}");
        }
    }
}
