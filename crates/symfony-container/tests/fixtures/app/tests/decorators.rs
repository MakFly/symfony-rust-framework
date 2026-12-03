//! Run by `symfony-container/tests/fixtures.rs` (US-3.4).

use std::sync::Arc;

use symfony_container_fixture_app::{Container, environment};
use symfony_container_fixture_app::services::transport::{
    LoggingTransport, Newsletter, RetryingTransport, SmtpTransport, Transport,
};

fn address<T: ?Sized>(service: &Arc<T>) -> *const () {
    Arc::as_ptr(service).cast()
}

#[test]
fn decorator_receives_the_original_and_replaces_it_everywhere() {
    let container = Arc::new(Container::build(&environment()).unwrap());
    let logging = container.get::<LoggingTransport>();

    assert_eq!(address(&logging.inner), address(&container.get::<SmtpTransport>()));
    let outermost = address(&container.get::<RetryingTransport>());
    assert_eq!(address(&container.get::<Newsletter>().transport), outermost);
    assert_eq!(address(&container.get::<dyn Transport>()), outermost);
    let scope = container.request_scope();
    assert_eq!(address(&scope.get::<dyn Transport>()), outermost);
}

#[test]
fn decorators_stack_by_priority() {
    let container = Container::build(&environment()).unwrap();
    let retrying = container.get::<RetryingTransport>();

    assert_eq!(
        address(&retrying.inner),
        address(&container.get::<LoggingTransport>())
    );
    assert_eq!(
        container.get::<Newsletter>().transport.deliver(),
        "retried(logged(smtp))"
    );
}
