//! Boots the application: container, router, log layer and console.

#[cfg(feature = "monolog")]
use std::env::VarError;
use std::process::ExitCode;
use std::sync::Arc;

use axum::Router;
use axum::extract::Request;
use axum::middleware::Next;
#[cfg(feature = "monolog")]
use axum::response::Response;
use symfony_clock::Clock;
#[cfg(any(feature = "monolog", feature = "profiler"))]
use symfony_config::AppEnv;
use symfony_config::{ConfigError, Environment};
use symfony_console::clap::{self, ArgMatches};
use symfony_console::{Application, Command, CommandFuture, Commands, ConsoleError, ServeCommand};
use symfony_container::{CompiledContainer, Overrides, Provide};
use symfony_container_console::DebugContainerCommand;
#[cfg(feature = "monolog")]
use symfony_log::{LogError, LogGuard, Monolog, Stream};
#[cfg(all(feature = "profiler", feature = "monolog"))]
use symfony_profiler::DebugLogLayer;
use symfony_routing::Routes;
use symfony_server::with_error_handling;
use tokio::io::AsyncWriteExt;
#[cfg(feature = "monolog")]
use tracing::Instrument;
#[cfg(feature = "monolog")]
use tracing::Subscriber;
#[cfg(feature = "monolog")]
use tracing_subscriber::Layer;
#[cfg(feature = "monolog")]
use tracing_subscriber::layer::SubscriberExt;
#[cfg(feature = "monolog")]
use tracing_subscriber::registry::LookupSpan;
#[cfg(feature = "profiler")]
use {
    std::path::PathBuf,
    symfony_profiler::{DataCollectors, DebugProfilerCommand, FileProfilerStorage, Profiler},
};
#[cfg(feature = "stopwatch")]
use {
    symfony_http_kernel::{EventDispatcher, Kernel as HttpKernel, Terminations},
    symfony_stopwatch::Stopwatch,
};

/// The services the `profiler` feature needs from the application's
/// container; every container without it.
#[cfg(feature = "profiler")]
pub trait ProfilerServices: Provide<DataCollectors> {}

#[cfg(feature = "profiler")]
impl<C: Provide<DataCollectors>> ProfilerServices for C {}

/// The services the `profiler` feature needs from the application's
/// container; every container without it.
#[cfg(not(feature = "profiler"))]
pub trait ProfilerServices {}

#[cfg(not(feature = "profiler"))]
impl<C> ProfilerServices for C {}

/// What the kernel needs from the application's generated `Container`.
#[cfg(not(feature = "stopwatch"))]
pub trait AppContainer:
    CompiledContainer
    + Provide<dyn Clock>
    + Provide<Commands>
    + ProfilerServices
    + Send
    + Sync
    + 'static
{
}

#[cfg(not(feature = "stopwatch"))]
impl<C> AppContainer for C where
    C: CompiledContainer
        + Provide<dyn Clock>
        + Provide<Commands>
        + ProfilerServices
        + Send
        + Sync
        + 'static
{
}

/// What the kernel needs from the application's generated `Container`.
#[cfg(feature = "stopwatch")]
pub trait AppContainer:
    CompiledContainer
    + Provide<dyn Clock>
    + Provide<Commands>
    + Provide<Stopwatch>
    + ProfilerServices
    + Send
    + Sync
    + 'static
{
}

#[cfg(feature = "stopwatch")]
impl<C> AppContainer for C where
    C: CompiledContainer
        + Provide<dyn Clock>
        + Provide<Commands>
        + Provide<Stopwatch>
        + ProfilerServices
        + Send
        + Sync
        + 'static
{
}

/// The booted application: its environment, container and router.
pub struct Kernel<C> {
    env: Environment,
    container: Arc<C>,
    router: Router,
    route_table: String,
    /// The debug HTTP kernel's pending `kernel.terminate` listeners, which
    /// `serve` waits for before returning.
    #[cfg(feature = "stopwatch")]
    terminations: Option<Terminations>,
    /// Where profiles are stored, read by `debug:profiler`.
    #[cfg(feature = "profiler")]
    profiles: Arc<FileProfilerStorage>,
    /// The profiler, in debug mode.
    #[cfg(feature = "profiler")]
    profiler: Option<Arc<Profiler>>,
}

