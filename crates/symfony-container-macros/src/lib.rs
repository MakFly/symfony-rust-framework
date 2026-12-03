//! The #[service], #[as_alias], #[tag], #[autoconfigure_tag], #[decorates] and #[parameters] attributes (US-3.1 to US-3.5, DEV-SFR-13 to DEV-SFR-17).
//!
//! The macro checks the declaration and writes the constructor. Discovery
//! and wiring happen in the application's build script
//! (`symfony-container-codegen`), which applies the same declaration rules.

use proc_macro::TokenStream;
use quote::{quote, quote_spanned};
use symfony_container_codegen::FieldKind;
use syn::spanned::Spanned;
use syn::{ItemImpl, ItemStruct, ItemTrait, parse_macro_input};

/// Declares a service: `#[service]` (shared, one instance per container) or
/// `#[service(scope = "request")]` (one instance per `RequestScope`).
///
/// Every field must be `Arc<T>` where `T` is another service, or
/// `Arc<dyn Trait>` for the implementation chosen with [`macro@as_alias`],
/// or `Tagged<dyn Trait>` for every service tagged with [`macro@tag`];
/// the container injects it. A field whose type is not a service fails to
/// compile on that field, naming the type and the service that asks for it.
///
/// A field marked `#[autowire(env = "NAME")]` receives an environment
/// variable converted to its type; `#[autowire(param = "name")]` receives
/// the field `name` of a [`macro@parameters`] struct;
/// `#[autowire(channel = "name")]` receives the logger of a log channel
/// (Symfony's `#[WithMonologChannel]`), which `channels!` must declare. A
/// field marked `#[autowire(default)]` is the service's own state, built
/// with `Default::default()`: a lock or a cache, no dependency.
#[proc_macro_attribute]
pub fn service(args: TokenStream, item: TokenStream) -> TokenStream {
    let input = parse_macro_input!(item as ItemStruct);
    let result = expand(args.into(), &input);
    // `#[autowire]` is read here and is no attribute of its own.
    let mut output = input;
    for field in &mut output.fields {
        field.attrs.retain(|attr| !attr.path().is_ident("autowire"));
    }
    match result {
        Ok(tokens) => quote!(#output #tokens).into(),
        // Keep the struct so the only diagnostic is the one about the declaration.
        Err(error) => {
            let error = error.to_compile_error();
            quote!(#output #error).into()
        }
    }
}

fn expand(
    args: proc_macro2::TokenStream,
    input: &ItemStruct,
) -> syn::Result<proc_macro2::TokenStream> {
    let rt = runtime();
    symfony_container_codegen::parse_service_args(args)?;
    let dependencies = symfony_container_codegen::service_fields(input)?;
    let name = &input.ident;
    let (values, deps): (Vec<_>, Vec<_>) = dependencies
        .iter()
        .zip(&input.fields)
        .filter(|(field, _)| !matches!(field.kind, FieldKind::Default))
        .partition(|(field, _)| field.kind.is_value());
    let default_fields = dependencies
        .iter()
        .filter(|field| matches!(field.kind, FieldKind::Default))
        .map(|field| field.ident);
    let dep_fields = deps.iter().map(|(field, _)| field.ident);
    let dep_types = deps.iter().map(|(_, field)| &field.ty);
    let value_fields = values.iter().map(|(field, _)| field.ident);
    let value_types = values.iter().map(|(_, field)| &field.ty);
    let all_fields = dependencies.iter().map(|field| field.ident);
    // Spanned on the type inside `Arc<...>` so a dependency that is not a
    // service is reported on the field that asks for it. `Arc<dyn Trait>`
    // is checked by the build script, which picks the implementation.
    let requires = dependencies.iter().filter_map(|field| match &field.kind {
        FieldKind::Service(ty) => {
            Some(quote_spanned!(ty.span()=> #rt::__private::require::<#name, #ty>();))
        }
        _ => None,
    });
    Ok(quote! {
        impl #rt::Service for #name {
            type Deps = (#(#dep_types,)*);
            type Values = (#(#value_types,)*);

            fn build(deps: Self::Deps, values: Self::Values) -> Self {
                #(#requires)*
                let (#(#dep_fields,)*) = deps;
                let (#(#value_fields,)*) = values;
                #(let #default_fields = ::core::default::Default::default();)*
                Self { #(#all_fields),* }
            }
        }

        // Not `S`: a service may itself be named `S`.
        impl<__SymfonyRequester> #rt::__private::Injectable<__SymfonyRequester> for #name {}
    })
}

/// Marks the implementation a `Arc<dyn Trait>` field receives, on its
/// `impl Trait for Service` block (Symfony's `#[AsAlias]`).
///
/// Without it, a trait implemented by a single service resolves to that
/// service; a trait implemented by several services, injected somewhere,
/// fails to build and lists them.
#[proc_macro_attribute]
pub fn as_alias(args: TokenStream, item: TokenStream) -> TokenStream {
    let input = parse_macro_input!(item as ItemImpl);
    let checked = symfony_container_codegen::parse_as_alias_args(args.into())
        .and_then(|()| trait_impl(&input, "as_alias"));
    unchanged(input, checked)
}

/// Tags the service of an `impl Trait for Service` block with `Trait`
/// (Symfony's `#[AutoconfigureTag]` on one class): `#[tag]`, or
/// `#[tag(priority = 10)]`. A `Tagged<dyn Trait>` field receives every
/// service tagged `Trait`, highest priority first, then by path; the
/// priority is `0` by default.
#[proc_macro_attribute]
pub fn tag(args: TokenStream, item: TokenStream) -> TokenStream {
    let input = parse_macro_input!(item as ItemImpl);
    let checked = symfony_container_codegen::parse_tag_args(args.into())
        .and_then(|_| trait_impl(&input, "tag"));
    unchanged(input, checked)
}

/// Tags every service implementing this trait with the trait's name
/// (Symfony's `#[AutoconfigureTag]` on an interface), with priority `0`
/// unless its `impl` block sets one with [`macro@tag`].
#[proc_macro_attribute]
pub fn autoconfigure_tag(args: TokenStream, item: TokenStream) -> TokenStream {
    let input = parse_macro_input!(item as ItemTrait);
    let checked = symfony_container_codegen::parse_autoconfigure_tag_args(args.into());
    unchanged(input, checked)
}

/// Makes a service decorate `dyn Trait` (Symfony's `#[AsDecorator]`):
/// `#[decorates(dyn Trait)]` or `#[decorates(dyn Trait, priority = 10)]`
/// next to `#[service]`. Every `Arc<dyn Trait>` field and
/// `get::<dyn Trait>()` then receive the decorator, whose own
/// `Arc<dyn Trait>` field receives the service it wraps. Several decorators
/// stack: the highest priority wraps the implementation, the lowest is
/// outermost. Decorating a trait no service implements fails to build.
#[proc_macro_attribute]
pub fn decorates(args: TokenStream, item: TokenStream) -> TokenStream {
    let input = parse_macro_input!(item as ItemStruct);
    let checked = symfony_container_codegen::parse_decorates_args(args.into()).map(|_| ());
    unchanged(input, checked)
}

/// Declares parameters (Symfony's `parameters:`): each named field of the
/// struct is one, injected with `#[autowire(param = "field")]`. The
/// container fills the struct at startup through
/// `symfony_config::FromEnvironment`, usually `#[derive(Config)]` placed
/// after this attribute. A parameter that no `#[parameters]` struct
/// declares does not compile.
#[proc_macro_attribute]
pub fn parameters(args: TokenStream, item: TokenStream) -> TokenStream {
    let input = parse_macro_input!(item as ItemStruct);
    let checked = symfony_container_codegen::parse_parameters_args(args.into())
        .and_then(|()| symfony_container_codegen::parameter_names(&input).map(|_| ()));
    unchanged(input, checked)
}

/// `#[name]` only goes on `impl Trait for Type` blocks.
fn trait_impl(input: &ItemImpl, name: &str) -> syn::Result<()> {
    match &input.trait_ {
        Some(_) => Ok(()),
        None => Err(syn::Error::new_spanned(
            &input.self_ty,
            format!("`#[{name}]` goes on an `impl Trait for Service` block"),
        )),
    }
}

/// The item as written, plus the error when its attribute is invalid.
fn unchanged(input: impl quote::ToTokens, checked: syn::Result<()>) -> TokenStream {
    match checked {
        Ok(()) => quote!(#input).into(),
        Err(error) => {
            let error = error.to_compile_error();
            quote!(#input #error).into()
        }
    }
}

/// The path of `symfony-container` in the crate being compiled: `::symfony_container`, or
/// `::symfony::container` when it depends on the `symfony` facade instead.
fn runtime() -> proc_macro2::TokenStream {
    symfony_container_codegen::component_path("symfony-container")
        .parse()
        .expect("a crate path is a token stream")
}
