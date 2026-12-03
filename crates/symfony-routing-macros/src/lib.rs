//! The #[route] attribute (US-2.1, DEV-SFR-6) and URL generation from the
//! handler (US-2.2, DEV-SFR-7).
//!
//! `#[route(GET, r"/posts/{id<\d+>}", name = "post_show")]` keeps the axum
//! handler as written and adds a braced struct of the same name (structs with
//! braces live in the type namespace only, so both coexist) implementing
//! `symfony_routing::Route`. `#[route_prefix("/blog")]` on an inline module
//! prefixes every route declared in it. The path is parsed and its
//! requirements compiled here, so a malformed route does not compile.
//!
//! `#[route]` also puts a macro of the handler's name in the macro namespace
//! (the third namespace, next to the function and the struct): `path!` and
//! `url!` call it, and it forwards the route's placeholders to
//! `__generate_path`, which rejects a missing or unknown parameter.

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::{quote, quote_spanned};
use syn::ext::IdentExt;
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{Ident, Item, ItemFn, ItemMod, LitStr, Token, bracketed, parse_macro_input};

const METHODS: [&str; 9] = [
    "GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS", "TRACE", "CONNECT",
];

/// Internal argument added by `#[route_prefix]` to the routes it contains.
const PREFIX_ARG: &str = "__prefix";

struct RouteArgs {
    methods: Vec<Ident>,
    path: LitStr,
    name: Option<LitStr>,
    prefix: Option<LitStr>,
}

impl Parse for RouteArgs {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let methods = if input.peek(syn::token::Bracket) {
            let content;
            bracketed!(content in input);
            Punctuated::<Ident, Token![,]>::parse_terminated(&content)?
                .into_iter()
                .collect()
        } else {
            vec![input.parse::<Ident>()?]
        };
        if methods.is_empty() {
            return Err(input.error("expected at least one HTTP method, as in `[GET, POST]`"));
        }
        for method in &methods {
            if !METHODS.contains(&method.to_string().as_str()) {
                return Err(syn::Error::new(
                    method.span(),
                    format!(
                        "unknown HTTP method `{method}`, expected one of {}",
                        METHODS.join(", ")
                    ),
                ));
            }
        }
        input.parse::<Token![,]>()?;
        let path: LitStr = input.parse()?;
        let mut name = None;
        let mut prefix = None;
        while !input.is_empty() {
            input.parse::<Token![,]>()?;
            if input.is_empty() {
                break;
            }
            let key: Ident = input.parse()?;
            input.parse::<Token![=]>()?;
            let value: LitStr = input.parse()?;
            let slot = match key.to_string().as_str() {
                "name" => &mut name,
                PREFIX_ARG => &mut prefix,
                _ => {
                    return Err(syn::Error::new(
                        key.span(),
                        "unknown argument, expected `name`",
                    ));
                }
            };
            if slot.replace(value).is_some() {
                return Err(syn::Error::new(
                    key.span(),
                    format!("duplicate argument `{key}`"),
                ));
            }
        }
        Ok(RouteArgs {
            methods,
            path,
            name,
            prefix,
        })
    }
}

/// One path segment: static text or a placeholder filling the whole segment.
enum Segment {
    Static(String),
    Param {
        name: String,
        requirement: Option<String>,
        default: Option<String>,
    },
}

/// Joins a module prefix and a route path: `/blog` + `/posts` = `/blog/posts`.
fn join_prefix(prefix: &str, path: &str) -> String {
    format!("{}{path}", prefix.trim_end_matches('/'))
}

