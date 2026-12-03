//! Checks the service graph and writes the container code.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;

use crate::declaration::Scope;
use crate::scan::{Declarations, Dependency, ServiceInfo};

/// The container code, or a `compile_error!` naming what is wrong.
/// `runtime` is the path of `symfony-container` in the crate being built
/// (`::symfony_container` or `::symfony::container`).
pub(crate) fn render(found: &Declarations, runtime: &str) -> String {
    match plan(found) {
        // The code is written against `::symfony_container`. Replacing it
        // everywhere is exact: a service path starting with it would name
        // that same runtime crate.
        Ok(plan) => emit(found, &plan).replace("::symfony_container::", &format!("{runtime}::")),
        Err(message) => format!("compile_error!({message:?});\n"),
    }
}

struct Plan {
    /// Build order: each entry is a service index and what its fields
    /// receive, in field order.
    order: Vec<(usize, Vec<Arg>)>,
    /// Each trait served as `dyn Trait` (a trait index) and the service
    /// that answers it.
    aliases: Vec<(usize, usize)>,
    /// The tags of each service, by service index: the trait name and the
    /// priority, sorted by name.
    tags: Vec<Vec<(String, i32)>>,
}

/// What the generated code passes to one field.
#[derive(Debug, PartialEq)]
enum Arg {
    /// The service at this index, coerced to `dyn Trait` when the field
    /// asks for a trait object (a decorator receiving what it wraps).
    Service(usize),
    /// `Arc<dyn Trait>`: the trait index and the service that answers it,
    /// unless the container is built with an override of `dyn Trait`.
    Alias(usize, usize),
    /// `Tagged<dyn Trait>`: the trait index and the tagged services,
    /// highest priority first.
    Tagged(usize, Vec<usize>),
    /// The environment variable, converted to the field type at startup.
    Env(String),
    /// A field of the `#[parameters]` struct at this index.
    Param(usize, String),
    /// The logger of a declared log channel.
    Channel(String),
}

impl Arg {
    /// Whether the field is a value (`Service::Values`) rather than a
    /// service (`Service::Deps`).
    fn is_value(&self) -> bool {
        matches!(self, Self::Env(_) | Self::Param(..) | Self::Channel(_))
    }
}

/// The log channel every application has, declared or not (Monolog's
/// default channel).
const DEFAULT_CHANNEL: &str = "app";

fn plan(found: &Declarations) -> Result<Plan, String> {
    let services = &found.services;
    let mut by_name: HashMap<&str, usize> = HashMap::new();
    for (index, service) in services.iter().enumerate() {
        if let Some(&other) = by_name.get(service.name()) {
            let other = &services[other];
            return Err(format!(
                "services `{}` ({}) and `{}` ({}) are both named `{}`; dependencies are matched by type name, so rename one",
                other.path,
                other.location,
                service.path,
                service.location,
                service.name()
            ));
        }
        by_name.insert(service.name(), index);
    }
    let mut traits: HashMap<&str, Vec<usize>> = HashMap::new();
    for (index, declared) in found.traits.iter().enumerate() {
        traits.entry(declared.name()).or_default().push(index);
    }
    let mut parameters: HashMap<&str, usize> = HashMap::new();
    for (index, declared) in found.parameters.iter().enumerate() {
        for field in &declared.fields {
            if let Some(&other) = parameters.get(field.as_str()) {
                let other = &found.parameters[other];
                return Err(format!(
                    "parameter `{field}` is declared by both `{}` ({}) and `{}` ({}); rename one",
                    other.path, other.location, declared.path, declared.location
                ));
            }
            parameters.insert(field, index);
        }
    }
    let mut channels: BTreeSet<&str> = BTreeSet::from([DEFAULT_CHANNEL]);
    for declared in &found.channels {
        channels.extend(declared.names.iter().map(String::as_str));
    }
    let index = Index {
        found,
        by_name,
        traits,
        parameters,
        channels,
    };
    // Sorted roots keep the order, and so the first error, stable.
    let mut roots: Vec<usize> = (0..services.len()).collect();
    roots.sort_by_key(|&index| &services[index].path);
    // Every decorated trait has an implementation to decorate.
    for root in &roots {
        if let Some((name, _)) = &services[*root].decorates {
            index.decorated(name, Asker::Decorator(*root))?;
        }
    }
    let mut walk = Walk {
        index: &index,
        done: vec![false; services.len()],
        path: Vec::new(),
        order: Vec::new(),
    };
    for &root in &roots {
        walk.visit(root)?;
    }
    // `dyn Trait` is served for every trait with an `#[as_alias]`
    // implementation, every decorated trait and every trait a field asks for.
    let served: BTreeSet<&str> = found
        .impls
        .iter()
        .filter(|found| found.alias && index.by_name.contains_key(found.self_name.as_str()))
        .map(|found| found.trait_name.as_str())
        .chain(services.iter().flat_map(|service| {
            service
                .dependencies
                .iter()
                .filter_map(|dependency| match dependency {
                    Dependency::Trait(name) => Some(name.as_str()),
                    _ => None,
                })
        }))
        .chain(
            services
                .iter()
                .filter_map(|service| service.decorates.as_ref().map(|(name, _)| name.as_str())),
        )
        .collect();
    let mut aliases = Vec::new();
    for name in served {
        aliases.push((
            index.trait_index(name, &format!("dyn {name}"), Asker::Container)?,
            index.implementation(name, Asker::Container)?,
        ));
    }
    aliases.sort_by_key(|&(trait_index, _)| &found.traits[trait_index].path);
    // Traits sharing a name only fail where they are used: they tag nothing.
    let mut tags = vec![Vec::new(); services.len()];
    for (trait_index, declared) in found.traits.iter().enumerate() {
        if index.traits[declared.name()].len() == 1 {
            for (service, priority) in index.tag_members(trait_index) {
                tags[service].push((declared.name().to_owned(), priority));
            }
        }
    }
    for service_tags in &mut tags {
        service_tags.sort();
    }
    Ok(Plan {
        order: walk.order,
        aliases,
        tags,
    })
}

