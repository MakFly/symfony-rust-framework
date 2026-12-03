//! `#[cfg]` predicates, evaluated the way rustc does for the crate being built.

use proc_macro2::TokenStream;
use syn::ext::IdentExt;
use syn::parse::{ParseStream, Parser};
use syn::punctuated::Punctuated;
use syn::{Ident, LitBool, LitStr, Token};

/// Answers a configuration option: `(name, None)` for `unix`,
/// `(name, Some(value))` for `feature = "x"`. `test` is never asked: see
/// [`State`].
pub(crate) type Cfg<'a> = &'a dyn Fn(&str, Option<&str>) -> bool;

/// What a set of `#[cfg]` predicates says about an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum State {
    Enabled,
    Disabled,
    /// Enabled in one of the library build and its unit-test build only. The
    /// two builds share one build-script run, hence one generated container.
    DependsOnTest,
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

    /// The state of an item guarded by this predicate.
    pub(crate) fn state(&self, cfg: Cfg) -> State {
        match (self.evaluate(cfg, false), self.evaluate(cfg, true)) {
            (true, true) => State::Enabled,
            (false, false) => State::Disabled,
            _ => State::DependsOnTest,
        }
    }
}

impl State {
    /// The state of an item guarded by both `self` and `other`.
    pub(crate) fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::Disabled, _) | (_, Self::Disabled) => Self::Disabled,
            (Self::DependsOnTest, _) | (_, Self::DependsOnTest) => Self::DependsOnTest,
            _ => Self::Enabled,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(name: &str, value: Option<&str>) -> bool {
        matches!((name, value), ("unix", None) | ("feature", Some("on")))
    }

    fn state(source: &str) -> Result<State, String> {
        parse(source.parse().unwrap())
            .map(|predicate| predicate.state(&cfg))
            .map_err(|error| error.to_string())
    }

    #[test]
    fn stable_predicate_forms_are_evaluated() {
        assert_eq!(state("true").unwrap(), State::Enabled);
        assert_eq!(state("false").unwrap(), State::Disabled);
        assert_eq!(state("unix,").unwrap(), State::Enabled);
        assert_eq!(
            state("all(unix, feature = \"on\",)").unwrap(),
            State::Enabled
        );
        assert_eq!(state("any(windows, not(unix))").unwrap(), State::Disabled);
        assert_eq!(state("all()").unwrap(), State::Enabled);
        assert_eq!(state("any()").unwrap(), State::Disabled);
        assert_eq!(
            state("only(unix)").unwrap_err(),
            "unsupported `cfg` predicate `only(...)`"
        );
    }

    #[test]
    fn test_dependent_predicates_are_told_apart() {
        assert_eq!(state("test").unwrap(), State::DependsOnTest);
        assert_eq!(state("not(test)").unwrap(), State::DependsOnTest);
        assert_eq!(state("any(test, unix)").unwrap(), State::Enabled);
        assert_eq!(state("all(test, windows)").unwrap(), State::Disabled);
    }
}