/// Parses `/posts/{id<\d+>}/{page<\d+>?1}`. A requirement ends at the first
/// `>` followed by `}` or `?`; a default runs up to the closing `}`.
fn parse_path(path: &str) -> Result<Vec<Segment>, String> {
    let rest = path
        .strip_prefix('/')
        .ok_or_else(|| format!("route path `{path}` must start with `/`"))?;
    let mut segments = Vec::new();
    let mut current = String::new();
    let mut param: Option<Segment> = None;
    let mut chars = rest.char_indices().peekable();
    let finish = |current: &mut String,
                  param: &mut Option<Segment>,
                  segments: &mut Vec<Segment>| {
        match param.take() {
            Some(p) if current.is_empty() => segments.push(p),
            Some(_) => return Err("a placeholder must fill a whole path segment".to_string()),
            None if current.starts_with([':', '*']) => {
                return Err(format!(
                    "path segment `{current}` cannot start with `:` or `*`: write placeholders as `{{name}}`"
                ));
            }
            None => segments.push(Segment::Static(std::mem::take(current))),
        }
        current.clear();
        Ok(())
    };
    if rest.is_empty() {
        return Ok(segments);
    }
    while let Some((start, c)) = chars.next() {
        match c {
            '/' => finish(&mut current, &mut param, &mut segments)?,
            '{' => {
                if !current.is_empty() || param.is_some() {
                    return Err("a placeholder must fill a whole path segment".to_string());
                }
                let inner = &rest[start + 1..];
                let name_len = inner
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .unwrap_or(inner.len());
                let name = &inner[..name_len];
                if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit()) {
                    return Err(format!("invalid placeholder name in `{path}`"));
                }
                let mut tail = &inner[name_len..];
                let mut requirement = None;
                if let Some(req) = tail.strip_prefix('<') {
                    let end = req
                        .match_indices('>')
                        .map(|(i, _)| i)
                        .find(|&i| matches!(req[i + 1..].chars().next(), Some('}' | '?')))
                        .ok_or_else(|| format!("unclosed requirement in placeholder `{name}`"))?;
                    let regex = &req[..end];
                    regex::Regex::new(&format!("^(?:{regex})$"))
                        .map_err(|e| format!("invalid requirement for `{name}`: {e}"))?;
                    requirement = Some(regex.to_string());
                    tail = &req[end + 1..];
                }
                let mut default = None;
                if let Some(value) = tail.strip_prefix('?') {
                    let end = value
                        .find('}')
                        .ok_or_else(|| format!("unclosed placeholder `{name}`"))?;
                    if end == 0 {
                        return Err(format!(
                            "optional placeholder `{name}` needs a default value, as in `{{{name}?1}}`"
                        ));
                    }
                    if value[..end].contains('/') {
                        return Err(format!("default value of `{name}` must not contain `/`"));
                    }
                    default = Some(value[..end].to_string());
                    tail = &value[end..];
                }
                if !tail.starts_with('}') {
                    return Err(format!("unclosed placeholder `{name}`"));
                }
                let consumed = inner.len() - tail.len() + 1;
                while chars.peek().is_some_and(|&(i, _)| i <= start + consumed) {
                    chars.next();
                }
                param = Some(Segment::Param {
                    name: name.to_string(),
                    requirement,
                    default,
                });
            }
            '}' => return Err(format!("unexpected `}}` in route path `{path}`")),
            _ if param.is_some() => {
                return Err("a placeholder must fill a whole path segment".to_string());
            }
            c => current.push(c),
        }
    }
    finish(&mut current, &mut param, &mut segments)?;

    let mut names = Vec::new();
    let mut optional_seen = false;
    for segment in &segments {
        match segment {
            Segment::Param { name, default, .. } => {
                if names.contains(name) {
                    return Err(format!("placeholder `{name}` appears twice in `{path}`"));
                }
                names.push(name.clone());
                if default.is_none() && optional_seen {
                    return Err(format!(
                        "placeholder `{name}` follows an optional one: only trailing placeholders can have a default"
                    ));
                }
                optional_seen |= default.is_some();
            }
            Segment::Static(_) if optional_seen => {
                return Err("only trailing placeholders can have a default".to_string());
            }
            Segment::Static(_) => {}
        }
    }
    Ok(segments)
}

