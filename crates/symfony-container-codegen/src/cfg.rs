//! `#[cfg]` predicates, evaluated the way rustc does for the crate being built.

use proc_macro2::TokenStream;
use syn::ext::IdentExt;
use syn::parse::{ParseStream, Parser};
use syn::punctuated::Punctuated;
use syn::{Ident, LitBool, LitStr, Token};

/// Answers a configuration option: `(name, None)` for `unix`,
/// `(name, Some(value))` for `feature = "x"`. `test` is never asked: see
/// [`Presence`].
pub(crate) type Cfg<'a> = &'a dyn Fn(&str, Option<&str>) -> bool;

/// In which builds an item exists: the library build and its unit-test
/// build. The two share one build-script run, hence one generated
/// container, so an item present in only one of them cannot be wired.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Presence {
    pub library: bool,
    pub tests: bool,
}

impl Presence {
    pub(crate) const ALWAYS: Self = Self {
        library: true,
        tests: true,
    };

    /// Present where both `self` and `other` are. Each build is tracked on
    /// its own, so `cfg(test)` and `cfg(not(test))` together give never.
    pub(crate) fn and(self, other: Self) -> Self {
        Self {
            library: self.library && other.library,
            tests: self.tests && other.tests,
        }
    }

    /// Present where `self` or `other` is.
    pub(crate) fn or(self, other: Self) -> Self {
        Self {
            library: self.library || other.library,
            tests: self.tests || other.tests,
        }
    }

    pub(crate) fn never(self) -> bool {
        !self.library && !self.tests
    }

    pub(crate) fn depends_on_test(self) -> bool {
        self.library != self.tests
    }
}

#[derive(Debug)]
pub(crate) enum Predicate {
    Bool(bool),
    Option(String, Option<String>),
    All(Vec<Predicate>),
    Any(Vec<Predicate>),
    Not(Box<Predicate>),
}

/// Parses the tokens inside `cfg(...)`: one predicate, an optional trailing comma.
pub(crate) fn parse(tokens: TokenStream) -> syn::Result<Predicate> {
    let single = |input: ParseStream| {
        let predicate = predicate(input)?;
        if !input.is_empty() {
            input.parse::<Token![,]>()?;
        }
        Ok(predicate)
    };
    single.parse2(tokens)
}

fn predicate(input: ParseStream) -> syn::Result<Predicate> {
    if input.peek(LitBool) {
        return Ok(Predicate::Bool(input.parse::<LitBool>()?.value));
    }
    let ident = input.call(Ident::parse_any)?;
    let name = ident.unraw().to_string();
    if input.peek(Token![=]) {
        input.parse::<Token![=]>()?;
        return Ok(Predicate::Option(
            name,
            Some(input.parse::<LitStr>()?.value()),
        ));
    }
    if !input.peek(syn::token::Paren) {
        return Ok(Predicate::Option(name, None));
    }
    let content;
    syn::parenthesized!(content in input);
    let list: Vec<Predicate> =
        Punctuated::<Predicate, Token![,]>::parse_terminated_with(&content, predicate)?
            .into_iter()
            .collect();
    match name.as_str() {
        "all" => Ok(Predicate::All(list)),
        "any" => Ok(Predicate::Any(list)),
        "not" if list.len() == 1 => Ok(Predicate::Not(Box::new(
            list.into_iter().next().expect("one"),
        ))),
        _ => Err(syn::Error::new(
            ident.span(),
            format!("unsupported `cfg` predicate `{name}(...)`"),
        )),
    }
}

impl Predicate {
    fn evaluate(&self, cfg: Cfg, test: bool) -> bool {
        match self {
            Self::Bool(value) => *value,
            Self::Option(name, None) if name == "test" => test,
            Self::Option(name, value) => cfg(name, value.as_deref()),
            Self::All(list) => list.iter().all(|p| p.evaluate(cfg, test)),
            Self::Any(list) => list.iter().any(|p| p.evaluate(cfg, test)),
            Self::Not(inner) => !inner.evaluate(cfg, test),
        }
    }

    /// Whether the predicate holds outside unit tests.
    pub(crate) fn holds(&self, cfg: Cfg) -> bool {
        self.evaluate(cfg, false)
    }

    /// The builds an item guarded by this predicate exists in.
    pub(crate) fn presence(&self, cfg: Cfg) -> Presence {
        Presence {
            library: self.evaluate(cfg, false),
            tests: self.evaluate(cfg, true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(name: &str, value: Option<&str>) -> bool {
        matches!((name, value), ("unix", None) | ("feature", Some("on")))
    }

    const ENABLED: Presence = Presence::ALWAYS;
    const DISABLED: Presence = Presence {
        library: false,
        tests: false,
    };
    const LIBRARY: Presence = Presence {
        library: true,
        tests: false,
    };
    const TESTS: Presence = Presence {
        library: false,
        tests: true,
    };

    fn state(source: &str) -> Result<Presence, String> {
        parse(source.parse().unwrap())
            .map(|predicate| predicate.presence(&cfg))
            .map_err(|error| error.to_string())
    }

    #[test]
    fn stable_predicate_forms_are_evaluated() {
        assert_eq!(state("true").unwrap(), ENABLED);
        assert_eq!(state("false").unwrap(), DISABLED);
        assert_eq!(state("unix,").unwrap(), ENABLED);
        assert_eq!(state("all(unix, feature = \"on\",)").unwrap(), ENABLED);
        assert_eq!(state("any(windows, not(unix))").unwrap(), DISABLED);
        assert_eq!(state("all()").unwrap(), ENABLED);
        assert_eq!(state("any()").unwrap(), DISABLED);
        assert_eq!(
            state("only(unix)").unwrap_err(),
            "unsupported `cfg` predicate `only(...)`"
        );
    }

    #[test]
    fn test_dependent_predicates_are_told_apart() {
        assert_eq!(state("test").unwrap(), TESTS);
        assert_eq!(state("not(test)").unwrap(), LIBRARY);
        assert_eq!(state("any(test, unix)").unwrap(), ENABLED);
        assert_eq!(state("all(test, windows)").unwrap(), DISABLED);
    }

    #[test]
    fn opposite_test_conditions_give_never() {
        assert!(TESTS.and(LIBRARY).never());
        assert!(TESTS.and(ENABLED).depends_on_test());
        assert_eq!(LIBRARY.and(ENABLED), LIBRARY);
    }
}
