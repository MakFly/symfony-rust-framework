//! Compiled service container runtime: shared and request-scoped services resolved by type, trait aliases, tagged services, decorators, environment variables and parameters, bundles, service metadata for `debug:container` (US-3.1 to US-3.7, DEV-SFR-13 to DEV-SFR-19).
//!
//! Declare services with [`service`]; the application's build script
//! (`symfony_container_codegen::generate_container`) generates a `Container`
//! holding every shared service and a `RequestScope` building request-scoped
//! services once per scope. Both resolve a service by type with `get::<T>()`,
//! which only compiles when `T` is a service they provide ([`Provide`]).
//!
//! ```ignore
//! let env = symfony_config::Environment::load(".")?;
//! let container = std::sync::Arc::new(Container::build(&env)?);
//! let mailer = container.get::<Mailer>(); // shared: the same instance every time
//! let scope = container.request_scope();
//! let session = scope.get::<Session>(); // request: one instance per scope
//! ```
//!
//! A field `Arc<dyn Trait>` receives the service whose `impl Trait for ...`
//! block is marked [`as_alias`], or the only service implementing `Trait`;
//! `get::<dyn Trait>()` returns the same instance. The trait must be
//! declared in the crate or in a direct dependency that exports services,
//! and reachable from that crate's root like a service:
//!
//! ```ignore
//! pub trait Mailer: Send + Sync {}
//!
//! #[as_alias]
//! impl Mailer for SmtpMailer {}
//! impl Mailer for NullMailer {}
//!
//! #[service]
//! pub struct Notifier {
//!     mailer: Arc<dyn Mailer>, // the `SmtpMailer`
//! }
//! ```
//!
//! A tag is a name and a priority on a service. [`tag`] on an
//! `impl Trait for Service` block tags the service with the trait's name;
//! [`autoconfigure_tag`] on a trait tags every service implementing it. A
//! field [`Tagged<dyn Trait>`](Tagged) receives the services tagged with
//! `Trait`, highest priority first; no tagged service gives an empty
//! collection:
//!
//! ```ignore
//! #[autoconfigure_tag]
//! pub trait Exporter: Send + Sync {}
//!
//! #[tag(priority = 10)]
//! impl Exporter for CsvExporter {}
//! impl Exporter for JsonExporter {} // priority 0
//!
//! #[service]
//! pub struct Report {
//!     exporters: Tagged<dyn Exporter>, // CsvExporter, then JsonExporter
//! }
//! ```
//!
//! [`decorates`] replaces the implementation of a trait everywhere it is
//! injected; the decorator's own `Arc<dyn Trait>` field receives the
//! service it wraps. Decorators stack by priority, the highest innermost:
//!
//! ```ignore
//! #[service]
//! #[decorates(dyn Mailer, priority = 10)]
//! pub struct LoggingMailer {
//!     inner: Arc<dyn Mailer>, // the `SmtpMailer`
//! }
//! ```
//!
//! A field marked `#[autowire(env = "NAME")]` receives the environment
//! variable converted to the field's type ([`symfony_config::EnvValue`]:
//! integers, `bool`, `String`, [`Url`]...); `#[autowire(param = "name")]`
//! receives a parameter, the field `name` of a [`parameters`] struct, which
//! the container fills from the environment with
//! [`symfony_config::FromEnvironment`] (usually `#[derive(Config)]`).
//! `Container::build` reads every value first: a variable that is missing or
//! cannot be converted stops the startup with a [`symfony_config::ConfigError`]
//! naming it. A parameter no `#[parameters]` struct declares does not compile.
//! A field marked `#[autowire(default)]` is the service's own state (a lock,
//! a cache): it is built with `Default::default()` and is no dependency.
//!
//! A bundle (a crate that provides services) declares `links = "<unique
//! name>"` in its `Cargo.toml` and calls
//! `symfony_container_codegen::export_services()` from its build script.
//! Adding it to the application's `[dependencies]` is enough: its services,
//! traits, tags, decorators and parameters join the application's container
//! with no registration code. Only direct dependencies are discovered: a
//! bundle that another bundle depends on must be listed by the application
//! too. A bundle service named like an application service does not
//! compile, and the error names both.
//!
//! `Container::build_with(&env, &overrides)` builds the container with
//! some trait objects replaced, the way Symfony's test container `set()`
//! replaces a service: every `Arc<dyn Trait>` field and `get::<dyn Trait>()`
//! receive the [`Overrides`] entry for `dyn Trait` instead of the service
//! that answers it, which is still built. Decorators of `dyn Trait` keep
//! wrapping the original, and `Tagged<dyn Trait>` keeps the tagged
//! services. An override of a trait answered by a request-scoped service is
//! ignored:
//!
//! ```ignore
//! let overrides = Overrides::new().set::<dyn Clock>(Arc::new(MockClock::new(time)));
//! let container = Container::build_with(&env, &overrides)?;
//! ```
//!
//! The generated `Container` implements [`CompiledContainer`], so a crate
//! that cannot name it (the `symfony` facade) can build it.
//!
//! `Container::definitions()` describes every service ([`ServiceDefinition`])
//! without building any; the `debug:container` command of
//! `symfony-container-console` lists them.
//!
//! ```ignore
//! #[parameters]
//! #[derive(Config)]
//! pub struct Parameters {
//!     #[env("MAILER_SENDER", default = "noreply@example.com")]
//!     pub sender: String,
//! }
//!
//! #[service]
//! pub struct SmtpMailer {
//!     #[autowire(env = "SMTP_PORT")]
//!     port: u16,
//!     #[autowire(param = "sender")]
//!     sender: String,
//! }
//! ```

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::sync::Arc;