/// Declares an axum handler as a named route.
///
/// `#[route(GET, r"/posts/{id<\d+>}", name = "post_show")]` or
/// `#[route([GET, POST], r"/blog/{page<\d+>?1}", name = "blog_index")]`.
/// Register it with `symfony_routing::routes![...]`.
#[proc_macro_attribute]
pub fn route(attr: TokenStream, item: TokenStream) -> TokenStream {
    let args = parse_macro_input!(attr as RouteArgs);
    let func = parse_macro_input!(item as ItemFn);
    expand_route(args, func)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

fn expand_route(args: RouteArgs, func: ItemFn) -> syn::Result<TokenStream2> {
    let rt = runtime();
    let name = args.name.ok_or_else(|| {
        syn::Error::new(
            Span::call_site(),
            "missing route name, as in `name = \"post_show\"`",
        )
    })?;
    if !args.path.value().starts_with('/') {
        return Err(syn::Error::new(
            args.path.span(),
            format!("route path `{}` must start with `/`", args.path.value()),
        ));
    }
    let full_path = match &args.prefix {
        Some(prefix) => join_prefix(&prefix.value(), &args.path.value()),
        None => args.path.value(),
    };
    let parsed = parse_path(&full_path).map_err(|e| syn::Error::new(args.path.span(), e))?;
    let segments = parsed.iter().map(|segment| match segment {
        Segment::Static(text) => quote!(#rt::Segment::Static(#text)),
        Segment::Param {
            name,
            requirement,
            default,
        } => {
            let requirement = option_tokens(requirement);
            let default = option_tokens(default);
            quote!(#rt::Segment::Param {
                name: #name,
                requirement: #requirement,
                default: #default,
            })
        }
    });
    let methods = args.methods.iter().map(Ident::to_string);
    let ident = &func.sig.ident;
    let vis = &func.vis;
    let fn_name = ident.to_string();
    let duplicate_error = format!("route name `{}` is declared more than once", name.value());
    let placeholder_conflict_error = format!(
        "route `{}` names a placeholder differently from an earlier route on the same path: \
         axum needs the same placeholder name at the same position",
        name.value()
    );
    // One exported macro per route name: `#[macro_export]` puts it at the
    // crate root, so two routes of the same name anywhere in the crate fail
    // with "defined multiple times", even when listed in different tables.
    // Spanned on the name literal, so rustc points at both `name = "..."`.
    let marker = Ident::new(&name_marker(&name.value()), name.span());
    let marker = quote_spanned! {name.span()=>
        #[doc(hidden)]
        #[macro_export]
        macro_rules! #marker {
            () => {};
        }
    };
    let generator = url_generator(&func, &name, &parsed);
    Ok(quote! {
        #func

        #[doc(hidden)]
        #[allow(non_camel_case_types, dead_code)]
        #vis struct #ident {}

        #marker

        #generator

        impl #rt::Route for #ident {
            const INFO: #rt::RouteInfo = #rt::RouteInfo {
                name: #name,
                methods: &[#(#methods),*],
                path: #full_path,
                handler: ::core::concat!(::core::module_path!(), "::", #fn_name),
                segments: &[#(#segments),*],
                duplicate_error: #duplicate_error,
                placeholder_conflict_error: #placeholder_conflict_error,
            };
        }
    })
}

/// An identifier per route name, readable in rustc's "defined multiple
/// times" error and injective. A name made of identifier bytes is kept as is
/// after `route_name_used_twice__`; any other name goes after
/// `route_name_used_twice_x_` with `_` written `__` and every other non
/// alphanumeric byte written `_xHH`. The two prefixes differ, and inside the
/// second form `_` is always followed by `_` or `x`, so it decodes one way.
fn name_marker(name: &str) -> String {
    if name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return format!("route_name_used_twice__{name}");
    }
    let mut marker = String::from("route_name_used_twice_x_");
    for byte in name.bytes() {
        match byte {
            b'_' => marker.push_str("__"),
            b if b.is_ascii_alphanumeric() => marker.push(b as char),
            b => marker.push_str(&format!("_x{b:02x}")),
        }
    }
    marker
}

