//! The profiler and the kernel listeners that drive it.

use std::collections::BTreeMap;
use std::io;
use std::marker::PhantomData;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::ConnectInfo;
use axum::http::{HeaderName, HeaderValue, request, response};
use symfony_clock::Clock;
use symfony_http_kernel::{
    BoxFuture, EventDispatcher, KernelError, KernelException, KernelRequest, KernelResponse,
    KernelTerminate, Listener, StopwatchToken,
};
use symfony_routing::RouteRecorder;
use symfony_stopwatch::{Stopwatch, StopwatchEvent};
use tokio::sync::watch;

use crate::logs::RequestLogs;
use crate::storage::TOKEN_LEN;
use crate::{Collect, DataCollector, Profile, ProfileSummary, ProfilerStorage};

/// The response header carrying the profile's token.
const DEBUG_TOKEN: HeaderName = HeaderName::from_static("x-debug-token");

/// Profiles requests: Symfony's `Profiler`. See the crate documentation.
pub struct Profiler {
    storage: Arc<dyn ProfilerStorage>,
    collectors: Vec<Arc<dyn DataCollector>>,
    stopwatch: Arc<Stopwatch>,
    clock: Arc<dyn Clock>,
    collect: bool,
}

/// In a request's extensions, has a profiler built with `collect` off
/// profile it: what the test client's `enable_profiler()` adds.
#[derive(Clone, Copy, Debug, Default)]
pub struct EnableProfiler;

/// In a profiled response's extensions: resolves to its profile once the
/// request is over and the profile collected.
#[derive(Clone, Debug)]
pub struct ProfileHandle(watch::Receiver<Option<Arc<Profile>>>);

impl ProfileHandle {
    /// The profile, once collected; `None` if it never will be (the
    /// response was dropped outside a runtime, so `kernel.terminate` never
    /// ran).
    pub async fn profile(mut self) -> Option<Profile> {
        let profile = self.0.wait_for(Option::is_some).await.ok()?;
        profile.as_deref().cloned()
    }
}

impl Profiler {
    /// `collect` off profiles only the requests carrying [`EnableProfiler`]
    /// (Symfony's `framework.profiler.collect`, off in the `test`
    /// environment). `stopwatch` is the one the kernel times requests with.
    pub fn new(
        storage: Arc<dyn ProfilerStorage>,
        collectors: Vec<Arc<dyn DataCollector>>,
        stopwatch: Arc<Stopwatch>,
        clock: Arc<dyn Clock>,
        collect: bool,
    ) -> Self {
        Self {
            storage,
            collectors,
            stopwatch,
            clock,
            collect,
        }
    }

    /// Registers the [`ProfilerListener`] on `dispatcher`, which must be
    /// the dispatcher of a kernel timing requests with this profiler's
    /// stopwatch ([`symfony_http_kernel::Kernel::with_stopwatch`]).
    pub fn subscribe(self: &Arc<Self>, dispatcher: EventDispatcher) -> EventDispatcher {
        dispatcher
            .listen(ProfilerListener::<KernelRequest>::new(self))
            .listen(ProfilerListener::<KernelException>::new(self))
            .listen(ProfilerListener::<KernelResponse>::new(self))
            .listen(ProfilerListener::<KernelTerminate>::new(self))
    }

    /// The stored profile of `token` (Symfony's `loadProfile`).
    pub async fn load_profile(&self, token: &str) -> io::Result<Option<Profile>> {
        let storage = Arc::clone(&self.storage);
        let token = token.to_owned();
        blocking(move || storage.read(&token)).await
    }

    /// The latest `limit` stored profiles, newest first (Symfony's `find`).
    pub async fn find(&self, limit: usize) -> io::Result<Vec<ProfileSummary>> {
        let storage = Arc::clone(&self.storage);
        blocking(move || storage.find(limit)).await
    }

    /// Resets every collector (Symfony's `reset`).
    pub fn reset(&self) {
        for collector in &self.collectors {
            collector.reset();
        }
    }

    fn profile(&self, token: String, collect: &Collect<'_>) -> Profile {
        let mut collectors = BTreeMap::new();
        for collector in &self.collectors {
            match collector.collect(collect) {
                Ok(data) => {
                    collectors.insert(collector.name().to_owned(), data);
                }
                Err(error) => tracing::error!(
                    profiler.token = %token,
                    profiler.collector = collector.name(),
                    %error,
                    "a data collector failed",
                ),
            }
        }
        let request = collect.request();
        Profile {
            token,
            parent: None,
            ip: request
                .extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|ConnectInfo(address)| address.ip().to_string()),
            method: request.method.to_string(),
            url: absolute_url(request),
            time: self
                .clock
                .now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            status_code: collect.response().status.as_u16(),
            collectors,
        }
    }

    /// Collects the request's profile and writes it; a write failure is
    /// logged.
    async fn finish(
        &self,
        pending: &Pending,
        request: &request::Parts,
        response: &response::Parts,
    ) {
        let Some(token) = pending.0.token.get() else {
            return;
        };
        let events: Vec<StopwatchEvent> = request
            .extensions
            .get::<StopwatchToken>()
            .map(|section| self.stopwatch.section_events(section.as_str()))
            .unwrap_or_default();
        let exception = lock(&pending.0.exception).take();
        let collect = Collect {
            token,
            start_time: pending.0.start_time,
            request,
            response,
            exception: exception.as_ref(),
            events: &events,
        };
        let profile = Arc::new(self.profile(token.clone(), &collect));
        let storage = Arc::clone(&self.storage);
        let written = Arc::clone(&profile);
        if let Err(error) = blocking(move || storage.write(&written)).await {
            tracing::error!(profiler.token = %token, %error, "the profile could not be saved");
        }
        if let Some(sender) = lock(&pending.0.sender).take() {
            sender.send_replace(Some(profile));
        }
    }
}

