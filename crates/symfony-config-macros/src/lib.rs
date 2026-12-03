//! `#[derive(Config)]` for typed configuration structs (US-1.2, DEV-SFR-3).

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::ext::IdentExt;
use syn::{Data, DeriveInput, Fields, GenericArgument, LitStr, PathArguments, Type};

/// Implements `symfony_config::FromEnvironment` for a struct with named fields.
///
/// Each field reads the variable named after the field in upper case, or the
/// name given with `#[env("NAME")]`. `#[env(default = "value")]` supplies a
/// raw default. A field of type `Option<T>` is optional; any other field
/// without a default is required.
#[proc_macro_derive(Config, attributes(env))]
pub fn derive_config(input: TokenStream) -> TokenStream {
    let input = syn::parse_macro_input!(input as DeriveInput);
    expand(&input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

fn expand(input: &DeriveInput) -> syn::Result<TokenStream2> {
    let rt = runtime();
    let fields = match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Named(fields) => &fields.named,
            _ => {
                return Err(syn::Error::new_spanned(
                    &input.ident,
                    "#[derive(Config)] needs a struct with named fields",
                ));
            }
        },
        _ => {
            return Err(syn::Error::new_spanned(
                &input.ident,
                "#[derive(Config)] needs a struct with named fields",
            ));
        }
    };

    let mut inits = Vec::new();
    for field in fields {
        let ident = field.ident.as_ref().expect("named field");
        let mut name = LitStr::new(&ident.unraw().to_string().to_uppercase(), ident.span());
        let mut default: Option<LitStr> = None;

        for attr in field.attrs.iter().filter(|a| a.path().is_ident("env")) {
            // `#[env("NAME")]`, `#[env(default = "...")]` or both, name first.
            attr.parse_args_with(|stream: syn::parse::ParseStream| {
                if stream.peek(LitStr) {
                    name = stream.parse()?;
                    if stream.is_empty() {
                        return Ok(());
                    }
                    stream.parse::<syn::Token![,]>()?;
                }
                let key: syn::Ident = stream.parse()?;
                if key != "default" {
                    return Err(syn::Error::new_spanned(
                        key,
                        "expected `\"NAME\"` or `default = \"...\"`",
                    ));
                }
                stream.parse::<syn::Token![=]>()?;
                default = Some(stream.parse()?);
                Ok(())
            })?;
        }

        let init = match (option_inner(&field.ty), default) {
            (Some(_), Some(default)) => {
                return Err(syn::Error::new_spanned(
                    default,
                    "an `Option` field cannot have a default",
                ));
            }
            (Some(inner), None) => {
                quote! { env.optional::<#inner>(#name)? }
            }
            (None, Some(default)) => {
                let ty = &field.ty;
                quote! { env.with_default::<#ty>(#name, #default)? }
            }
            (None, None) => {
                let ty = &field.ty;
                quote! { env.required::<#ty>(#name)? }
            }
        };
        inits.push(quote! { #ident: #init });
    }

    let ident = &input.ident;
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    Ok(quote! {
        impl #impl_generics #rt::FromEnvironment for #ident #ty_generics #where_clause {
            fn from_environment(
                env: &#rt::Environment,
            ) -> ::core::result::Result<Self, #rt::ConfigError> {
                ::core::result::Result::Ok(Self { #(#inits),* })
            }
        }
    })
}

/// Returns `T` when the type is written `Option<T>`.
fn option_inner(ty: &Type) -> Option<&Type> {
    let Type::Path(path) = ty else { return None };
    let segment = path.path.segments.last()?;
    if segment.ident != "Option" {
        return None;
    }
    let PathArguments::AngleBracketed(args) = &segment.arguments else {
        return None;
    };
    match args.args.first()? {
        GenericArgument::Type(inner) => Some(inner),
        _ => None,
    }
}

/// The path of `symfony-config` in the crate being compiled: `::symfony_config`, or
/// `::symfony::config` when it depends on the `symfony` facade instead.
fn runtime() -> proc_macro2::TokenStream {
    symfony_container_codegen::component_path("symfony-config")
        .parse()
        .expect("a crate path is a token stream")
}