fn option_tokens(value: &Option<String>) -> TokenStream2 {
    match value {
        Some(value) => quote!(::core::option::Option::Some(#value)),
        None => quote!(::core::option::Option::None),
    }
}

/// Prefixes every `#[route]` of an inline module, like `#[Route]` on a
/// Symfony controller class: `#[route_prefix("/blog")] mod blog { ... }`.
/// Nested prefixed modules add their own prefix after this one.
#[proc_macro_attribute]
pub fn route_prefix(attr: TokenStream, item: TokenStream) -> TokenStream {
    let prefix = parse_macro_input!(attr as LitStr);
    let mut module = parse_macro_input!(item as ItemMod);
    if !prefix.value().starts_with('/') {
        return syn::Error::new(prefix.span(), "route prefix must start with `/`")
            .into_compile_error()
            .into();
    }
    let Some((_, items)) = &mut module.content else {
        return syn::Error::new(
            module.ident.span(),
            "#[route_prefix] needs an inline module: `mod blog { ... }`",
        )
        .into_compile_error()
        .into();
    };
    apply_prefix(items, &prefix.value(), &mut vec!["route".to_string()]);
    quote!(#module).into()
}

/// `#[name]` alone, `#[symfony_routing::name]`, or `#[symfony::routing::name]`
/// through the `symfony` facade, for the macro's own names. Other paths
/// ending in `name` (`#[tokio::main]`) belong to other crates.
fn is_named(attr: &syn::Attribute, name: &str) -> bool {
    let segments: Vec<String> = attr
        .path()
        .segments
        .iter()
        .map(|segment| segment.ident.to_string())
        .collect();
    let segments: Vec<&str> = segments.iter().map(String::as_str).collect();
    match segments.as_slice() {
        [last] | ["symfony_routing", last] | ["symfony", "routing", last] => *last == name,
        _ => false,
    }
}

/// Collects the names `route` is imported under: `use symfony_routing::route as get;`.
fn route_aliases(tree: &syn::UseTree, names: &mut Vec<String>) {
    match tree {
        syn::UseTree::Path(path) => route_aliases(&path.tree, names),
        syn::UseTree::Rename(rename) if rename.ident == "route" => {
            names.push(rename.rename.to_string());
        }
        syn::UseTree::Group(group) => {
            for tree in &group.items {
                route_aliases(tree, names);
            }
        }
        _ => {}
    }
}

/// `names` holds the names `#[route]` is known under in this module.
fn apply_prefix(items: &mut [Item], prefix: &str, names: &mut Vec<String>) {
    for item in items.iter() {
        if let Item::Use(item_use) = item {
            route_aliases(&item_use.tree, names);
        }
    }
    for item in items {
        match item {
            Item::Fn(func) => {
                let routes = func
                    .attrs
                    .iter_mut()
                    .filter(|a| names.iter().any(|n| is_named(a, n)));
                for attr in routes {
                    if let syn::Meta::List(list) = &mut attr.meta {
                        let key = Ident::new(PREFIX_ARG, Span::call_site());
                        let tokens = &list.tokens;
                        let trailing_comma = matches!(
                            tokens.clone().into_iter().last(),
                            Some(proc_macro2::TokenTree::Punct(p)) if p.as_char() == ','
                        );
                        list.tokens = if trailing_comma {
                            quote!(#tokens #key = #prefix)
                        } else {
                            quote!(#tokens, #key = #prefix)
                        };
                    }
                }
            }
            Item::Mod(module) => {
                let nested = module
                    .attrs
                    .iter_mut()
                    .find(|a| is_named(a, "route_prefix"));
                match nested {
                    Some(attr) => {
                        if let Ok(inner) = attr.parse_args::<LitStr>() {
                            let combined = join_prefix(prefix, &inner.value());
                            if let syn::Meta::List(list) = &mut attr.meta {
                                list.tokens = quote!(#combined);
                            }
                        }
                    }
                    None => {
                        if let Some((_, items)) = &mut module.content {
                            apply_prefix(items, prefix, &mut names.clone());
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

/// The Rust type of each placeholder, in path order, read from the handler's
/// `Path<T>` extractor: `Path<T>` for a single placeholder, `Path<(A, B)>`
/// for several. `None` when the handler does not show it (no `Path`
/// argument, a struct, a tuple of another length).
fn placeholder_types(func: &ItemFn, count: usize) -> Option<Vec<syn::Type>> {
    func.sig.inputs.iter().find_map(|input| {
        let syn::FnArg::Typed(arg) = input else {
            return None;
        };
        let syn::Type::Path(ty) = &*arg.ty else {
            return None;
        };
        let last = ty.path.segments.last()?;
        if last.ident != "Path" {
            return None;
        }
        let syn::PathArguments::AngleBracketed(generics) = &last.arguments else {
            return None;
        };
        let mut generics = generics.args.iter();
        let (Some(syn::GenericArgument::Type(inner)), None) = (generics.next(), generics.next())
        else {
            return None;
        };
        match inner {
            syn::Type::Tuple(tuple) if tuple.elems.len() == count => {
                Some(tuple.elems.iter().cloned().collect())
            }
            syn::Type::Tuple(_) => None,
            single if count == 1 => Some(vec![single.clone()]),
            _ => None,
        }
    })
}

/// How the generator receives a placeholder value: `&T` for the handler's
/// type (`&str` for `String`, so `&String` and `&str` both coerce), any
/// `Display` value when the handler does not show the type.
fn argument_type(ty: Option<&syn::Type>) -> TokenStream2 {
    match ty {
        Some(syn::Type::Path(path))
            if path.qself.is_none()
                && path.path.segments.last().is_some_and(|s| {
                    s.ident == "String" && matches!(s.arguments, syn::PathArguments::None)
                }) =>
        {
            quote!(&'a str)
        }
        Some(ty) => quote!(&'a #ty),
        None => quote!(&'a dyn ::core::fmt::Display),
    }
}

/// Generates what `path!` and `url!` expand to for this route: a hidden
/// method `__symfony_params` on the companion struct, taking one argument
/// per placeholder (an `Option` for those with a default) and returning them
/// as is, so a value of the wrong type does not compile; and a macro of the
/// handler's name in the macro namespace that checks the named arguments
/// and calls it. `path!(blog::show, id = 1)` becomes `blog::show!(..)`. The
/// values are rendered at the call site, so `T: Display` is only required
/// where a path is generated, never by the handler itself.
fn url_generator(func: &ItemFn, name: &LitStr, segments: &[Segment]) -> TokenStream2 {
    let rt = runtime();
    let params: Vec<(&str, bool)> = segments
        .iter()
        .filter_map(|segment| match segment {
            Segment::Param { name, default, .. } => Some((name.as_str(), default.is_some())),
            Segment::Static(_) => None,
        })
        .collect();
    let types = placeholder_types(func, params.len());
    let args: Vec<Ident> = (0..params.len())
        .map(|i| Ident::new(&format!("p{i}"), Span::call_site()))
        .collect();
    let arg_types = params.iter().enumerate().map(|(i, (_, optional))| {
        let ty = argument_type(types.as_ref().map(|types| &types[i]));
        if *optional {
            quote!(::core::option::Option<#ty>)
        } else {
            ty
        }
    });
    let arg_types: Vec<TokenStream2> = arg_types.collect();
    let arg_types2 = &arg_types;
    let spec = params.iter().map(|(name, optional)| {
        let name = Ident::new(name, Span::call_site());
        if *optional {
            quote!(?#name)
        } else {
            quote!(#name)
        }
    });

    let ident = &func.sig.ident;
    let vis = &func.vis;
    // A `macro_rules!` cannot be re-exported beyond its crate.
    let macro_vis = match vis {
        syn::Visibility::Public(_) => quote!(pub(crate)),
        other => quote!(#other),
    };
    let macro_name = Ident::new(
        &format!("__symfony_route_{}", ident.unraw()),
        Span::call_site(),
    );
    quote! {
        impl #ident {
            #[doc(hidden)]
            #[allow(clippy::too_many_arguments, clippy::unused_unit)]
            #vis fn __symfony_params<'a>(#(#args: #arg_types),*) -> (#(#arg_types2,)*) {
                (#(#args,)*)
            }
        }

        #[doc(hidden)]
        macro_rules! #macro_name {
            ([$($route:tt)*] $($args:tt)*) => {
                #rt::__generate_path!(#name [#(#spec)*] [$($route)*] $($args)*)
            };
        }

        #[doc(hidden)]
        #[allow(unused_imports)]
        #macro_vis use #macro_name as #ident;
    }
}

/// `name = value` in a `path!` or `url!` call.
struct PathArg {
    /// Without `r#`: `r#type = ..` names the placeholder `{type}`.
    name: Ident,
    value: syn::Expr,
}

impl Parse for PathArg {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let name: Ident = input.parse()?;
        input.parse::<Token![=]>()?;
        Ok(PathArg {
            name: name.unraw(),
            value: input.parse()?,
        })
    }
}

/// What a route's own macro forwards: its name, its placeholders (`?` marks
/// one with a default), the handler path as written by the caller, and the
/// caller's arguments.
struct GenerateInput {
    name: LitStr,
    params: Vec<(Ident, bool)>,
    route: TokenStream2,
    args: Punctuated<PathArg, Token![,]>,
}

impl Parse for GenerateInput {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let name = input.parse()?;
        let spec;
        bracketed!(spec in input);
        let mut params = Vec::new();
        while !spec.is_empty() {
            let optional = spec.parse::<Option<Token![?]>>()?.is_some();
            params.push((Ident::parse_any(&spec)?, optional));
        }
        let route;
        bracketed!(route in input);
        Ok(GenerateInput {
            name,
            params,
            route: route.parse()?,
            args: Punctuated::parse_terminated(input)?,
        })
    }
}

/// Expansion of a route's own macro, called by `path!` and `url!`: checks
/// the named arguments against the route's placeholders and calls the
/// route's generator with them in path order. Not public API.
#[doc(hidden)]
#[proc_macro]
pub fn __generate_path(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as GenerateInput);
    expand_generate_path(input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

fn expand_generate_path(input: GenerateInput) -> syn::Result<TokenStream2> {
    let rt = runtime();
    let route_name = input.name.value();
    let expected = || {
        input
            .params
            .iter()
            .map(|(name, _)| format!("`{name}`"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut errors: Option<syn::Error> = None;
    let mut push = |error: syn::Error| match &mut errors {
        Some(errors) => errors.combine(error),
        None => errors = Some(error),
    };
    let mut values: Vec<Option<&syn::Expr>> = vec![None; input.params.len()];
    for arg in &input.args {
        match input.params.iter().position(|(name, _)| arg.name == *name) {
            Some(i) if values[i].is_some() => push(syn::Error::new(
                arg.name.span(),
                format!("parameter `{}` is given twice", arg.name),
            )),
            Some(i) => values[i] = Some(&arg.value),
            None if input.params.is_empty() => push(syn::Error::new(
                arg.name.span(),
                format!(
                    "unknown parameter `{}`: route `{route_name}` has no parameters",
                    arg.name
                ),
            )),
            None => push(syn::Error::new(
                arg.name.span(),
                format!(
                    "unknown parameter `{}` for route `{route_name}`, expected {}",
                    arg.name,
                    expected()
                ),
            )),
        }
    }
    for ((name, optional), value) in input.params.iter().zip(&values) {
        if !optional && value.is_none() {
            push(syn::Error::new_spanned(
                &input.route,
                format!("missing parameter `{name}` for route `{route_name}`"),
            ));
        }
    }
    if let Some(errors) = errors {
        return Err(errors);
    }
    let args = input
        .params
        .iter()
        .zip(values)
        .map(|((_, optional), value)| match (value, optional) {
            (Some(value), false) => quote_spanned!(value.span()=> &(#value)),
            (Some(value), true) => {
                quote_spanned!(value.span()=> ::core::option::Option::Some(&(#value)))
            }
            (None, _) => quote!(::core::option::Option::None),
        });
    let route = &input.route;
    let names: Vec<Ident> = (0..input.params.len())
        .map(|i| Ident::new(&format!("p{i}"), Span::call_site()))
        .collect();
    let rendered = names
        .iter()
        .zip(&input.params)
        .map(|(name, (_, optional))| {
            if *optional {
                quote!(#name.map(::std::string::ToString::to_string))
            } else {
                quote!(::core::option::Option::Some(::std::string::ToString::to_string(#name)))
            }
        });
    // A `match` keeps the temporaries of its scrutinee (`format!(..)` as a
    // value) alive until the values are rendered; a `let` would drop them.
    Ok(quote!(
        match <#route>::__symfony_params(#(#args),*) {
            (#(#names,)*) => #rt::__private::generate_path(
                <#route as #rt::Route>::INFO.segments,
                &[#(#rendered),*],
            ),
        }
    ))
}

/// The path of `symfony-routing` in the crate being compiled: `::symfony_routing`, or
/// `::symfony::routing` when it depends on the `symfony` facade instead.
fn runtime() -> proc_macro2::TokenStream {
    symfony_container_codegen::component_path("symfony-routing")
        .parse()
        .expect("a crate path is a token stream")
}

#[cfg(test)]
mod tests {
    use syn::parse::Parser;

    use super::is_named;

    fn attr(source: &str) -> syn::Attribute {
        syn::Attribute::parse_outer
            .parse_str(source)
            .expect("an attribute")
            .remove(0)
    }

    #[test]
    fn route_attributes_are_recognised_under_every_path_the_crates_give() {
        for source in [
            "#[route(GET, \"/\")]",
            "#[symfony_routing::route(GET, \"/\")]",
            "#[symfony::routing::route(GET, \"/\")]",
            "#[::symfony::routing::route(GET, \"/\")]",
        ] {
            assert!(is_named(&attr(source), "route"), "{source}");
        }
        for source in [
            "#[other::route]",
            "#[symfony::route]",
            "#[symfony::routing::get]",
        ] {
            assert!(!is_named(&attr(source), "route"), "{source}");
        }
    }
}
