//! Run by `symfony-container/tests/fixtures.rs`.

use std::sync::Arc;

use bundle::greeting::Greeter;
use bundle::log::Logger;
use symfony_container_fixture_app::{Container, environment};
use symfony_container_fixture_app::services::{Greeting, Welcome};
use symfony_container_fixture_app::services::request::{Handler, RequestContext};

#[test]
fn services_are_shared_by_default() {
    let container = Arc::new(Container::build(&environment()).unwrap());
    let welcome = container.get::<Welcome>();

    assert_eq!(welcome.welcome("Ada"), "[log] Hello, Ada");
    assert!(Arc::ptr_eq(&welcome, &container.get::<Welcome>()));
    assert!(Arc::ptr_eq(&welcome.greeter, &container.get::<Greeter>()));
    assert!(Arc::ptr_eq(&welcome.logger, welcome.greeter.logger()));
    assert!(Arc::ptr_eq(&welcome.logger, &container.get::<Logger>()));
    let (first, second) = (container.request_scope(), container.request_scope());
    assert!(Arc::ptr_eq(&first.get::<Welcome>(), &second.get::<Welcome>()));
    assert!(Arc::ptr_eq(&first.get::<Handler>().welcome, &welcome));
}

#[test]
fn request_scoped_service_is_built_once_per_scope() {
    let container = Arc::new(Container::build(&environment()).unwrap());
    let (first, second) = (container.request_scope(), container.request_scope());

    let handler = first.get::<Handler>();
    assert!(Arc::ptr_eq(&handler, &first.get::<Handler>()));
    assert!(Arc::ptr_eq(&handler.context, &first.get::<RequestContext>()));
    assert!(!Arc::ptr_eq(&handler, &second.get::<Handler>()));
    assert!(!Arc::ptr_eq(
        &first.get::<RequestContext>(),
        &second.get::<RequestContext>()
    ));
    assert!(Arc::ptr_eq(&handler.context.logger, &container.get::<Logger>()));
}

#[test]
fn trait_object_is_resolved_by_get() {
    let container = Container::build(&environment()).unwrap();
    let greeting = container.get::<dyn Greeting>();

    assert_eq!(greeting.hello(), "[log] Hello, you");
}
