//! Run by `symfony-container/tests/fixtures.rs` (US-3.5).

use std::sync::Arc;

use symfony_config::ConfigError;
use symfony_container_fixture_app::services::settings::{RequestSettings, SmtpSettings};
use symfony_container_fixture_app::{Container, environment, environment_with};

#[test]
fn values_are_converted_to_the_argument_type() {
    let container = Arc::new(Container::build(&environment()).unwrap());
    let settings = container.get::<SmtpSettings>();

    assert_eq!(settings.port, 2525_u16);
    assert!(settings.tls);
    assert_eq!(settings.url.uri().host(), Some("mail.example.com"));
    assert_eq!(settings.url.uri().port_u16(), Some(2525));
    assert_eq!(settings.sender, "noreply@example.com");
    assert_eq!(
        format!("{:?}", settings.url),
        "Url { scheme: \"smtp\", host: \"mail.example.com\", .. }"
    );
    let scope = container.request_scope();
    assert_eq!(scope.get::<RequestSettings>().port, 2525_u16);
}

#[test]
fn impossible_conversion_stops_startup_and_names_the_variable() {
    for (name, raw, reason) in [
        ("SMTP_PORT", "smtp", "invalid digit found in string"),
        ("SMTP_TLS", "maybe", "expected 1, 0, true, false, on, off, yes or no"),
        ("SMTP_URL", "mail.example.com", "expected an absolute URL such as https://example.com"),
    ] {
        let error = Container::build(&environment_with(&[(name, raw)])).err().unwrap();

        assert!(
            matches!(&error, ConfigError::Invalid { name: invalid, .. } if invalid == name),
            "{error:?}"
        );
        assert_eq!(
            error.to_string(),
            format!("environment variable {name} is invalid: {reason}")
        );
    }
}
