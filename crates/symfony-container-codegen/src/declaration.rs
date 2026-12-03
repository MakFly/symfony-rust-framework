//! Rules of a `#[service]` declaration, shared by the attribute macro and
//! the build-script scanner so both accept and reject the same structs.

use proc_macro2::TokenStream;
use syn::{
    Fields, GenericArgument, Ident, ItemStruct, Path, PathArguments, Type, TypeParamBound, TypePath,
};

/// How many instances of a service exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// One instance per container (the default).
    Shared,
    /// One instance per `RequestScope`.
    Request,
}

impl Scope {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::Request => "request",
        }
    }

    pub(crate) fn from_manifest(value: &str) -> Option<Self> {
        match value {
            "shared" => Some(Self::Shared),
            "request" => Some(Self::Request),
            _ => None,
        }
    }
}

/// Parses the arguments of `#[service(...)]`: nothing, or `scope = "request"`.
pub fn parse_service_args(args: TokenStream) -> syn::Result<Scope> {
    let mut scope = None;
    let parser = syn::meta::parser(|meta| {
        if !meta.path.is_ident("scope") {
            return Err(meta.error("unknown `#[service]` argument, expected `scope = \"request\"`"));
        }
        if scope.is_some() {
            return Err(meta.error("`scope` is set twice"));
        }
        let value: syn::LitStr = meta.value()?.parse()?;
        if value.value() != "request" {
            return Err(syn::Error::new(
                value.span(),
                "`scope` must be \"request\"; a service is shared by default",
            ));
        }
        scope = Some(Scope::Request);
        Ok(())
    });
    syn::parse::Parser::parse2(parser, args)?;
    Ok(scope.unwrap_or(Scope::Shared))
}

/// What the container injects into a field of a `#[service]` struct.
#[derive(Clone)]
pub enum FieldKind<'a> {
    /// `Arc<T>`: the service `T`.
    Service(&'a TypePath),
    /// `Arc<dyn Trait>`: the implementation chosen for `Trait`.
    Trait(&'a Path),
    /// `Tagged<dyn Trait>`: every service tagged `Trait`.
    Tagged(&'a Path),
    /// `#[autowire(env = "NAME")]`: the variable, converted to the field type.
    Env(String),
    /// `#[autowire(param = "name")]`: a field of a `#[parameters]` struct.
    Param(String),
    /// `#[autowire(default)]`: `Default::default()`, the service's own
    /// state (a cache, a lock). No dependency.
    Default,
    /// `#[autowire(channel = "name")]`: the logger of a declared log
    /// channel (Symfony's `#[WithMonologChannel]`), built from the channel
    /// name with `From<&'static str>`.
    Channel(String),
}

impl FieldKind<'_> {
    /// Whether the field is a value (`#[autowire]`) rather than a service.
    pub fn is_value(&self) -> bool {
        matches!(self, Self::Env(_) | Self::Param(_) | Self::Channel(_))
    }
}

/// One field of a `#[service]` struct.
#[derive(Clone)]
pub struct ServiceField<'a> {
    pub ident: &'a Ident,
    pub kind: FieldKind<'a>,
}