/// Services and traits by the name dependencies use.
struct Index<'a> {
    found: &'a Declarations,
    by_name: HashMap<&'a str, usize>,
    traits: HashMap<&'a str, Vec<usize>>,
    /// Each parameter and the `#[parameters]` struct declaring it.
    parameters: HashMap<&'a str, usize>,
    /// The declared log channels, `app` included.
    channels: BTreeSet<&'a str>,
}

impl Index<'_> {
    /// `service `X` (location) depends on `what``, the start of an error.
    fn requested(&self, asker: Asker, what: &str) -> String {
        let (index, verb) = match asker {
            Asker::Field(index) => (index, "depends on"),
            Asker::Decorator(index) => (index, "decorates"),
            Asker::Container => return format!("`{what}` is served by the container"),
        };
        let service = &self.found.services[index];
        format!(
            "service `{}` ({}) {verb} `{what}`",
            service.path, service.location
        )
    }

    /// The declared trait named `name`, which `asker` asks for as `what`.
    fn trait_index(&self, name: &str, what: &str, asker: Asker) -> Result<usize, String> {
        match self.traits.get(name).map(Vec::as_slice) {
            Some([index]) => Ok(*index),
            Some(several) => Err(format!(
                "traits {} are all named `{name}`; trait objects are matched by trait name, so rename all but one",
                listed(several.iter().map(|&i| {
                    let declared = &self.found.traits[i];
                    (declared.path.as_str(), declared.location.as_str())
                }))
            )),
            None => Err(format!(
                "{}, but no trait named `{name}` is declared in this crate or in its direct dependencies that export services",
                self.requested(asker, what)
            )),
        }
    }

    /// The services that decorate `dyn name`, innermost (highest priority)
    /// first, then by path.
    fn decorators(&self, name: &str) -> Vec<usize> {
        let services = &self.found.services;
        let mut decorators: Vec<(usize, i32)> = services
            .iter()
            .enumerate()
            .filter_map(|(index, service)| match &service.decorates {
                Some((decorated, priority)) if decorated == name => Some((index, *priority)),
                _ => None,
            })
            .collect();
        decorators.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| services[a.0].path.cmp(&services[b.0].path))
        });
        decorators.into_iter().map(|(index, _)| index).collect()
    }

    /// The service `Arc<dyn name>` receives: the outermost decorator, the
    /// next inner one for a decorator, else the implementation.
    fn implementation(&self, name: &str, asker: Asker) -> Result<usize, String> {
        let decorators = self.decorators(name);
        let position = match asker {
            Asker::Field(index) => decorators.iter().position(|&d| d == index),
            Asker::Decorator(_) | Asker::Container => None,
        };
        match (position, decorators.last()) {
            (Some(0), _) | (None, None) => self.decorated(name, asker),
            (Some(position), _) => Ok(decorators[position - 1]),
            (None, Some(&outermost)) => {
                self.decorated(name, asker)?;
                Ok(outermost)
            }
        }
    }

    /// The implementation of `dyn name` before decoration: the one marked
    /// `#[as_alias]`, else the only one. Decorators do not count.
    fn decorated(&self, name: &str, asker: Asker) -> Result<usize, String> {
        self.trait_index(name, &format!("dyn {name}"), asker)?;
        let mut implementations: Vec<(usize, bool)> = Vec::new();
        for found in self.found.impls.iter().filter(|i| i.trait_name == name) {
            let Some(&service) = self.by_name.get(found.self_name.as_str()) else {
                continue;
            };
            if self.decorates(service, name) {
                continue;
            }
            match implementations.iter_mut().find(|(s, _)| *s == service) {
                Some((_, alias)) => *alias |= found.alias,
                None => implementations.push((service, found.alias)),
            }
        }
        implementations.sort_by_key(|&(service, _)| &self.found.services[service].path);
        let aliased: Vec<usize> = implementations
            .iter()
            .filter(|(_, alias)| *alias)
            .map(|&(service, _)| service)
            .collect();
        let all: Vec<usize> = implementations.iter().map(|&(s, _)| s).collect();
        let services = |list: &[usize]| {
            listed(list.iter().map(|&i| {
                let service = &self.found.services[i];
                (service.path.as_str(), service.location.as_str())
            }))
        };
        match (aliased.as_slice(), all.as_slice()) {
            ([one], _) | ([], [one]) => Ok(*one),
            ([], []) => Err(format!(
                "{}, which no service implements",
                self.requested(asker, &format!("dyn {name}"))
            )),
            ([], several) => Err(format!(
                "{}, which several services implement: {}; mark the one to inject with `#[as_alias]` on its `impl {name} for ...` block",
                self.requested(asker, &format!("dyn {name}")),
                services(several)
            )),
            (several, _) => Err(format!(
                "`dyn {name}` has several `#[as_alias]` implementations: {}; keep one",
                services(several)
            )),
        }
    }

    fn decorates(&self, service: usize, name: &str) -> bool {
        self.found.services[service]
            .decorates
            .as_ref()
            .is_some_and(|(decorated, _)| decorated == name)
    }
}