impl<C: AppContainer> Kernel<C> {
    /// Boots with the process environment and the `.env` files of the
    /// current directory.
    pub fn boot(routes: Routes<Arc<C>>) -> Result<Self, ConfigError> {
        Self::boot_with(Environment::load(".")?, routes, &Overrides::new())
    }

    /// Boots with `env`, the services of `overrides` replacing the ones
    /// they name (Symfony's test container `set()`). Handlers receive the
    /// container as their state.
    pub fn boot_with(
        env: Environment,
        routes: Routes<Arc<C>>,
        overrides: &Overrides,
    ) -> Result<Self, ConfigError> {
        let container = Arc::new(C::build_with(&env, overrides)?);
        let route_table = routes.debug_router();
        // The Routing panel's matching logs list the application's routes.
        #[cfg(feature = "profiler")]
        let route_entries: Vec<symfony_web_profiler::RouteEntry> = routes
            .infos()
            .map(|info| symfony_web_profiler::RouteEntry {
                name: info.name.to_owned(),
                methods: info
                    .methods
                    .iter()
                    .map(|method| (*method).to_owned())
                    .collect(),
                path: info.path.to_owned(),
            })
            .collect();
        let router = with_error_handling(routes.with_state(Arc::clone(&container)), env.debug());
        #[cfg(feature = "profiler")]
        let profiles = Arc::new(FileProfilerStorage::new(profiler_dir(&env)));
        #[cfg(feature = "profiler")]
        let mut profiler = None;
        #[cfg(feature = "stopwatch")]
        let mut terminations = None;
        #[cfg(feature = "stopwatch")]
        let router = if env.debug() {
            let stopwatch: Arc<Stopwatch> = Provide::<Stopwatch>::provide(&*container);
            #[cfg_attr(not(feature = "profiler"), allow(unused_mut))]
            let mut dispatcher = EventDispatcher::new();
            #[cfg(feature = "profiler")]
            {
                let collectors: Arc<DataCollectors> =
                    Provide::<DataCollectors>::provide(&*container);
                let enabled = Arc::new(Profiler::new(
                    profiles.clone(),
                    collectors.iter().cloned().collect(),
                    Arc::clone(&stopwatch),
                    Provide::<dyn Clock>::provide(&*container),
                    env.app_env() != AppEnv::Test,
                ));
                dispatcher = enabled.subscribe(dispatcher);
                profiler = Some(enabled);
            }
            let kernel = HttpKernel::new(router, dispatcher).with_stopwatch(stopwatch);
            terminations = Some(kernel.terminations());
            // The profiler's own pages are served outside the kernel, so
            // they are not profiled (Symfony's controller disables the
            // profiler).
            #[cfg(feature = "profiler")]
            {
                symfony_web_profiler::WebProfiler::new(profiles.clone())
                    .with_routes(route_entries)
                    .with_app(
                        env.app_env().as_str(),
                        env.debug(),
                        env!("CARGO_PKG_VERSION"),
                    )
                    .router()
                    .fallback_service(kernel)
                    // The debug toolbar in each profiled HTML page.
                    .layer(axum::middleware::from_fn(
                        |request: Request, next: Next| async move {
                            let headers = request.headers().clone();
                            let response = next.run(request).await;
                            symfony_web_profiler::WebProfiler::inject_toolbar(&headers, response)
                                .await
                        },
                    ))
            }
            #[cfg(not(feature = "profiler"))]
            Router::new().fallback_service(kernel)
        } else {
            router
        };
        // An unmatched route's bare 404 becomes the 404 page (HTML for a
        // browser, a problem otherwise), outside the HTTP kernel so the
        // page can link the request's profile.
        let not_found = Arc::new(not_found_page(env.debug()));
        let router = router.layer(axum::middleware::from_fn(
            move |request: Request, next: Next| {
                let page = Arc::clone(&not_found);
                async move {
                    let method = request.method().clone();
                    let path = request.uri().path().to_owned();
                    let headers = request.headers().clone();
                    let response = next.run(request).await;
                    page.respond(&method, &path, &headers, response)
                }
            },
        ));
        // Outermost: the request span encloses the whole request, the
        // stopwatch kernel included.
        #[cfg(feature = "monolog")]
        let router = router.layer(axum::middleware::from_fn(request_span));
        Ok(Self {
            env,
            container,
            router,
            route_table,
            #[cfg(feature = "stopwatch")]
            terminations,
            #[cfg(feature = "profiler")]
            profiles,
            #[cfg(feature = "profiler")]
            profiler,
        })
    }

