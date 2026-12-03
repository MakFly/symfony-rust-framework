//! Compiled service container runtime: shared and request-scoped services resolved by type, trait aliases, tagged services, decorators (US-3.1 to US-3.4, DEV-SFR-13 to DEV-SFR-16).
//!
//! Declare services with [`service`]; the application's build script
//! (`symfony_container_codegen::generate_container`) generates a `Container`
//! holding every shared service and a `RequestScope` building request-scoped
//! services once per scope. Both resolve a service by type with `get::<T>()`,
//! which only compiles when `T` is a service they provide ([`Provide`]).
//!
//! ```ignore
//! let container = std::sync::Arc::new(Container::build());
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

use std::sync::Arc;

pub use symfony_container_macros::{as_alias, autoconfigure_tag, decorates, service, tag};

/// Implemented by `#[service]`: how the container builds the service from
/// its dependencies.
pub trait Service: Send + Sync + 'static {
    /// The field types, in declaration order.
    type Deps;

    fn build(deps: Self::Deps) -> Self;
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
