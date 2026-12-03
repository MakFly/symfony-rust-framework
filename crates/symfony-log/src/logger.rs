//! Channel loggers: `channels!` declares, the container injects, the
//! logging macros write.

/// The logger of one channel, the `monolog.logger.<channel>` service.
///
/// A `#[service]` receives it with `#[autowire(channel = "mailer")]`
/// (Symfony's `#[WithMonologChannel('mailer')]`); the channel must be
/// declared with [`channels!`](crate::channels) or the application does not
/// compile. It logs with the macros of this crate, which are `tracing`'s
/// with the channel added as the `channel` field:
///
/// ```ignore
/// #[service]
/// pub struct Mailer {
///     #[autowire(channel = "mailer")]
///     logger: Logger,
/// }
///
/// symfony::log::info!(self.logger, to = %address, "mail sent");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Logger {
    channel: &'static str,
}

impl Logger {
    /// The channel every line of this logger carries.
    pub fn channel(&self) -> &'static str {
        self.channel
    }
}

/// How the generated container builds the logger of a declared channel.
impl From<&'static str> for Logger {
    fn from(channel: &'static str) -> Self {
        Self { channel }
    }
}

/// Declares log channels (Symfony's `monolog.channels`), usually in
/// `config/packages/monolog.rs`: `symfony::log::channels!("mailer", "payment");`.
///
/// The application's build script reads the invocation from the sources,
/// so it must sit in a module of the crate (or of a provider crate),
/// written with string literals. A name has lowercase letters, digits and
/// `_`, and starts with a letter. The channel `app` is always declared.
#[macro_export]
macro_rules! channels {
    ($($name:literal),+ $(,)?) => {
        const _: &[&str] = &[$($name),+];
    };
}

/// `tracing::trace!` on the channel of a [`Logger`]:
/// `trace!(self.logger, user = 42, "message")`.
#[macro_export]
macro_rules! trace {
    ($logger:expr, $($rest:tt)+) => {
        $crate::__private::tracing::trace!(channel = $crate::Logger::channel(&$logger), $($rest)+)
    };
}

/// `tracing::debug!` on the channel of a [`Logger`]:
/// `debug!(self.logger, user = 42, "message")`.
#[macro_export]
macro_rules! debug {
    ($logger:expr, $($rest:tt)+) => {
        $crate::__private::tracing::debug!(channel = $crate::Logger::channel(&$logger), $($rest)+)
    };
}

/// `tracing::info!` on the channel of a [`Logger`]:
/// `info!(self.logger, user = 42, "message")`.
#[macro_export]
macro_rules! info {
    ($logger:expr, $($rest:tt)+) => {
        $crate::__private::tracing::info!(channel = $crate::Logger::channel(&$logger), $($rest)+)
    };
}

/// `tracing::warn!` on the channel of a [`Logger`]:
/// `warn!(self.logger, user = 42, "message")`.
#[macro_export]
macro_rules! warn {
    ($logger:expr, $($rest:tt)+) => {
        $crate::__private::tracing::warn!(channel = $crate::Logger::channel(&$logger), $($rest)+)
    };
}

/// `tracing::error!` on the channel of a [`Logger`]:
/// `error!(self.logger, user = 42, "message")`.
#[macro_export]
macro_rules! error {
    ($logger:expr, $($rest:tt)+) => {
        $crate::__private::tracing::error!(channel = $crate::Logger::channel(&$logger), $($rest)+)
    };
}
