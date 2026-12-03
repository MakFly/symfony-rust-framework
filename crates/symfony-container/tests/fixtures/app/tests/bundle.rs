//! Run by `symfony-container/tests/fixtures.rs` (US-3.7). The application
//! only lists the bundle in its `[dependencies]`: no registration code.

use symfony_container_fixture_app::services::audit::Stamp;
use symfony_container_fixture_app::{Container, environment};

use bundle::greeting::Greeter;
use bundle::handler::Dispatcher;

#[test]
fn bundle_services_are_wired_without_registration() {
    let container = Container::build(&environment()).unwrap();

    assert_eq!(container.get::<Greeter>().greet("Ada"), "[log] Hello, Ada");
    let handlers: Vec<&str> = container
        .get::<Dispatcher>()
        .handlers
        .iter()
        .map(|handler| handler.name())
        .collect();
    assert_eq!(handlers, ["audit", "stderr"]);
    assert_eq!(container.get::<Stamp>().clock.now(), 42);
}
