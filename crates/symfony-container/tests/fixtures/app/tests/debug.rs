//! Run by `symfony-container/tests/fixtures.rs` (US-3.6 and US-3.7).

use symfony_container::{Decoration, Scope, ServiceDefinition, Tag};
use symfony_container_fixture_app::Container;

fn definition(id: &str) -> ServiceDefinition {
    Container::definitions()
        .into_iter()
        .find(|definition| definition.id == id)
        .unwrap_or_else(|| panic!("no definition for {id}"))
}

#[test]
fn definitions_describe_type_scope_tags_aliases_and_decorators() {
    let ids: Vec<&str> = Container::definitions().iter().map(|d| d.id).collect();
    let mut sorted = ids.clone();
    sorted.sort();
    assert_eq!(ids, sorted);

    assert_eq!(
        definition("CsvExporter"),
        ServiceDefinition {
            id: "CsvExporter",
            type_name: "symfony_container_fixture_app::services::export::CsvExporter",
            scope: Scope::Shared,
            tags: vec![Tag { name: "Exporter", priority: 10 }],
            aliases: vec![],
            decorates: None,
        }
    );
    assert_eq!(definition("SmtpMailer").aliases, ["dyn Mailer"]);
    assert_eq!(definition("RetryingTransport").aliases, ["dyn Transport"]);
    assert_eq!(
        definition("LoggingTransport").decorates,
        Some(Decoration { decorated: "dyn Transport", priority: 10 })
    );
    assert_eq!(definition("Handler").scope, Scope::Request);
}

#[test]
fn bundle_services_appear_in_debug_container() {
    assert_eq!(definition("Logger").type_name, "bundle::log::Logger");
    assert_eq!(
        definition("StderrHandler").tags,
        [Tag { name: "Handler", priority: 0 }]
    );
    assert_eq!(definition("SystemClock").aliases, ["dyn Clock"]);
    assert_eq!(
        definition("AuditHandler").tags,
        [Tag { name: "Handler", priority: 5 }]
    );
}
