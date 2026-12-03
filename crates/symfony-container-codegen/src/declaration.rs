//! Rules of a `#[service]` declaration, shared by the attribute macro and
//! the build-script scanner so both accept and reject the same structs.

use proc_macro2::TokenStream;
use syn::{Fields, GenericArgument, Ident, ItemStruct, PathArguments, Type};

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

/// Each field of a `#[service]` struct with the `T` of its `Arc<T>` type.
///
/// A service has named fields only, no generic parameters, and every field
/// is an `Arc` of the service it depends on.
pub fn service_dependencies(item: &ItemStruct) -> syn::Result<Vec<(&Ident, &Type)>> {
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
            let inner = arc_inner(&field.ty).ok_or_else(|| {
                syn::Error::new_spanned(
                    &field.ty,
                    format!("fields of `{name}` must be `Arc<T>` where `T` is a service"),
                )
            })?;
            Ok((ident, inner))
        })
        .collect()
}

/// `T` for a type written `Arc<T>` (any path ending in `Arc`).
fn arc_inner(ty: &Type) -> Option<&Type> {
    let Type::Path(path) = ty else {
        return None;
    };
    let last = path.path.segments.last()?;
    if last.ident != "Arc" {
        return None;
    }
    let PathArguments::AngleBracketed(args) = &last.arguments else {
        return None;
    };
    match args.args.first()? {
        GenericArgument::Type(inner @ Type::Path(_)) if args.args.len() == 1 => Some(inner),
        _ => None,
    }
}

/// The last path segment of a dependency type: `Logger` for `crate::log::Logger`.
pub(crate) fn type_name(ty: &Type) -> String {
    match ty {
        Type::Path(path) => path
            .path
            .segments
            .last()
            .map(|segment| segment.ident.to_string())
            .unwrap_or_default(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dependencies(source: &str) -> Result<Vec<String>, String> {
        let item: ItemStruct = syn::parse_str(source).unwrap();
        service_dependencies(&item)
            .map(|deps| deps.iter().map(|(_, ty)| type_name(ty)).collect())
            .map_err(|error| error.to_string())
    }

    #[test]
    fn named_arc_fields_are_dependencies() {
        assert_eq!(
            dependencies("struct A { b: Arc<crate::b::B>, c: std::sync::Arc<C> }").unwrap(),
            ["B", "C"]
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
            "fields of `A` must be `Arc<T>` where `T` is a service"
        );
        assert_eq!(
            dependencies("struct A<T> { b: Arc<T> }").unwrap_err(),
            "`A` cannot have generic parameters, the container builds one concrete type per service"
        );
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
