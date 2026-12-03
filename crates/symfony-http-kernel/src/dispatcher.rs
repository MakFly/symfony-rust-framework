use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;

use symfony_stopwatch::Stopwatch;

/// The future a listener returns.
pub type BoxFuture<'a> = Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

/// A value that listeners can observe through an [`EventDispatcher`].
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not an event",
    label = "a listener must take `&mut E` where `E` implements `Event`",
    note = "listen to a kernel event such as `KernelRequest`, or implement `symfony_http_kernel::Event` for `{Self}`"
)]
pub trait Event: Send + 'static {
    /// Once true, the remaining listeners are skipped, as Symfony's
    /// `StoppableEventInterface`.
    fn is_propagation_stopped(&self) -> bool {
        false
    }
}

/// A listener of one event type. `#[listener]` implements it for an
/// `async fn`; implement it by hand for a listener that holds state.
pub trait Listener: Send + Sync + 'static {
    type Event: Event;
    /// Higher runs first; equal priorities run in registration order.
    const PRIORITY: i32 = 0;

    fn handle<'a>(&'a self, event: &'a mut Self::Event) -> BoxFuture<'a>;
}

trait Handler<E>: Send + Sync {
    fn call<'a>(&'a self, event: &'a mut E) -> BoxFuture<'a>;
}

impl<L: Listener> Handler<L::Event> for L {
    fn call<'a>(&'a self, event: &'a mut L::Event) -> BoxFuture<'a> {
        self.handle(event)
    }
}

struct Registered<E> {
    priority: i32,
    /// The listener's type, the event name its stopwatch timing gets.
    name: &'static str,
    handler: Box<dyn Handler<E>>,
}

/// Holds the listeners of every event type, sorted by descending priority.
#[derive(Default)]
pub struct EventDispatcher {
    listeners: HashMap<TypeId, Box<dyn Any + Send + Sync>>,
}

impl EventDispatcher {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `listener` after the listeners of the same priority.
    pub fn listen<L: Listener>(mut self, listener: L) -> Self {
        let registered = self
            .listeners
            .entry(TypeId::of::<L::Event>())
            .or_insert_with(|| Box::new(Vec::<Registered<L::Event>>::new()))
            .downcast_mut::<Vec<Registered<L::Event>>>()
            .expect("listeners are stored under the TypeId of their event");
        let position = registered.partition_point(|entry| entry.priority >= L::PRIORITY);
        registered.insert(
            position,
            Registered {
                priority: L::PRIORITY,
                name: std::any::type_name::<L>(),
                handler: Box::new(listener),
            },
        );
        self
    }

    pub fn has_listeners<E: Event>(&self) -> bool {
        !self.registered::<E>().is_empty()
    }

    /// Runs the listeners of `E` one after the other, by descending priority,
    /// until one stops the propagation.
    pub async fn dispatch<E: Event>(&self, event: &mut E) {
        for entry in self.registered::<E>() {
            if event.is_propagation_stopped() {
                break;
            }
            entry.handler.call(event).await;
        }
    }

    /// [`EventDispatcher::dispatch`] timed by `stopwatch`, as Symfony's
    /// `TraceableEventDispatcher`: the dispatch is the event `name`
    /// (category `section`), each listener an event named after its type
    /// (category `event_listener`).
    pub(crate) async fn dispatch_timed<E: Event>(
        &self,
        event: &mut E,
        name: &str,
        stopwatch: Option<&Stopwatch>,
    ) {
        let Some(stopwatch) = stopwatch else {
            return self.dispatch(event).await;
        };
        let dispatch = stopwatch.start(name, "section");
        for entry in self.registered::<E>() {
            if event.is_propagation_stopped() {
                break;
            }
            let listener = stopwatch.start(entry.name, "event_listener");
            entry.handler.call(event).await;
            // Started just above: stopping cannot fail.
            let _ = listener.stop();
        }
        let _ = dispatch.stop();
    }

    fn registered<E: Event>(&self) -> &[Registered<E>] {
        self.listeners
            .get(&TypeId::of::<E>())
            .and_then(|registered| registered.downcast_ref::<Vec<Registered<E>>>())
            .map_or(&[], Vec::as_slice)
    }
}
