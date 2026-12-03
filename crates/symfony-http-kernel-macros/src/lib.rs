//! The #[listener] attribute (US-2.4, DEV-SFR-9).

use proc_macro::TokenStream;
use quote::{quote, quote_spanned};
use syn::parse::Parser;
use syn::spanned::Spanned;
use syn::{Error, FnArg, ItemFn, LitInt, ReturnType, Type};

/// Turns `async fn name(event: &mut E)` into a unit struct `name` that
/// implements `symfony_http_kernel::Listener` for the event `E`.
///
/// `E` must implement `symfony_http_kernel::Event`, otherwise the crate does
/// not compile. `priority` is optional (default 0); higher runs first.
#[proc_macro_attribute]
pub fn listener(attr: TokenStream, item: TokenStream) -> TokenStream {
    let mut priority: Option<LitInt> = None;
    let parser = syn::meta::parser(|meta| {
        if meta.path.is_ident("priority") {
            priority = Some(meta.value()?.parse()?);
            Ok(())
        } else {
            Err(meta.error("unsupported listener argument, expected `priority = <i32>`"))
        }
    });
    let original = proc_macro2::TokenStream::from(item.clone());
    let expanded = parser
        .parse(attr)
        .and_then(|()| expand(priority, syn::parse(item)?));
    match expanded {
        Ok(expanded) => expanded.into(),
        // Keeps the function as written so that the error stands alone
        // (no unused import, no unknown name where it is called).
        Err(error) => {
            let mut output = error.into_compile_error();
            output.extend(original);
            output.into()
        }
    }
}

fn expand(priority: Option<LitInt>, function: ItemFn) -> syn::Result<proc_macro2::TokenStream> {
    let rt = runtime();
    let signature = &function.sig;
    if signature.asyncness.is_none() {
        return Err(Error::new(
            signature.fn_token.span(),
            "a listener must be an `async fn`",
        ));
    }
    if !signature.generics.params.is_empty() || signature.generics.where_clause.is_some() {
        return Err(Error::new(
            signature.generics.span(),
            "a listener cannot be generic",
        ));
    }
    if let ReturnType::Type(_, ty) = &signature.output
        && !matches!(&**ty, Type::Tuple(unit) if unit.elems.is_empty())
    {
        return Err(Error::new(ty.span(), "a listener returns nothing"));
    }
    let event = event_type(&function)?;
    let priority = match priority {
        Some(literal) => {
            literal.base10_parse::<i32>().map_err(|_| {
                Error::new(literal.span(), "a listener priority must fit in an `i32`")
            })?;
            quote!(#literal)
        }
        None => quote!(0),
    };

    let name = &signature.ident;
    let visibility = &function.vis;
    let docs = function
        .attrs
        .iter()
        .filter(|attribute| attribute.path().is_ident("doc"));
    let event_binding = quote_spanned!(event.span()=> type Event = #event;);

    // The `handle` parameter has a name no listener takes: a unit struct
    // named like it (`#[listener] async fn event(..)`) would turn it into a
    // pattern.
    Ok(quote! {
        #(#docs)*
        #[allow(non_camel_case_types)]
        #[derive(Clone, Copy, Debug, Default)]
        #visibility struct #name;

        impl #rt::Listener for #name {
            #event_binding
            const PRIORITY: i32 = #priority;

            fn handle<'a>(
                &'a self,
                __symfony_listener_event: &'a mut Self::Event,
            ) -> #rt::BoxFuture<'a> {
                #function
                ::std::boxed::Box::pin(#name(__symfony_listener_event))
            }
        }
    })
}

/// Returns `E` from the single `event: &mut E` argument.
fn event_type(function: &ItemFn) -> syn::Result<&Type> {
    let inputs = &function.sig.inputs;
    let expected =
        "a listener takes exactly one argument: `event: &mut E` where `E` implements `Event`";
    let mut arguments = inputs.iter();
    let (Some(argument), None) = (arguments.next(), arguments.next()) else {
        let span = if inputs.is_empty() {
            function.sig.ident.span()
        } else {
            inputs.span()
        };
        return Err(Error::new(span, expected));
    };
    let FnArg::Typed(typed) = argument else {
        return Err(Error::new(argument.span(), expected));
    };
    match &*typed.ty {
        Type::Reference(reference)
            if reference.mutability.is_some() && reference.lifetime.is_none() =>
        {
            Ok(&reference.elem)
        }
        other => Err(Error::new(other.span(), expected)),
    }
}

/// The path of `symfony-http-kernel` in the crate being compiled: `::symfony_http_kernel`, or
/// `::symfony::http_kernel` when it depends on the `symfony` facade instead.
fn runtime() -> proc_macro2::TokenStream {
    symfony_container_codegen::component_path("symfony-http-kernel")
        .parse()
        .expect("a crate path is a token stream")
}
