//! Compiled service container runtime: shared and request-scoped services resolved by type, trait aliases (US-3.1 and US-3.2, DEV-SFR-13 and DEV-SFR-14).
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

use std::sync::Arc;

pub use symfony_container_macros::{as_alias, service};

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