/// Who asks for a trait, for error messages.
#[derive(Clone, Copy)]
enum Asker {
    /// A field of this service.
    Field(usize),
    /// `#[decorates]` on this service.
    Decorator(usize),
    /// `Provide<dyn Trait>` on the container.
    Container,
}

impl Index<'_> {
    /// The trait named `name` and the services tagged with it, highest
    /// priority first (see [`Index::tag_members`]). The decorated
    /// implementation is replaced by its outermost decorator.
    fn tagged(&self, name: &str, requester: usize) -> Result<(usize, Vec<usize>), String> {
        let trait_index = self.trait_index(
            name,
            &format!("Tagged<dyn {name}>"),
            Asker::Field(requester),
        )?;
        let mut members: Vec<usize> = self
            .tag_members(trait_index)
            .into_iter()
            .map(|(s, _)| s)
            .collect();
        // Like every other injection, the decorated implementation is seen
        // through its outermost decorator.
        if let Some(&outermost) = self.decorators(name).last() {
            let decorated = self.decorated(name, Asker::Field(requester))?;
            for member in &mut members {
                if *member == decorated {
                    *member = outermost;
                }
            }
        }
        Ok((trait_index, members))
    }

    /// The services tagged with the trait at `trait_index` and their
    /// priorities, highest first, then by path: those whose `impl` is marked
    /// `#[tag]`, and every implementation but decorators when the trait is
    /// marked `#[autoconfigure_tag]`.
    fn tag_members(&self, trait_index: usize) -> Vec<(usize, i32)> {
        let declared = &self.found.traits[trait_index];
        let (name, autoconfigure) = (declared.name(), declared.autoconfigure);
        let mut members: Vec<(usize, i32)> = Vec::new();
        for found in self.found.impls.iter().filter(|i| i.trait_name == name) {
            let Some(&service) = self.by_name.get(found.self_name.as_str()) else {
                continue;
            };
            let autoconfigured = autoconfigure && !self.decorates(service, name);
            let Some(priority) = found.tag.or(autoconfigured.then_some(0)) else {
                continue;
            };
            match members.iter_mut().find(|(s, _)| *s == service) {
                Some((_, kept)) => *kept = (*kept).max(priority),
                None => members.push((service, priority)),
            }
        }
        members.sort_by(|a, b| {
            b.1.cmp(&a.1).then_with(|| {
                self.found.services[a.0]
                    .path
                    .cmp(&self.found.services[b.0].path)
            })
        });
        members
    }
}

/// `` `a` (location), `b` (location) ``.
fn listed<'a>(items: impl Iterator<Item = (&'a str, &'a str)>) -> String {
    items
        .map(|(path, location)| format!("`{path}` ({location})"))
        .collect::<Vec<_>>()
        .join(", ")
}

struct Walk<'a> {
    index: &'a Index<'a>,
    done: Vec<bool>,
    /// Services being visited, outermost first.
    path: Vec<usize>,
    order: Vec<(usize, Vec<Arg>)>,
}

impl Walk<'_> {
    fn visit(&mut self, index: usize) -> Result<(), String> {
        if self.done[index] {
            return Ok(());
        }
        let services = &self.index.found.services;
        if let Some(start) = self.path.iter().position(|&seen| seen == index) {
            let cycle: Vec<&str> = self.path[start..]
                .iter()
                .chain([&index])
                .map(|&seen| services[seen].path.as_str())
                .collect();
            return Err(format!("circular dependency: {}", cycle.join(" -> ")));
        }
        let service = &services[index];
        self.path.push(index);
        let mut args = Vec::new();
        for dependency in &service.dependencies {
            let (arg, providers) = match dependency {
                Dependency::Service(name) => {
                    let provider = *self.index.by_name.get(name.as_str()).ok_or_else(|| {
                        format!(
                            "service `{}` ({}) depends on `{name}`, which no service provides; services come from this crate and from its direct dependencies that export them",
                            service.path, service.location
                        )
                    })?;
                    (Arg::Service(provider), vec![provider])
                }
                Dependency::Trait(name) => {
                    let provider = self.index.implementation(name, Asker::Field(index))?;
                    // A decorator receives what it wraps, never an override.
                    let arg = if self.index.decorates(index, name) {
                        Arg::Service(provider)
                    } else {
                        let what = format!("dyn {name}");
                        Arg::Alias(
                            self.index.trait_index(name, &what, Asker::Field(index))?,
                            provider,
                        )
                    };
                    (arg, vec![provider])
                }
                Dependency::Tagged(name) => {
                    let (trait_index, members) = self.index.tagged(name, index)?;
                    (Arg::Tagged(trait_index, members.clone()), members)
                }
                Dependency::Env(name) => (Arg::Env(name.clone()), Vec::new()),
                Dependency::Param(name) => {
                    let declared = *self.index.parameters.get(name.as_str()).ok_or_else(|| {
                        format!(
                            "service `{}` ({}) injects parameter `{name}`, which no `#[parameters]` struct declares; parameters are the fields of `#[parameters]` structs in this crate and in its direct dependencies that export services",
                            service.path, service.location
                        )
                    })?;
                    (Arg::Param(declared, name.clone()), Vec::new())
                }
                Dependency::Channel(name) => {
                    if !self.index.channels.contains(name.as_str()) {
                        let declared: Vec<String> = self
                            .index
                            .channels
                            .iter()
                            .map(|channel| format!("`{channel}`"))
                            .collect();
                        return Err(format!(
                            "service `{}` ({}) logs to channel `{name}`, which no `channels!` declares; declared channels: {}",
                            service.path,
                            service.location,
                            declared.join(", ")
                        ));
                    }
                    (Arg::Channel(name.clone()), Vec::new())
                }
            };
            for provider in providers {
                // Visited first, so a cycle through both scopes shows its path.
                self.visit(provider)?;
                check_scope(service, &services[provider])?;
            }
            args.push(arg);
        }
        self.path.pop();
        self.done[index] = true;
        self.order.push((index, args));
        Ok(())
    }
}

