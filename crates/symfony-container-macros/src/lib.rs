//! The #[service] attribute (US-3.1, DEV-SFR-13).
//!
//! The macro checks the declaration and writes the constructor. Discovery
//! and wiring happen in the application's build script
//! (`symfony-container-codegen`), which applies the same declaration rules.

use proc_macro::TokenStream;
use quote::{quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{ItemStruct, parse_macro_input};

/// Declares a service: `#[service]` (shared, one instance per container) or
/// `#[service(scope = "request")]` (one instance per `RequestScope`).
///
/// Every field must be `Arc<T>` where `T` is another service; the container
/// injects it. A field whose type is not a service fails to compile on that
/// field, naming the type and the service that asks for it.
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
    let dependencies = symfony_container_codegen::service_dependencies(input)?;
    let name = &input.ident;
    let fields: Vec<_> = dependencies.iter().map(|(field, _)| field).collect();
    let field_types = input.fields.iter().map(|field| &field.ty);
    // Spanned on the type inside `Arc<...>` so a dependency that is not a
    // service is reported on the field that asks for it.
    let requires = dependencies.iter().map(|(_, ty)| {
        quote_spanned!(ty.span()=> ::symfony_container::__private::require::<#name, #ty>();)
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