pub use symfony_container_macros::{
    as_alias, autoconfigure_tag, decorates, parameters, service, tag,
};

/// Implemented by `#[service]`: how the container builds the service from
/// its dependencies and values.
pub trait Service: Send + Sync + 'static {
    /// The types of the fields that receive services, in declaration order.
    type Deps;
    /// The types of the `#[autowire(env | param)]` fields, in declaration
    /// order (`#[autowire(default)]` fields are in neither tuple). The
    /// container reads them at startup, and clones them for each new
    /// instance of a request-scoped service.
    type Values;

    fn build(deps: Self::Deps, values: Self::Values) -> Self;
}

/// How many instances of a service exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// One instance per container.
    Shared,
    /// One instance per `RequestScope`.
    Request,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::Request => "request",
        }
    }
}

/// A tag on a service: the name of a trait and the service's priority in
/// `Tagged<dyn Trait>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tag {
    pub name: &'static str,
    pub priority: i32,
}

/// `#[decorates(dyn Trait, priority = ...)]` on a service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decoration {
    /// `dyn Trait`.
    pub decorated: &'static str,
    pub priority: i32,
}

/// One service of a generated container, as `debug:container` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceDefinition {
    /// The name dependencies are matched by: `Logger`.
    pub id: &'static str,
    /// The full type: `bundle::log::Logger`.
    pub type_name: &'static str,
    pub scope: Scope,
    /// Sorted by name.
    pub tags: Vec<Tag>,
    /// The trait objects this service answers: `dyn Mailer`.
    pub aliases: Vec<&'static str>,
    pub decorates: Option<Decoration>,
}

/// An absolute URL (a scheme and a host) read from the environment, as in
/// `#[autowire(env = "DATABASE_URL")] url: Url`.
///
/// `Debug` shows the scheme and the host only: the rest can hold a password.
#[derive(Clone, PartialEq, Eq)]
pub struct Url {
    raw: String,
    uri: http::Uri,
}

impl Url {
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    pub fn uri(&self) -> &http::Uri {
        &self.uri
    }
}

impl symfony_config::EnvValue for Url {
    fn parse_env(raw: &str) -> Result<Self, String> {
        let expected = "expected an absolute URL such as https://example.com";
        let uri: http::Uri = raw.parse().map_err(|_| expected.to_owned())?;
        if uri.scheme().is_none() || uri.host().is_none_or(str::is_empty) {
            return Err(expected.to_owned());
        }
        Ok(Self {
            raw: raw.to_owned(),
            uri,
        })
    }
}