/// The fields of a `#[service]` struct and what each one receives.
///
/// A service has named fields only, no generic parameters, and every field
/// is `Arc<T>` where `T` is a service, `Arc<dyn Trait>`, `Tagged<dyn Trait>`
/// a value marked `#[autowire(env = "NAME")]` or
/// `#[autowire(param = "name")]`, or a field marked `#[autowire(default)]`.
pub fn service_fields(item: &ItemStruct) -> syn::Result<Vec<ServiceField<'_>>> {
    let name = &item.ident;
    if !item.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &item.generics,
            format!(
                "`{name}` cannot have generic parameters, the container builds one concrete type per service"
            ),
        ));
    }
    if let Fields::Unnamed(fields) = &item.fields {
        return Err(syn::Error::new_spanned(
            fields,
            format!("`{name}` must have named fields"),
        ));
    }
    item.fields
        .iter()
        .map(|field| {
            let ident = field.ident.as_ref().expect("named or unit fields");
            let mut autowire = field.attrs.iter().filter(|a| a.path().is_ident("autowire"));
            if let Some(attr) = autowire.next() {
                if let Some(again) = autowire.next() {
                    return Err(syn::Error::new_spanned(
                        again,
                        "a field takes one `#[autowire]`",
                    ));
                }
                let kind = parse_autowire(attr)?;
                return Ok(ServiceField { ident, kind });
            }
            let kind = field_kind(&field.ty).ok_or_else(|| {
                syn::Error::new_spanned(
                    &field.ty,
                    format!(
                        "fields of `{name}` must be `Arc<T>` where `T` is a service, `Arc<dyn Trait>`, `Tagged<dyn Trait>`, a value marked `#[autowire(env = \"NAME\")]`, `#[autowire(param = \"name\")]` or `#[autowire(channel = \"name\")]`, or a field marked `#[autowire(default)]`"
                    ),
                )
            })?;
            Ok(ServiceField { ident, kind })
        })
        .collect()
}

/// `#[autowire(env = "NAME")]`, `#[autowire(param = "name")]` or
/// `#[autowire(default)]` or `#[autowire(channel = "name")]`.
fn parse_autowire(attr: &syn::Attribute) -> syn::Result<FieldKind<'static>> {
    let expected = "expected `#[autowire(env = \"NAME\")]`, `#[autowire(param = \"name\")]`, `#[autowire(default)]` or `#[autowire(channel = \"name\")]`";
    let mut kind = None;
    let syn::Meta::List(list) = &attr.meta else {
        return Err(syn::Error::new_spanned(attr, expected));
    };
    let parser = syn::meta::parser(|meta| {
        if kind.is_some() {
            return Err(
                meta.error("`#[autowire]` takes one of `env`, `param`, `default` or `channel`")
            );
        }
        if meta.path.is_ident("default") {
            kind = Some(FieldKind::Default);
            return Ok(());
        }
        let value: syn::LitStr = meta.value()?.parse()?;
        let name = value.value();
        if meta.path.is_ident("env") {
            let valid = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            if !valid {
                return Err(syn::Error::new(
                    value.span(),
                    "an environment variable name has letters, digits and `_`, and does not start with a digit",
                ));
            }
            kind = Some(FieldKind::Env(name));
        } else if meta.path.is_ident("param") {
            if syn::parse_str::<Ident>(&name).is_err() {
                return Err(syn::Error::new(
                    value.span(),
                    "a parameter is named after a field of a `#[parameters]` struct",
                ));
            }
            kind = Some(FieldKind::Param(name));
        } else if meta.path.is_ident("channel") {
            if !is_channel_name(&name) {
                return Err(syn::Error::new(value.span(), CHANNEL_NAME));
            }
            kind = Some(FieldKind::Channel(name));
        } else {
            return Err(meta.error(expected));
        }
        Ok(())
    });
    syn::parse::Parser::parse2(parser, list.tokens.clone())?;
    kind.ok_or_else(|| syn::Error::new_spanned(attr, expected))
}

/// What a log channel name may hold.
pub(crate) const CHANNEL_NAME: &str =
    "a log channel name has lowercase letters, digits and `_`, and starts with a letter";

/// Whether `name` is a valid log channel name: `mailer`, `http_client`.
pub(crate) fn is_channel_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// The parameter names of a `#[parameters]` struct: its named fields.
pub fn parameter_names(item: &ItemStruct) -> syn::Result<Vec<&Ident>> {
    match &item.fields {
        Fields::Named(fields) => Ok(fields
            .named
            .iter()
            .map(|field| field.ident.as_ref().expect("named fields"))
            .collect()),
        _ => Err(syn::Error::new_spanned(
            &item.ident,
            format!(
                "`{}` must have named fields: each one is a parameter",
                item.ident
            ),
        )),
    }
}

