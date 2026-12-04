//! The names given on the command line: a module (`product_category`) and
//! a type (`ProductCategory`), and the fields of `make:entity`.

use crate::MakeError;

/// Strict and reserved keywords, which cannot name a module or a field.
const KEYWORDS: &[&str] = &[
    "abstract", "as", "async", "await", "become", "box", "break", "const", "continue", "crate",
    "do", "dyn", "else", "enum", "extern", "false", "final", "fn", "for", "gen", "if", "impl",
    "in", "let", "loop", "macro", "match", "mod", "move", "mut", "override", "priv", "pub", "ref",
    "return", "self", "static", "struct", "super", "trait", "true", "try", "type", "typeof",
    "unsafe", "unsized", "use", "virtual", "where", "while", "yield",
];

/// A name given on the command line, as a module and as a type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Names {
    /// `product_category`: the module, the file and the route name.
    pub snake: String,
    /// `ProductCategory`: the type.
    pub pascal: String,
}

impl Names {
    /// Reads `ProductCategory`, `productCategory`, `product_category` or
    /// `product-category`.
    pub fn parse(input: &str) -> Result<Self, MakeError> {
        let snake = to_snake(input.trim());
        check_identifier(&snake, input)?;
        let pascal = to_pascal(&snake);
        Ok(Self { snake, pascal })
    }
}

/// A field of `make:entity`: `price:f64`, or `title` for a `String`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub name: String,
    pub ty: String,
}

impl Field {
    pub fn parse(input: &str) -> Result<Self, MakeError> {
        let (name, ty) = input.split_once(':').unwrap_or((input, "String"));
        let (name, ty) = (name.trim(), ty.trim());
        check_identifier(name, name)?;
        if name == "id" {
            return Err(MakeError::IdField);
        }
        if ty.is_empty() {
            return Err(MakeError::MissingType(name.to_owned()));
        }
        Ok(Self {
            name: name.to_owned(),
            ty: ty.to_owned(),
        })
    }
}

fn check_identifier(snake: &str, input: &str) -> Result<(), MakeError> {
    let valid = snake.starts_with(|c: char| c.is_ascii_lowercase())
        && snake
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && !snake.contains("__")
        && !snake.ends_with('_');
    if !valid {
        return Err(MakeError::InvalidName(input.to_owned()));
    }
    if KEYWORDS.contains(&snake) {
        return Err(MakeError::Keyword(input.to_owned()));
    }
    Ok(())
}

/// A word starts at an uppercase letter that follows a lowercase letter or
/// a digit, or that begins a word after an acronym (`APIClient`: `api`,
/// `client`); `-` and spaces separate words too.
fn to_snake(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut snake = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if c == '-' || c == ' ' {
            snake.push('_');
        } else if c.is_ascii_uppercase() {
            let previous = i.checked_sub(1).map(|p| chars[p]);
            let next = chars.get(i + 1);
            let starts_word = previous.is_some_and(|p| {
                p.is_ascii_lowercase()
                    || p.is_ascii_digit()
                    || (p.is_ascii_uppercase() && next.is_some_and(char::is_ascii_lowercase))
            });
            if starts_word && !snake.ends_with('_') {
                snake.push('_');
            }
            snake.push(c.to_ascii_lowercase());
        } else {
            snake.push(c);
        }
    }
    snake
}

fn to_pascal(snake: &str) -> String {
    snake
        .split('_')
        .map(|word| {
            let mut chars = word.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_ascii_uppercase().to_string() + chars.as_str()
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(snake: &str, pascal: &str) -> Names {
        Names {
            snake: snake.to_owned(),
            pascal: pascal.to_owned(),
        }
    }

    #[test]
    fn every_casing_gives_the_same_names() {
        for input in [
            "ProductCategory",
            "productCategory",
            "product_category",
            "product-category",
        ] {
            assert_eq!(
                Names::parse(input),
                Ok(names("product_category", "ProductCategory"))
            );
        }
    }

    #[test]
    fn an_acronym_is_one_word() {
        assert_eq!(
            Names::parse("APIClient"),
            Ok(names("api_client", "ApiClient"))
        );
        assert_eq!(
            Names::parse("Oauth2Token"),
            Ok(names("oauth2_token", "Oauth2Token"))
        );
    }

    #[test]
    fn a_name_must_make_an_identifier() {
        for input in ["", "2fa", "product!", "_product", "product__category"] {
            assert_eq!(
                Names::parse(input),
                Err(MakeError::InvalidName(input.to_owned()))
            );
        }
        assert_eq!(
            Names::parse("Type"),
            Err(MakeError::Keyword("Type".to_owned()))
        );
    }

    #[test]
    fn a_field_is_a_string_unless_typed() {
        let field = |name: &str, ty: &str| Field {
            name: name.to_owned(),
            ty: ty.to_owned(),
        };
        assert_eq!(Field::parse("title"), Ok(field("title", "String")));
        assert_eq!(Field::parse("price: f64"), Ok(field("price", "f64")));
        assert_eq!(
            Field::parse("tags:Vec<String>"),
            Ok(field("tags", "Vec<String>"))
        );
        assert_eq!(Field::parse("id:u64"), Err(MakeError::IdField));
        assert_eq!(
            Field::parse("price:"),
            Err(MakeError::MissingType("price".to_owned()))
        );
    }
}