    pub fn environment(&self) -> &Environment {
        &self.env
    }

    pub fn container(&self) -> &Arc<C> {
        &self.container
    }

    /// The profiler, in debug mode only.
    #[cfg(feature = "profiler")]
    pub fn profiler(&self) -> Option<&Arc<Profiler>> {
        self.profiler.as_ref()
    }

    /// The application's routes behind the error handling of the server,
    /// in debug mode when `APP_DEBUG` is on. The test client drives it. In
    /// debug mode with the `stopwatch` feature, the HTTP kernel wraps them
    /// and times each request with the container's `Stopwatch`.
    pub fn router(&self) -> Router {
        self.router.clone()
    }

    /// The Monolog recipe of `APP_ENV`, writing to stderr:
    /// [`Monolog::dev`], [`Monolog::test`] or [`Monolog::prod`].
    #[cfg(feature = "monolog")]
    pub fn monolog(&self) -> Monolog {
        let stream = Stream::Stderr;
        match self.env.app_env() {
            AppEnv::Dev => Monolog::dev(stream),
            AppEnv::Test => Monolog::test(stream),
            AppEnv::Prod => Monolog::prod(stream),
        }
    }

    /// The layer of `monolog`, filtered by `LOG_LEVEL`, timestamped by the
    /// container's `dyn Clock`, and the guard that flushes its outputs
    /// when dropped. When the profiler runs (`profiler` feature, debug
    /// mode), it also keeps each request's records from `debug` up for
    /// the profile's `logger` collector, whatever `LOG_LEVEL` says.
    #[cfg(feature = "monolog")]
    pub fn log_layer<S>(
        &self,
        monolog: Monolog,
    ) -> Result<(Box<dyn Layer<S> + Send + Sync>, LogGuard), LogError>
    where
        S: Subscriber + for<'a> LookupSpan<'a>,
    {
        let filter = symfony_log::filter(|name| {
            self.env
                .get(name)
                .map(str::to_owned)
                .ok_or(VarError::NotPresent)
        })?;
        let clock: Arc<dyn Clock> = Provide::<dyn Clock>::provide(&*self.container);
        #[cfg(feature = "profiler")]
        if self.profiler.is_some() {
            use tracing_subscriber::filter::LevelFilter;
            let (layer, guard) = monolog.layer(filter, Arc::clone(&clock))?;
            let debug = DebugLogLayer::new(clock).with_filter(LevelFilter::DEBUG);
            return Ok((layer.and_then(debug).boxed(), guard));
        }
        monolog.layer(filter, clock)
    }

    /// `serve`, waiting for the debug kernel's `kernel.terminate`
    /// listeners (profile writes) before it returns.
    fn serve_command(&self) -> ServeCommand {
        let serve = ServeCommand::new(self.router(), Vec::new());
        #[cfg(feature = "stopwatch")]
        if let Some(terminations) = self.terminations.clone() {
            return serve.with_drain(move || {
                let terminations = terminations.clone();
                Box::pin(async move { terminations.wait().await })
            });
        }
        serve
    }