/// Runs blocking I/O on Tokio's blocking pool.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|error| Err(io::Error::other(error)))
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// A new token: 6 random hexadecimal digits, as in Symfony.
fn new_token() -> String {
    let mut token = uuid::Uuid::new_v4().simple().to_string();
    token.truncate(TOKEN_LEN);
    token
}

/// What the listeners keep about a profiled request, in its extensions.
#[derive(Clone)]
struct Pending(Arc<PendingState>);

struct PendingState {
    start_time: SystemTime,
    exception: Mutex<Option<KernelError>>,
    /// Set at `kernel.response`.
    token: OnceLock<String>,
    sender: Mutex<Option<watch::Sender<Option<Arc<Profile>>>>>,
}

/// Symfony's `ProfilerListener`, one per kernel event:
/// - `kernel.request` (first): picks the requests to profile;
/// - `kernel.exception` (first): keeps the controller's error;
/// - `kernel.response` (priority -100): sets `X-Debug-Token`;
/// - `kernel.terminate` (priority -1024): collects and saves the profile.
pub struct ProfilerListener<E> {
    profiler: Arc<Profiler>,
    event: PhantomData<fn(E)>,
}

impl<E> ProfilerListener<E> {
    fn new(profiler: &Arc<Profiler>) -> Self {
        Self {
            profiler: Arc::clone(profiler),
            event: PhantomData,
        }
    }
}

impl Listener for ProfilerListener<KernelRequest> {
    type Event = KernelRequest;
    /// First, so a request another listener answers is profiled too.
    const PRIORITY: i32 = i32::MAX;

    fn handle<'a>(&'a self, event: &'a mut KernelRequest) -> BoxFuture<'a> {
        Box::pin(async move {
            let extensions = event.request_mut().extensions_mut();
            if !self.profiler.collect && extensions.get::<EnableProfiler>().is_none() {
                return;
            }
            // Filled by the router before the handler runs.
            extensions.insert(RouteRecorder::default());
            // Inside the request span: the records the debug logger keeps.
            if let Some(logs) = RequestLogs::current() {
                extensions.insert(logs);
            }
            extensions.insert(Pending(Arc::new(PendingState {
                start_time: self.profiler.clock.now(),
                exception: Mutex::new(None),
                token: OnceLock::new(),
                sender: Mutex::new(None),
            })));
        })
    }
}

impl Listener for ProfilerListener<KernelException> {
    type Event = KernelException;
    /// First: a listener that sets a response stops the propagation, and
    /// the error must be recorded before.
    const PRIORITY: i32 = i32::MAX;

    fn handle<'a>(&'a self, event: &'a mut KernelException) -> BoxFuture<'a> {
        Box::pin(async move {
            if let Some(pending) = event.request().extensions.get::<Pending>() {
                *lock(&pending.0.exception) = Some(event.error().clone());
            }
        })
    }
}

impl Listener for ProfilerListener<KernelResponse> {
    type Event = KernelResponse;
    const PRIORITY: i32 = -100;

    fn handle<'a>(&'a self, event: &'a mut KernelResponse) -> BoxFuture<'a> {
        Box::pin(async move {
            let Some(pending) = event.request().extensions.get::<Pending>().cloned() else {
                return;
            };
            let token = new_token();
            let (sender, receiver) = watch::channel(None);
            let response = event.response_mut();
            if let Ok(value) = HeaderValue::from_str(&token) {
                response.headers_mut().insert(DEBUG_TOKEN, value);
            }
            response.extensions_mut().insert(ProfileHandle(receiver));
            *lock(&pending.0.sender) = Some(sender);
            let _ = pending.0.token.set(token);
        })
    }
}

impl Listener for ProfilerListener<KernelTerminate> {
    type Event = KernelTerminate;
    const PRIORITY: i32 = -1024;

    fn handle<'a>(&'a self, event: &'a mut KernelTerminate) -> BoxFuture<'a> {
        Box::pin(async move {
            if let Some(pending) = event.request().extensions.get::<Pending>() {
                self.profiler
                    .finish(pending, event.request(), event.response())
                    .await;
            }
        })
    }
}

/// The request's absolute URL, as Symfony's `Request::getUri()`: a server
/// request's URI is only its path and query, the host comes from `Host`.
fn absolute_url(request: &request::Parts) -> String {
    if request.uri.authority().is_some() {
        return request.uri.to_string();
    }
    let host = request
        .headers
        .get(axum::http::header::HOST)
        .and_then(|host| host.to_str().ok());
    let path = request
        .uri
        .path_and_query()
        .map_or("/", |path| path.as_str());
    match host {
        Some(host) => format!("http://{host}{path}"),
        None => path.to_owned(),
    }
}