/// The arguments of `#[parameters]`: none.
pub fn parse_parameters_args(args: TokenStream) -> syn::Result<()> {
    if let Some(token) = args.into_iter().next() {
        return Err(syn::Error::new(
            token.span(),
            "`#[parameters]` takes no arguments; each field is a parameter",
        ));
    }
    Ok(())
}

fn field_kind(ty: &Type) -> Option<FieldKind<'_>> {
    if let Some(inner) = generic_inner(ty, "Tagged") {
        return dyn_trait(inner).map(FieldKind::Tagged);
    }
    match generic_inner(ty, "Arc")? {
        Type::Path(inner) => Some(FieldKind::Service(inner)),
        inner => dyn_trait(inner).map(FieldKind::Trait),
    }
}

/// `T` for a type written `<wrapper><T>` (any path ending in `wrapper`).
fn generic_inner<'a>(ty: &'a Type, wrapper: &str) -> Option<&'a Type> {
    let Type::Path(path) = ty else {
        return None;
    };
    let last = path.path.segments.last()?;
    if last.ident != wrapper {
        return None;
    }
    let PathArguments::AngleBracketed(args) = &last.arguments else {
        return None;
    };
    match args.args.first()? {
        GenericArgument::Type(inner) if args.args.len() == 1 => Some(inner),
        _ => None,
    }
}

/// The trait of `dyn Trait`: one trait bound, no generic arguments.
pub(crate) fn dyn_trait(ty: &Type) -> Option<&Path> {
    let Type::TraitObject(object) = ty else {
        return None;
    };
    object.dyn_token?;
    match object.bounds.iter().collect::<Vec<_>>().as_slice() {
        [TypeParamBound::Trait(bound)]
            if bound.lifetimes.is_none()
                && bound.maybe.is_none()
                && bound
                    .path
                    .segments
                    .iter()
                    .all(|segment| segment.arguments.is_none()) =>
        {
            Some(&bound.path)
        }
        _ => None,
    }
}

/// The arguments of `#[as_alias]`: none.
pub fn parse_as_alias_args(args: TokenStream) -> syn::Result<()> {
    if let Some(token) = args.into_iter().next() {
        return Err(syn::Error::new(
            token.span(),
            "`#[as_alias]` takes no arguments; put it on the `impl Trait for Service` block to inject",
        ));
    }
    Ok(())
}

/// The arguments of `#[tag]` on an `impl Trait for Service` block: nothing
/// or `priority = <i32>`. Returns the priority, `0` by default.
pub fn parse_tag_args(args: TokenStream) -> syn::Result<i32> {
    let mut priority = None;
    let parser = syn::meta::parser(|meta| {
        if !meta.path.is_ident("priority") {
            return Err(meta.error("unknown `#[tag]` argument, expected `priority = <integer>`"));
        }
        if priority.is_some() {
            return Err(meta.error("`priority` is set twice"));
        }
        priority = Some(parse_priority(meta.value()?)?);
        Ok(())
    });
    syn::parse::Parser::parse2(parser, args)?;
    Ok(priority.unwrap_or(0))
}

/// The arguments of `#[decorates]`: `dyn Trait`, then optionally
/// `priority = <i32>` (`0` by default). Returns the trait path and the
/// priority.
pub fn parse_decorates_args(args: TokenStream) -> syn::Result<(Path, i32)> {
    let parser = |input: syn::parse::ParseStream| {
        let expected =
            "expected `#[decorates(dyn Trait)]` or `#[decorates(dyn Trait, priority = <integer>)]`";
        if !input.peek(syn::Token![dyn]) {
            return Err(input.error(expected));
        }
        input.parse::<syn::Token![dyn]>()?;
        let path = Path::parse_mod_style(input)?;
        let mut priority = 0;
        if !input.is_empty() {
            input.parse::<syn::Token![,]>()?;
            let key: Ident = input.parse()?;
            if key != "priority" {
                return Err(syn::Error::new(key.span(), expected));
            }
            input.parse::<syn::Token![=]>()?;
            priority = parse_priority(input)?;
        }
        if !input.is_empty() {
            return Err(input.error(expected));
        }
        Ok((path, priority))
    };
    syn::parse::Parser::parse2(parser, args)
}