fn check_scope(service: &ServiceInfo, provider: &ServiceInfo) -> Result<(), String> {
    if service.scope == Scope::Shared && provider.scope == Scope::Request {
        return Err(format!(
            "shared service `{}` ({}) depends on request-scoped `{}` ({}); a shared service is built once and cannot hold a per-request instance",
            service.path, service.location, provider.path, provider.location
        ));
    }
    Ok(())
}

/// The path used in generated code: providers get a leading `::`.
fn rust_path(path: &str) -> String {
    if path.starts_with("crate::") {
        path.to_owned()
    } else {
        format!("::{path}")
    }
}

fn emit(found: &Declarations, plan: &Plan) -> String {
    let services = &found.services;
    let order = &plan.order;
    let shared: Vec<&(usize, Vec<Arg>)> = order
        .iter()
        .filter(|(index, _)| services[*index].scope == Scope::Shared)
        .collect();
    let request: Vec<&(usize, Vec<Arg>)> = order
        .iter()
        .filter(|(index, _)| services[*index].scope == Scope::Request)
        .collect();
    let path = |index: usize| rust_path(&services[index].path);
    let object = |trait_index: usize| format!("dyn {}", rust_path(&found.traits[trait_index].path));
    // The `Service::Deps` tuple. `service` is how one service is reached:
    // a local of `Container::build`, or `Provide` on the scope; `alias` is
    // how `dyn Trait` (a trait index) answered by a service is reached.
    let args = |args: &[Arg],
                service: &dyn Fn(usize) -> String,
                alias: &dyn Fn(usize, usize) -> String|
     -> String {
        args.iter()
            .filter(|arg| !arg.is_value())
            .map(|arg| match arg {
                Arg::Service(p) => format!("{}, ", service(*p)),
                Arg::Alias(trait_index, p) => format!("{}, ", alias(*trait_index, *p)),
                Arg::Tagged(trait_index, members) => {
                    let object = format!("dyn {}", rust_path(&found.traits[*trait_index].path));
                    let members: String = members
                        .iter()
                        .map(|&m| format!("{} as ::std::sync::Arc<{object}>, ", service(m)))
                        .collect();
                    format!("::symfony_container::Tagged::new(::std::vec![{members}]), ")
                }
                Arg::Env(_) | Arg::Param(..) | Arg::Channel(_) => {
                    unreachable!("values are filtered out")
                }
            })
            .collect()
    };
    // The `Service::Values` tuple, read in `Container::build`.
    let values = |args: &[Arg]| -> String {
        args.iter()
            .filter_map(|arg| match arg {
                Arg::Env(name) => Some(format!(
                    "::symfony_container::__private::Environment::required(env, {name:?})?, "
                )),
                Arg::Param(declared, field) => Some(format!("p{declared}.{field}.clone(), ")),
                Arg::Channel(name) => Some(format!("::core::convert::From::from({name:?}), ")),
                Arg::Service(_) | Arg::Alias(..) | Arg::Tagged(..) => None,
            })
            .collect()
    };
    let has_values = |args: &[Arg]| args.iter().any(Arg::is_value);
    let mut code = String::from(
        "// Generated by symfony-container-codegen from the build script. Do not edit.\n\n\
         /// The shared services of this crate and of its direct dependencies, each built once.\n\
         pub struct Container {\n",
    );
    for (index, _) in &shared {
        let _ = writeln!(code, "    s{index}: ::std::sync::Arc<{}>,", path(*index));
    }
    // The values of request-scoped services, read once at startup.
    let request_values: Vec<&(usize, Vec<Arg>)> = request
        .iter()
        .copied()
        .filter(|(_, fields)| has_values(fields))
        .collect();
    for (index, _) in &request_values {
        let _ = writeln!(
            code,
            "    v{index}: <{} as ::symfony_container::Service>::Values,",
            path(*index)
        );
    }
    // `dyn Trait` answered by a shared service, or by its override.
    let shared_aliases: Vec<(usize, usize)> = plan
        .aliases
        .iter()
        .copied()
        .filter(|&(_, target)| services[target].scope == Scope::Shared)
        .collect();
    for &(trait_index, _) in &shared_aliases {
        let _ = writeln!(
            code,
            "    a{trait_index}: ::std::sync::Arc<{}>,",
            object(trait_index)
        );
    }
    code.push_str(
        "}\n\nimpl Container {\n\
         \x20   /// Reads the parameters and the environment variables services ask for,\n\
         \x20   /// then builds every shared service, dependencies first. A variable that is\n\
         \x20   /// missing or cannot be converted to its field type stops the startup, and\n\
         \x20   /// the error names it.\n\
         \x20   pub fn build(\n\
         \x20       env: &::symfony_container::__private::Environment,\n\
         \x20   ) -> ::std::result::Result<Self, ::symfony_container::__private::ConfigError> {\n\
         \x20       Self::build_with(env, &::symfony_container::Overrides::new())\n\
         \x20   }\n\n\
         \x20   /// [`Container::build`], with `dyn Trait` replaced by the service\n\
         \x20   /// `overrides` holds for it wherever it is injected (Symfony's test\n\
         \x20   /// container `set()`).\n\
         \x20   pub fn build_with(\n\
         \x20       env: &::symfony_container::__private::Environment,\n\
         \x20       overrides: &::symfony_container::Overrides,\n\
         \x20   ) -> ::std::result::Result<Self, ::symfony_container::__private::ConfigError> {\n\
         \x20       let _ = (env, overrides);\n",
    );
    for (declared, parameters) in found.parameters.iter().enumerate() {
        let _ = writeln!(
            code,
            "        let p{declared} = <{} as ::symfony_container::__private::FromEnvironment>::from_environment(env)?;\n        let _ = &p{declared};",
            rust_path(&parameters.path)
        );
    }
    for (index, fields) in &request_values {
        let _ = writeln!(code, "        let v{index} = ({});", values(fields));
    }
    // The override of `dyn Trait`, else the service that answers it.
    let overridden = |trait_index: usize, service: String| {
        let object = object(trait_index);
        format!(
            "overrides.get::<{object}>().unwrap_or_else(|| {service} as ::std::sync::Arc<{object}>)"
        )
    };
    for (index, fields) in &shared {
        let args = args(fields, &|p| format!("s{p}.clone()"), &|trait_index, p| {
            overridden(trait_index, format!("s{p}.clone()"))
        });
        let _ = writeln!(
            code,
            "        let s{index} = ::std::sync::Arc::new(<{} as ::symfony_container::Service>::build(({args}), ({})));",
            path(*index),
            values(fields)
        );
    }
    for &(trait_index, target) in &shared_aliases {
        let _ = writeln!(
            code,
            "        let a{trait_index} = {};",
            overridden(trait_index, format!("s{target}.clone()"))
        );
    }
    let fields: Vec<String> = shared
        .iter()
        .chain(&request_values)
        .map(|(index, _)| {
            if services[*index].scope == Scope::Shared {
                format!("s{index}")
            } else {
                format!("v{index}")
            }
        })
        .chain(
            shared_aliases
                .iter()
                .map(|(trait_index, _)| format!("a{trait_index}")),
        )
        .collect();
    let _ = writeln!(
        code,
        "        Ok(Self {{ {} }})\n    }}\n",
        fields.join(", ")
    );
    code.push_str(
        "    /// The shared instance of `T`.\n\
         \x20   pub fn get<T: ?Sized>(&self) -> ::std::sync::Arc<T>\n\
         \x20   where\n\
         \x20       Self: ::symfony_container::Provide<T>,\n\
         \x20   {\n\
         \x20       ::symfony_container::Provide::provide(self)\n\
         \x20   }\n\n\
         \x20   /// A new scope: its request-scoped services are built at most once, on first use.\n\
         \x20   pub fn request_scope(self: &::std::sync::Arc<Self>) -> RequestScope {\n\
         \x20       RequestScope {\n\
         \x20           container: ::std::sync::Arc::clone(self),\n",
    );
    for (index, _) in &request {
        let _ = writeln!(code, "            r{index}: ::std::sync::OnceLock::new(),");
    }
    code.push_str(
        "        }\n    }\n}\n\n\
         /// The services of one request: request-scoped services are built once per scope,\n\
         /// shared services come from the container.\n\
         pub struct RequestScope {\n\
         \x20   container: ::std::sync::Arc<Container>,\n",
    );
    for (index, _) in &request {
        let _ = writeln!(
            code,
            "    r{index}: ::std::sync::OnceLock<::std::sync::Arc<{}>>,",
            path(*index)
        );
    }
    code.push_str(
        "}\n\nimpl RequestScope {\n\
         \x20   /// The instance of `T` for this scope.\n\
         \x20   pub fn get<T: ?Sized>(&self) -> ::std::sync::Arc<T>\n\
         \x20   where\n\
         \x20       Self: ::symfony_container::Provide<T>,\n\
         \x20   {\n\
         \x20       ::symfony_container::Provide::provide(self)\n\
         \x20   }\n\n\
         \x20   /// The container this scope was opened from.\n\
         \x20   pub fn container(&self) -> &::std::sync::Arc<Container> {\n\
         \x20       &self.container\n\
         \x20   }\n}\n",
    );
    for (index, _) in &shared {
        let path = path(*index);
        let _ = writeln!(
            code,
            "\nimpl ::symfony_container::Provide<{path}> for Container {{\n    fn provide(&self) -> ::std::sync::Arc<{path}> {{\n        ::std::sync::Arc::clone(&self.s{index})\n    }}\n}}\n\
             \nimpl ::symfony_container::Provide<{path}> for RequestScope {{\n    fn provide(&self) -> ::std::sync::Arc<{path}> {{\n        ::std::sync::Arc::clone(&self.container.s{index})\n    }}\n}}"
        );
    }
    for (index, fields) in &request {
        let path = path(*index);
        let args = args(
            fields,
            &|p| {
                format!(
                    "<Self as ::symfony_container::Provide<{}>>::provide(self)",
                    rust_path(&services[p].path)
                )
            },
            &|trait_index, _| {
                format!(
                    "<Self as ::symfony_container::Provide<{}>>::provide(self)",
                    object(trait_index)
                )
            },
        );
        let values = if has_values(fields) {
            format!("::std::clone::Clone::clone(&self.container.v{index})")
        } else {
            "()".to_owned()
        };
        let _ = writeln!(
            code,
            "\nimpl ::symfony_container::Provide<{path}> for RequestScope {{\n    fn provide(&self) -> ::std::sync::Arc<{path}> {{\n        ::std::sync::Arc::clone(self.r{index}.get_or_init(|| {{\n            ::std::sync::Arc::new(<{path} as ::symfony_container::Service>::build(({args}), {values}))\n        }}))\n    }}\n}}"
        );
    }
    emit_definitions(found, plan, &mut code);
    for &(trait_index, target) in &plan.aliases {
        let object = object(trait_index);
        if services[target].scope == Scope::Shared {
            let _ = writeln!(
                code,
                "\nimpl ::symfony_container::Provide<{object}> for Container {{\n    fn provide(&self) -> ::std::sync::Arc<{object}> {{\n        ::std::sync::Arc::clone(&self.a{trait_index})\n    }}\n}}\n\
                 \nimpl ::symfony_container::Provide<{object}> for RequestScope {{\n    fn provide(&self) -> ::std::sync::Arc<{object}> {{\n        ::std::sync::Arc::clone(&self.container.a{trait_index})\n    }}\n}}"
            );
        } else {
            let _ = writeln!(
                code,
                "\nimpl ::symfony_container::Provide<{object}> for RequestScope {{\n    fn provide(&self) -> ::std::sync::Arc<{object}> {{\n        <Self as ::symfony_container::Provide<{}>>::provide(self) as ::std::sync::Arc<{object}>\n    }}\n}}",
                path(target)
            );
        }
    }
    code.push_str(
        "\nimpl ::symfony_container::CompiledContainer for Container {\n\
         \x20   fn build_with(\n\
         \x20       env: &::symfony_container::__private::Environment,\n\
         \x20       overrides: &::symfony_container::Overrides,\n\
         \x20   ) -> ::std::result::Result<Self, ::symfony_container::__private::ConfigError> {\n\
         \x20       Container::build_with(env, overrides)\n\
         \x20   }\n\n\
         \x20   fn definitions() -> ::std::vec::Vec<::symfony_container::ServiceDefinition> {\n\
         \x20       Container::definitions()\n\
         \x20   }\n}\n",
    );
    code
}

