//! Run by `symfony-container/tests/fixtures.rs` (US-3.2).

use std::sync::Arc;

use symfony_container_fixture_app::{Container, environment};
use symfony_container_fixture_app::services::mail::{Mailer, Notifier, SmtpMailer};

#[test]
fn trait_argument_receives_the_as_alias_implementation() {
    let container = Arc::new(Container::build(&environment()).unwrap());
    let notifier = container.get::<Notifier>();

    assert_eq!(notifier.mailer.send("ada"), "smtp to ada");
    let smtp = Arc::as_ptr(&container.get::<SmtpMailer>()).cast::<()>();
    assert_eq!(Arc::as_ptr(&notifier.mailer).cast::<()>(), smtp);
    assert_eq!(Arc::as_ptr(&container.get::<dyn Mailer>()).cast::<()>(), smtp);
    let scope = container.request_scope();
    assert_eq!(Arc::as_ptr(&scope.get::<dyn Mailer>()).cast::<()>(), smtp);
}