/// The arguments of `#[autoconfigure_tag]`: none.
pub fn parse_autoconfigure_tag_args(args: TokenStream) -> syn::Result<()> {
    if let Some(token) = args.into_iter().next() {
        return Err(syn::Error::new(
            token.span(),
            "`#[autoconfigure_tag]` takes no arguments; set a priority with `#[tag(priority = ...)]` on an implementation",
        ));
    }
    Ok(())
}

/// An `i32` literal, optionally negative.
fn parse_priority(input: syn::parse::ParseStream) -> syn::Result<i32> {
    let negative: Option<syn::Token![-]> = input.parse()?;
    let literal: syn::LitInt = input.parse()?;
    let digits: i64 = literal.base10_parse()?;
    let value = if negative.is_some() { -digits } else { digits };
    i32::try_from(value)
        .map_err(|_| syn::Error::new(literal.span(), "the priority must fit in an `i32`"))
}

/// The last segment of a path: `Logger` for `crate::log::Logger`.
pub(crate) fn path_name(path: &Path) -> String {
    path.segments
        .last()
        .map(|segment| segment.ident.to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dependencies(source: &str) -> Result<Vec<String>, String> {
        let item: ItemStruct = syn::parse_str(source).unwrap();
        service_fields(&item)
            .map(|fields| {
                fields
                    .iter()
                    .map(|field| match &field.kind {
                        FieldKind::Service(ty) => path_name(&ty.path),
                        FieldKind::Trait(path) => format!("dyn {}", path_name(path)),
                        FieldKind::Tagged(path) => format!("tagged {}", path_name(path)),
                        FieldKind::Env(name) => format!("env {name}"),
                        FieldKind::Param(name) => format!("param {name}"),
                        FieldKind::Default => "default".to_owned(),
                        FieldKind::Channel(name) => format!("channel {name}"),
                    })
                    .collect()
            })
            .map_err(|error| error.to_string())
    }

    #[test]
    fn named_arc_fields_are_dependencies() {
        assert_eq!(
            dependencies(
                "struct A { b: Arc<crate::b::B>, c: std::sync::Arc<C>, d: Arc<dyn mail::Mailer>, e: Tagged<dyn Exporter>, #[autowire(env = \"SMTP_PORT\")] f: u16, #[autowire(param = \"sender\")] g: String, #[autowire(channel = \"mailer\")] h: Logger }"
            )
            .unwrap(),
            [
                "B",
                "C",
                "dyn Mailer",
                "tagged Exporter",
                "env SMTP_PORT",
                "param sender",
                "channel mailer"
            ]
        );
        assert_eq!(dependencies("struct A;").unwrap(), Vec::<String>::new());
    }

    #[test]
    fn autowire_default_field_is_no_dependency() {
        let item: ItemStruct =
            syn::parse_str("struct A { b: Arc<B>, #[autowire(default)] state: Mutex<u8> }")
                .unwrap();
        let fields = service_fields(&item).unwrap();
        assert!(matches!(fields[1].kind, FieldKind::Default));
        assert!(!fields[1].kind.is_value());
        let item: ItemStruct =
            syn::parse_str("struct A { #[autowire(default, env = \"A\")] state: u8 }").unwrap();
        assert!(service_fields(&item).is_err());
    }

    #[test]
    fn invalid_declarations_are_rejected() {
        assert_eq!(
            dependencies("struct A(Arc<B>);").unwrap_err(),
            "`A` must have named fields"
        );
        assert_eq!(
            dependencies("struct A { b: B }").unwrap_err(),
            "fields of `A` must be `Arc<T>` where `T` is a service, `Arc<dyn Trait>`, `Tagged<dyn Trait>`, a value marked `#[autowire(env = \"NAME\")]`, `#[autowire(param = \"name\")]` or `#[autowire(channel = \"name\")]`, or a field marked `#[autowire(default)]`"
        );
        for (field, error) in [
            (
                "#[autowire(env = \"1PORT\")] p: u16",
                "an environment variable name has letters, digits and `_`, and does not start with a digit",
            ),
            (
                "#[autowire(param = \"app.sender\")] p: String",
                "a parameter is named after a field of a `#[parameters]` struct",
            ),
            (
                "#[autowire(service = \"x\")] p: u16",
                "expected `#[autowire(env = \"NAME\")]`, `#[autowire(param = \"name\")]`, `#[autowire(default)]` or `#[autowire(channel = \"name\")]`",
            ),
            (
                "#[autowire(env = \"A\", param = \"b\")] p: u16",
                "`#[autowire]` takes one of `env`, `param`, `default` or `channel`",
            ),
            (
                "#[autowire(channel = \"Mailer\")] l: Logger",
                "a log channel name has lowercase letters, digits and `_`, and starts with a letter",
            ),
        ] {
            assert_eq!(
                dependencies(&format!("struct A {{ {field} }}")).unwrap_err(),
                error
            );
        }
        for field in [
            "Arc<dyn Mailer + Send>",
            "Arc<dyn Repo<User>>",
            "Arc<[u8]>",
            "Tagged<Exporter>",
        ] {
            assert!(
                dependencies(&format!("struct A {{ b: {field} }}")).is_err(),
                "{field}"
            );
        }
        assert_eq!(
            dependencies("struct A<T> { b: Arc<T> }").unwrap_err(),
            "`A` cannot have generic parameters, the container builds one concrete type per service"
        );
    }

    #[test]
    fn tag_priority_is_parsed() {
        let parse = |args: &str| parse_tag_args(args.parse().unwrap()).map_err(|e| e.to_string());
        assert_eq!(parse(""), Ok(0));
        assert_eq!(parse("priority = 10"), Ok(10));
        assert_eq!(parse("priority = -5"), Ok(-5));
        assert_eq!(
            parse("priority = 3000000000").unwrap_err(),
            "the priority must fit in an `i32`"
        );
        assert_eq!(
            parse("name = \"x\"").unwrap_err(),
            "unknown `#[tag]` argument, expected `priority = <integer>`"
        );
    }

    #[test]
    fn decorated_trait_and_priority_are_parsed() {
        let parse = |args: &str| {
            parse_decorates_args(args.parse().unwrap())
                .map(|(path, priority)| (path_name(&path), priority))
                .map_err(|e| e.to_string())
        };
        assert_eq!(parse("dyn mail::Mailer"), Ok(("Mailer".to_owned(), 0)));
        assert_eq!(
            parse("dyn Mailer, priority = -1"),
            Ok(("Mailer".to_owned(), -1))
        );
        let expected =
            "expected `#[decorates(dyn Trait)]` or `#[decorates(dyn Trait, priority = <integer>)]`";
        assert_eq!(parse("Mailer").unwrap_err(), expected);
        assert_eq!(parse("dyn Mailer, order = 1").unwrap_err(), expected);
    }

    #[test]
    fn scope_argument_is_parsed() {
        let parse = |args: &str| parse_service_args(args.parse().unwrap());
        assert_eq!(parse("").unwrap(), Scope::Shared);
        assert_eq!(parse("scope = \"request\"").unwrap(), Scope::Request);
        assert_eq!(
            parse("scope = \"session\"").unwrap_err().to_string(),
            "`scope` must be \"request\"; a service is shared by default"
        );
        assert_eq!(
            parse("lazy = true").unwrap_err().to_string(),
            "unknown `#[service]` argument, expected `scope = \"request\"`"
        );
    }
}
