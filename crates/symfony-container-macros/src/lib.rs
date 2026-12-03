//! The #[service] and #[as_alias] attributes (US-3.1 and US-3.2, DEV-SFR-13 and DEV-SFR-14).
//!
//! The macro checks the declaration and writes the constructor. Discovery
//! and wiring happen in the application's build script
//! (`symfony-container-codegen`), which applies the same declaration rules.

use proc_macro::TokenStream;
use quote::{quote, quote_spanned};
use symfony_container_codegen::FieldKind;
use syn::spanned::Spanned;
use syn::{ItemImpl, ItemStruct, parse_macro_input};

/// Declares a service: `#[service]` (shared, one instance per container) or
/// `#[service(scope = "request")]` (one instance per `RequestScope`).
///
/// Every field must be `Arc<T>` where `T` is another service, or
/// `Arc<dyn Trait>` for the implementation chosen with [`macro@as_alias`];
/// the container injects it. A field whose type is not a service fails to
/// compile on that field, naming the type and the service that asks for it.
#[proc_macro_attribute]
pub fn service(args: TokenStream, item: TokenStream) -> TokenStream {
    let input = parse_macro_input!(item as ItemStruct);
    match expand(args.into(), &input) {
        Ok(tokens) => tokens.into(),
        // Keep the struct so the only diagnostic is the one about the declaration.
        Err(error) => {
            let error = error.to_compile_error();
            quote!(#input #error).into()
        }
    }
}

fn expand(
    args: proc_macro2::TokenStream,
    input: &ItemStruct,
) -> syn::Result<proc_macro2::TokenStream> {
    symfony_container_codegen::parse_service_args(args)?;
    let dependencies = symfony_container_codegen::service_fields(input)?;
    let name = &input.ident;
    let fields: Vec<_> = dependencies.iter().map(|field| field.ident).collect();
    let field_types = input.fields.iter().map(|field| &field.ty);
    // Spanned on the type inside `Arc<...>` so a dependency that is not a
    // service is reported on the field that asks for it. `Arc<dyn Trait>`
    // is checked by the build script, which picks the implementation.
    let requires = dependencies.iter().filter_map(|field| match field.kind {
        FieldKind::Service(ty) => Some(
            quote_spanned!(ty.span()=> ::symfony_container::__private::require::<#name, #ty>();),
        ),
        FieldKind::Trait(_) => None,
    });
    Ok(quote! {
        #input

        impl ::symfony_container::Service for #name {
            type Deps = (#(#field_types,)*);

            fn build(deps: Self::Deps) -> Self {
                #(#requires)*
                let (#(#fields,)*) = deps;
                Self { #(#fields),* }
            }
        }

        // Not `S`: a service may itself be named `S`.
        impl<__SymfonyRequester> ::symfony_container::__private::Injectable<__SymfonyRequester> for #name {}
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
    let checked = symfony_container_codegen::parse_as_alias_args(args.into()).and_then(|()| {
        match &input.trait_ {
            Some(_) => Ok(()),
            None => Err(syn::Error::new_spanned(
                &input.self_ty,
                "`#[as_alias]` goes on an `impl Trait for Service` block",
            )),
        }
    });
    match checked {
        Ok(()) => quote!(#input).into(),
        Err(error) => {
            let error = error.to_compile_error();
            quote!(#input #error).into()
        }
    }
}
