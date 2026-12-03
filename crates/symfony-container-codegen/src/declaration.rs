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
#[derive(Clone, Copy)]
pub enum FieldKind<'a> {
    /// `Arc<T>`: the service `T`.
    Service(&'a TypePath),
    /// `Arc<dyn Trait>`: the implementation chosen for `Trait`.
    Trait(&'a Path),
    /// `Tagged<dyn Trait>`: every service tagged `Trait`.
    Tagged(&'a Path),
}

/// One field of a `#[service]` struct.
#[derive(Clone, Copy)]
pub struct ServiceField<'a> {
    pub ident: &'a Ident,
    pub kind: FieldKind<'a>,
}

/// The fields of a `#[service]` struct and what each one receives.
///
/// A service has named fields only, no generic parameters, and every field
/// is `Arc<T>` where `T` is a service, `Arc<dyn Trait>` or `Tagged<dyn Trait>`.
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
            let kind = field_kind(&field.ty).ok_or_else(|| {
                syn::Error::new_spanned(
                    &field.ty,
                    format!(
                        "fields of `{name}` must be `Arc<T>` where `T` is a service, `Arc<dyn Trait>` or `Tagged<dyn Trait>`"
                    ),
                )
            })?;
            Ok(ServiceField { ident, kind })
        })
        .collect()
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
                    .map(|field| match field.kind {
                        FieldKind::Service(ty) => path_name(&ty.path),
                        FieldKind::Trait(path) => format!("dyn {}", path_name(path)),
                        FieldKind::Tagged(path) => format!("tagged {}", path_name(path)),
                    })
                    .collect()
            })
            .map_err(|error| error.to_string())
    }

    #[test]
    fn named_arc_fields_are_dependencies() {
        assert_eq!(
            dependencies(
                "struct A { b: Arc<crate::b::B>, c: std::sync::Arc<C>, d: Arc<dyn mail::Mailer>, e: Tagged<dyn Exporter> }"
            )
            .unwrap(),
            ["B", "C", "dyn Mailer", "tagged Exporter"]
        );
        assert_eq!(dependencies("struct A;").unwrap(), Vec::<String>::new());
    }

    #[test]
    fn invalid_declarations_are_rejected() {
        assert_eq!(
            dependencies("struct A(Arc<B>);").unwrap_err(),
            "`A` must have named fields"
        );
        assert_eq!(
            dependencies("struct A { b: B }").unwrap_err(),
            "fields of `A` must be `Arc<T>` where `T` is a service, `Arc<dyn Trait>` or `Tagged<dyn Trait>`"
        );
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