    /// The console: `serve`, `debug:container`, `debug:router` and every
    /// service tagged `Command`.
    pub fn console(&self) -> Result<Application, ConsoleError> {
        let commands: Arc<Commands> = Provide::<Commands>::provide(&*self.container);
        let mut application = Application::new("console")
            .register(Arc::new(self.serve_command()))?
            .register(Arc::new(DebugContainerCommand::new(C::definitions())))?
            .register(Arc::new(DebugRouterCommand::new(self.route_table.clone())))?;
        #[cfg(feature = "profiler")]
        {
            application =
                application.register(Arc::new(DebugProfilerCommand::new(self.profiles.clone())))?;
        }
        for command in commands.iter() {
            application = application.register(Arc::clone(command))?;
        }
        Ok(application)
    }
}

/// The framework's 404 page, or the application's own
/// `templates/error404.html` when it has one (Symfony's
/// `templates/bundles/TwigBundle/Exception/error404.html.twig`).
fn not_found_page(debug: bool) -> symfony_error::NotFoundPage {
    let page = symfony_error::NotFoundPage::new(debug);
    match std::fs::read_to_string("templates/error404.html") {
        Ok(html) => page.with_custom(html),
        Err(_) => page,
    }
}

/// `$APP_CACHE_DIR/<env>/profiler`, else `var/cache/<env>/profiler`, as
/// Symfony's `MicroKernelTrait::getCacheDir()` and `framework.profiler.dsn`.
#[cfg(feature = "profiler")]
fn profiler_dir(env: &Environment) -> PathBuf {
    PathBuf::from(env.get("APP_CACHE_DIR").unwrap_or("var/cache"))
        .join(env.app_env().as_str())
        .join("profiler")
}

/// Runs each request in its own [`symfony_log::request_span`]: the log
/// layer keeps per-request state (`fingers_crossed` buffers, request ids)
/// on it.
#[cfg(feature = "monolog")]
async fn request_span(request: Request, next: Next) -> Response {
    next.run(request)
        .instrument(symfony_log::request_span())
        .await
}

/// The application's `main`: boots the kernel from the environment, logs
/// through [`Kernel::log_layer`] with the recipe of `APP_ENV`
/// ([`Kernel::monolog`], to stderr), and runs the command named on the
/// command line.
///
/// Logs go through non-blocking queues, so a slow or stopped reader of
/// stderr never blocks a request: a full queue drops new lines. The queues
/// are flushed when `run` returns, waiting at most about 1.1 s; lines
/// still queued after that are lost.
pub fn run<C: AppContainer>(routes: Routes<Arc<C>>) -> ExitCode {
    // Dropped when `run` returns, after the runtime: flushes the queues.
    #[cfg(feature = "monolog")]
    let mut _log_guard = None;
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("cannot start the runtime: {error}");
            return ExitCode::FAILURE;
        }
    };
    runtime.block_on(async {
        let kernel = match Kernel::<C>::boot(routes) {
            Ok(kernel) => kernel,
            Err(error) => {
                eprintln!("{error}");
                return ExitCode::FAILURE;
            }
        };
        #[cfg(feature = "monolog")]
        {
            let subscriber = match kernel.log_layer(kernel.monolog()) {
                Ok((layer, guard)) => {
                    _log_guard = Some(guard);
                    tracing_subscriber::registry().with(layer)
                }
                Err(error) => {
                    eprintln!("{error}");
                    return ExitCode::FAILURE;
                }
            };
            if tracing::subscriber::set_global_default(subscriber).is_err() {
                eprintln!("a global tracing subscriber is already installed");
                return ExitCode::FAILURE;
            }
        }
        match kernel.console() {
            Ok(console) => console.run_from_env().await,
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        }
    })
}

/// `debug:router`: lists the routes with their name, methods, path and
/// handler.
pub struct DebugRouterCommand {
    table: String,
}

impl DebugRouterCommand {
    /// `table` is `Routes::debug_router()`.
    pub fn new(table: String) -> Self {
        Self { table }
    }
}

impl Command for DebugRouterCommand {
    fn definition(&self) -> clap::Command {
        clap::Command::new("debug:router")
            .about("Lists the routes: name, methods, path and handler")
    }

    fn run(&self, _: ArgMatches) -> CommandFuture<'_> {
        Box::pin(async move {
            let mut output = tokio::io::stdout();
            output.write_all(self.table.as_bytes()).await?;
            output.flush().await?;
            Ok(())
        })
    }
}
