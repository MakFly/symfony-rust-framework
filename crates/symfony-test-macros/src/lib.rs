//! The #[symfony::test] attribute (US-10.1, DEV-SFR-57).
//!
//! Use it as `#[symfony::test]` through the `symfony` facade, or as
//! `#[symfony_test::test]`. The generated code refers to `::symfony_test`,
//! or `::symfony::test` in a crate that depends on the facade instead,
//! unless `crate = path` names another one.

use proc_macro::TokenStream;
use quote::quote;
use syn::{FnArg, ItemFn, Path};

/// Turns `async fn name(client: Client)` into a `#[test]` that builds a fresh
/// application from `app = <factory path>` and passes a `Client` driving it.
///
/// ```ignore
/// #[symfony_test::test(app = crate::app)]
/// async fn home_page_works(client: symfony_test::Client) {
///     client.request(Method::GET, "/").await.assert_response_is_successful();
/// }
/// ```
///
/// The factory is a plain `fn() -> S` where `S` is an axum `Router` or any
/// tower service accepted by `Client::new`. It is called once per test, inside
/// that test's own Tokio runtime, so no state is shared between tests.
///
/// `crate = path` names the path the generated code uses to reach this
/// crate's runtime (`Client` and `__private`). It defaults to
/// `::symfony_test`, or to `::symfony::test` in a crate that depends on the
/// `symfony` facade and not on `symfony-test`.
#[proc_macro_attribute]
pub fn test(args: TokenStream, item: TokenStream) -> TokenStream {
    let mut app: Option<Path> = None;
    let mut krate: Option<Path> = None;
    let parser = syn::meta::parser(|meta| {
        let slot = if meta.path.is_ident("app") {
            &mut app
        } else if meta.path.is_ident("crate") {
            &mut krate
        } else {
            return Err(meta
                .error("unknown argument, expected `app = path::to::factory` or `crate = path`"));
        };
        if slot.is_some() {
            return Err(meta.error("duplicate argument"));
        }
        *slot = Some(meta.value()?.parse()?);
        Ok(())
    });
    syn::parse_macro_input!(args with parser);
    let function = syn::parse_macro_input!(item as ItemFn);
    let krate = match krate {
        Some(krate) => krate,
        None => match syn::parse_str(&symfony_container_codegen::component_path("symfony-test")) {
            Ok(krate) => krate,
            Err(error) => return error.into_compile_error().into(),
        },
    };
    expand(app, krate, function)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

fn expand(
    app: Option<Path>,
    krate: Path,
    function: ItemFn,
) -> syn::Result<proc_macro2::TokenStream> {
    let sig = &function.sig;
    let Some(app) = app else {
        return Err(syn::Error::new(
            sig.ident.span(),
            "#[symfony_test::test] needs `app = path::to::factory`",
        ));
    };
    if sig.asyncness.is_none() {
        return Err(syn::Error::new(
            sig.fn_token.span,
            "#[symfony_test::test] functions must be `async fn`",
        ));
    }
    let mut inputs = sig.inputs.iter();
    let (Some(FnArg::Typed(param)), None) = (inputs.next(), inputs.next()) else {
        return Err(syn::Error::new(
            sig.ident.span(),
            "#[symfony_test::test] functions take exactly one argument: `client: Client`",
        ));
    };
    let pat = &param.pat;
    let ty = &param.ty;
    let attrs = &function.attrs;
    let vis = &function.vis;
    let ident = &sig.ident;
    let output = &sig.output;
    let block = &function.block;
    Ok(quote! {
        #(#attrs)*
        #[::core::prelude::v1::test]
        #vis fn #ident() #output {
            #krate::__private::block_on(async move {
                let #pat: #ty = #krate::Client::new(#app());
                #block
            })
        }
    })
}