impl std::fmt::Debug for Url {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Url")
            .field("scheme", &self.uri.scheme_str().unwrap_or_default())
            .field("host", &self.uri.host().unwrap_or_default())
            .finish_non_exhaustive()
    }
}

/// Implemented by the generated `Container` and `RequestScope` for every
/// service they provide, so `get::<T>()` on any other `T` does not compile.
#[diagnostic::on_unimplemented(
    message = "`{T}` is not a service of `{Self}`",
    label = "`{Self}` does not provide `{T}`",
    note = "a container provides the `#[service]` types of its crate and of its direct dependencies that export services; request-scoped services come from `RequestScope`"
)]
/// `T` may be unsized, so a container can provide a trait object
/// (`Provide<dyn Logger>`).
pub trait Provide<T: ?Sized> {
    fn provide(&self) -> Arc<T>;
}

/// Trait objects that replace the services answering them, given to
/// `Container::build_with`: Symfony's test container `set()`.
#[derive(Default)]
pub struct Overrides {
    /// `Arc<T>` by the `TypeId` of `Arc<T>`.
    services: HashMap<TypeId, Box<dyn Any>>,
}

impl Overrides {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces `T`, usually a trait object: `set::<dyn Clock>(Arc::new(mock))`.
    pub fn set<T: ?Sized + 'static>(mut self, service: Arc<T>) -> Self {
        self.services
            .insert(TypeId::of::<Arc<T>>(), Box::new(service));
        self
    }

    /// The replacement of `T`, if one was set.
    pub fn get<T: ?Sized + 'static>(&self) -> Option<Arc<T>> {
        self.services
            .get(&TypeId::of::<Arc<T>>())
            .and_then(|service| service.downcast_ref::<Arc<T>>())
            .cloned()
    }
}

/// Implemented by the generated `Container`.
pub trait CompiledContainer: Sized {
    /// `Container::build_with`.
    fn build_with(
        env: &symfony_config::Environment,
        overrides: &Overrides,
    ) -> Result<Self, symfony_config::ConfigError>;

    /// `Container::definitions`.
    fn definitions() -> Vec<ServiceDefinition>;
}

/// The services tagged with a trait's name, highest priority first: the
/// value of a `Tagged<dyn Trait>` field.
pub struct Tagged<T: ?Sized> {
    services: Vec<Arc<T>>,
}

impl<T: ?Sized> Tagged<T> {
    /// Called by the generated container with the services already sorted.
    pub fn new(services: Vec<Arc<T>>) -> Self {
        Self { services }
    }

    pub fn iter(&self) -> std::slice::Iter<'_, Arc<T>> {
        self.services.iter()
    }

    pub fn len(&self) -> usize {
        self.services.len()
    }

    pub fn is_empty(&self) -> bool {
        self.services.is_empty()
    }
}

impl<T: ?Sized> Clone for Tagged<T> {
    fn clone(&self) -> Self {
        Self::new(self.services.clone())
    }
}

impl<'a, T: ?Sized> IntoIterator for &'a Tagged<T> {
    type Item = &'a Arc<T>;
    type IntoIter = std::slice::Iter<'a, Arc<T>>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

#[doc(hidden)]
pub mod __private {
    /// Named by the generated `Container::build`, which cannot assume the
    /// application depends on `symfony-config` itself.
    pub use symfony_config::{ConfigError, Environment, FromEnvironment};

    /// Implemented by `#[service]` for every `S`: bounding a dependency on
    /// it reports a non-service type with the service `S` that asks for it.
    #[diagnostic::on_unimplemented(
        message = "`{Self}` is not a service, so `{S}` cannot depend on it",
        label = "no `#[service]` provides `{Self}`",
        note = "add `#[service]` to `{Self}`, or remove this dependency from `{S}`"
    )]
    pub trait Injectable<S> {}

    /// Called by `#[service]` once per dependency: compiles only when `T` is a service.
    #[inline(always)]
    pub fn require<S, T: Injectable<S>>() {}
}