/// `Container::definitions()`, the metadata `debug:container` lists.
fn emit_definitions(found: &Declarations, plan: &Plan, code: &mut String) {
    let services = &found.services;
    let mut sorted: Vec<usize> = (0..services.len()).collect();
    sorted.sort_by_key(|&index| (services[index].name(), &services[index].path));
    code.push_str(
        "\nimpl Container {\n\
         \x20   /// Every service with its type, scope, tags, aliases and decoration,\n\
         \x20   /// sorted by id: what `debug:container` lists.\n\
         \x20   pub fn definitions() -> ::std::vec::Vec<::symfony_container::ServiceDefinition> {\n\
         \x20       ::std::vec![\n",
    );
    for index in sorted {
        let service = &services[index];
        let scope = match service.scope {
            Scope::Shared => "Shared",
            Scope::Request => "Request",
        };
        let tags: String = plan.tags[index]
            .iter()
            .map(|(name, priority)| {
                format!("::symfony_container::Tag {{ name: {name:?}, priority: {priority} }}, ")
            })
            .collect();
        let aliases: String = plan
            .aliases
            .iter()
            .filter(|&&(_, target)| target == index)
            .map(|&(trait_index, _)| format!("\"dyn {}\", ", found.traits[trait_index].name()))
            .collect();
        let decorates = match &service.decorates {
            Some((name, priority)) => format!(
                "::std::option::Option::Some(::symfony_container::Decoration {{ decorated: \"dyn {name}\", priority: {priority} }})"
            ),
            None => "::std::option::Option::None".to_owned(),
        };
        let _ = writeln!(
            code,
            "            ::symfony_container::ServiceDefinition {{\n\
             \x20               id: {:?},\n\
             \x20               type_name: ::std::any::type_name::<{}>(),\n\
             \x20               scope: ::symfony_container::Scope::{scope},\n\
             \x20               tags: ::std::vec![{tags}],\n\
             \x20               aliases: ::std::vec![{aliases}],\n\
             \x20               decorates: {decorates},\n\
             \x20           }},",
            service.name(),
            rust_path(&service.path)
        );
    }
    code.push_str("        ]\n    }\n}\n");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::{ImplInfo, TraitInfo};

    /// A service; a dependency written `dyn X` asks for the trait `X`.
    fn service(path: &str, scope: Scope, dependencies: &[&str]) -> ServiceInfo {
        ServiceInfo {
            path: path.to_owned(),
            location: format!("app/src/lib.rs:{}", path.len()),
            scope,
            dependencies: dependencies
                .iter()
                .map(|d| match d.strip_prefix("dyn ") {
                    Some(name) => Dependency::Trait(name.to_owned()),
                    None => Dependency::Service((*d).to_owned()),
                })
                .collect(),
            decorates: None,
        }
    }

    fn services(services: Vec<ServiceInfo>) -> Declarations {
        Declarations {
            services,
            ..Declarations::default()
        }
    }

    fn implementation(trait_name: &str, self_name: &str, alias: bool) -> ImplInfo {
        ImplInfo {
            trait_name: trait_name.to_owned(),
            self_name: self_name.to_owned(),
            location: "app/src/lib.rs:1".to_owned(),
            alias,
            tag: None,
        }
    }

    /// `Notifier` asks for `dyn Mailer`, implemented by `Smtp` and `Null`.
    fn mailers(smtp_alias: bool, null_alias: bool) -> Declarations {
        Declarations {
            services: vec![
                service("crate::Notifier", Scope::Shared, &["dyn Mailer"]),
                service("crate::Smtp", Scope::Shared, &[]),
                service("crate::Null", Scope::Shared, &[]),
            ],
            traits: vec![TraitInfo {
                path: "crate::mail::Mailer".to_owned(),
                location: "app/src/mail.rs:1".to_owned(),
                autoconfigure: false,
            }],
            impls: vec![
                implementation("Mailer", "Smtp", smtp_alias),
                implementation("Mailer", "Null", null_alias),
                implementation("Debug", "Smtp", false),
            ],
            parameters: Vec::new(),
            channels: Vec::new(),
        }
    }

    #[test]
    fn trait_field_receives_the_alias() {
        let mut found = mailers(true, false);
        found.traits[0].autoconfigure = true;
        let plan = plan(&found).unwrap();
        assert_eq!(
            plan.tags,
            [
                vec![],
                vec![("Mailer".to_owned(), 0)],
                vec![("Mailer".to_owned(), 0)]
            ]
        );
        assert!(
            plan.order.contains(&(0, vec![Arg::Alias(0, 1)])),
            "{:?}",
            plan.order
        );
        assert_eq!(plan.aliases, [(0, 1)]);
        let code = emit(&found, &plan);
        assert!(
            code.contains(
                "impl ::symfony_container::Provide<dyn crate::mail::Mailer> for Container"
            ),
            "{code}"
        );
    }

    #[test]
    fn trait_without_alias_needs_a_single_implementation() {
        assert_eq!(
            plan(&mailers(false, false)).err().unwrap(),
            "service `crate::Notifier` (app/src/lib.rs:15) depends on `dyn Mailer`, which several services implement: `crate::Null` (app/src/lib.rs:11), `crate::Smtp` (app/src/lib.rs:11); mark the one to inject with `#[as_alias]` on its `impl Mailer for ...` block"
        );
        assert_eq!(
            plan(&mailers(true, true)).err().unwrap(),
            "`dyn Mailer` has several `#[as_alias]` implementations: `crate::Null` (app/src/lib.rs:11), `crate::Smtp` (app/src/lib.rs:11); keep one"
        );
        let mut unknown = mailers(true, false);
        unknown.traits.clear();
        assert_eq!(
            plan(&unknown).err().unwrap(),
            "service `crate::Notifier` (app/src/lib.rs:15) depends on `dyn Mailer`, but no trait named `Mailer` is declared in this crate or in its direct dependencies that export services"
        );
    }

    #[test]
    fn tagged_services_are_sorted_by_priority_then_path() {
        let mut found = mailers(false, false);
        found.services[0].dependencies = vec![Dependency::Tagged("Mailer".to_owned())];
        found
            .services
            .push(service("crate::Fax", Scope::Shared, &[]));
        found.impls[0].tag = Some(5);
        found.impls.push(implementation("Mailer", "Fax", false));
        found.impls.push(ImplInfo {
            tag: Some(1),
            ..implementation("Debug", "Null", false)
        });
        let plan = plan(&found).unwrap();
        // Only `Smtp` is tagged: the trait is not autoconfigured.
        assert!(plan.order.contains(&(0, vec![Arg::Tagged(0, vec![1])])));

        found.traits[0].autoconfigure = true;
        let plan = super::plan(&found).unwrap();
        assert!(
            plan.order
                .contains(&(0, vec![Arg::Tagged(0, vec![1, 3, 2])]))
        );
    }

    #[test]
    fn decorators_stack_by_priority_around_the_implementation() {
        let mut found = mailers(true, false);
        for (path, priority) in [("crate::Outer", 1), ("crate::Inner", 9)] {
            found.services.push(ServiceInfo {
                decorates: Some(("Mailer".to_owned(), priority)),
                ..service(path, Scope::Shared, &["dyn Mailer"])
            });
            let name = path.trim_start_matches("crate::");
            found.impls.push(implementation("Mailer", name, false));
        }
        let plan = plan(&found).unwrap();
        // Notifier -> Outer (3) -> Inner (4) -> Smtp (1). Only Notifier
        // receives `dyn Mailer`, which an override can replace; each
        // decorator receives what it wraps.
        for (service, receives) in [
            (0, Arg::Alias(0, 3)),
            (3, Arg::Service(4)),
            (4, Arg::Service(1)),
        ] {
            assert!(
                plan.order.contains(&(service, vec![receives])),
                "{:?}",
                plan.order
            );
        }
        assert_eq!(plan.aliases, [(0, 3)]);
    }

    #[test]
    fn decorating_a_trait_nobody_implements_fails() {
        let mut found = services(vec![ServiceInfo {
            decorates: Some(("Mailer".to_owned(), 0)),
            ..service("crate::Logging", Scope::Shared, &[])
        }]);
        assert_eq!(
            plan(&found).err().unwrap(),
            "service `crate::Logging` (app/src/lib.rs:14) decorates `dyn Mailer`, but no trait named `Mailer` is declared in this crate or in its direct dependencies that export services"
        );
        found.traits = mailers(false, false).traits;
        assert_eq!(
            plan(&found).err().unwrap(),
            "service `crate::Logging` (app/src/lib.rs:14) decorates `dyn Mailer`, which no service implements"
        );
    }

    #[test]
    fn channel_logger_needs_a_declared_channel() {
        let mut found = services(vec![service("crate::Mailer", Scope::Shared, &[])]);
        found.services[0].dependencies = vec![
            Dependency::Channel("app".to_owned()),
            Dependency::Channel("mailer".to_owned()),
        ];
        found.channels.push(crate::scan::ChannelsInfo {
            location: "app/src/lib.rs:1".to_owned(),
            names: vec!["payment".to_owned()],
        });
        assert_eq!(
            plan(&found).err().unwrap(),
            "service `crate::Mailer` (app/src/lib.rs:13) logs to channel `mailer`, which no `channels!` declares; declared channels: `app`, `payment`"
        );
        found.channels.push(crate::scan::ChannelsInfo {
            location: "bundle/src/lib.rs:1".to_owned(),
            names: vec!["mailer".to_owned()],
        });
        let code = render(&found, "::symfony_container");
        assert!(
            code.contains(
                r#"::core::convert::From::from("app"), ::core::convert::From::from("mailer"), "#
            ),
            "{code}"
        );
    }

    #[test]
    fn unknown_or_duplicate_parameter_fails() {
        let mut found = services(vec![service("crate::Mailer", Scope::Shared, &[])]);
        found.services[0].dependencies = vec![Dependency::Param("sender".to_owned())];
        assert_eq!(
            plan(&found).err().unwrap(),
            "service `crate::Mailer` (app/src/lib.rs:13) injects parameter `sender`, which no `#[parameters]` struct declares; parameters are the fields of `#[parameters]` structs in this crate and in its direct dependencies that export services"
        );
        for path in ["crate::Parameters", "bundle::Parameters"] {
            found.parameters.push(crate::scan::ParametersInfo {
                path: path.to_owned(),
                location: "app/src/lib.rs:1".to_owned(),
                fields: vec!["sender".to_owned()],
            });
        }
        assert_eq!(
            plan(&found).err().unwrap(),
            "parameter `sender` is declared by both `crate::Parameters` (app/src/lib.rs:1) and `bundle::Parameters` (app/src/lib.rs:1); rename one"
        );
        found.parameters.pop();
        let plan = plan(&found).unwrap();
        assert!(
            plan.order
                .contains(&(0, vec![Arg::Param(0, "sender".to_owned())]))
        );
    }

    #[test]
    fn shared_service_cannot_depend_on_a_request_service() {
        let services = services(vec![
            service("crate::Session", Scope::Request, &[]),
            service("crate::Cart", Scope::Shared, &["Session"]),
        ]);
        assert_eq!(
            plan(&services).err().unwrap(),
            "shared service `crate::Cart` (app/src/lib.rs:11) depends on request-scoped `crate::Session` (app/src/lib.rs:14); a shared service is built once and cannot hold a per-request instance"
        );
    }

    #[test]
    fn request_service_can_depend_on_both_scopes() {
        let services = services(vec![
            service("crate::Handler", Scope::Request, &["Session", "Logger"]),
            service("crate::Session", Scope::Request, &[]),
            service("bundle::Logger", Scope::Shared, &[]),
        ]);
        let code = render(&services, "::symfony::container");
        assert!(code.contains("pub struct RequestScope"), "{code}");
        assert!(
            code.contains("impl ::symfony::container::Provide<::bundle::Logger> for RequestScope"),
            "{code}"
        );
        assert!(!code.contains("compile_error!"), "{code}");
    }

    #[test]
    fn cycle_across_scopes_shows_its_path() {
        let services = services(vec![
            service("crate::A", Scope::Shared, &["B"]),
            service("crate::B", Scope::Request, &["A"]),
        ]);
        assert_eq!(
            plan(&services).err().unwrap(),
            "circular dependency: crate::A -> crate::B -> crate::A"
        );
    }

    #[test]
    fn service_depending_on_itself_is_a_cycle() {
        let services = services(vec![service("crate::A", Scope::Shared, &["A"])]);
        assert_eq!(
            plan(&services).err().unwrap(),
            "circular dependency: crate::A -> crate::A"
        );
    }
}
