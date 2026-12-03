//! Run by `symfony-container/tests/fixtures.rs` (US-3.3).

use std::sync::Arc;

use symfony_container_fixture_app::{Container, environment};
use symfony_container_fixture_app::services::export::{Report, XmlExporter};

#[test]
fn tagged_collection_holds_tagged_services_by_descending_priority() {
    let container = Container::build(&environment()).unwrap();
    let report = container.get::<Report>();

    let formats: Vec<&str> = report.exporters.iter().map(|e| e.format()).collect();
    assert_eq!(formats, ["xml", "csv", "json"]);
    assert_eq!(
        Arc::as_ptr(report.exporters.iter().next().unwrap()).cast::<()>(),
        Arc::as_ptr(&container.get::<XmlExporter>()).cast::<()>()
    );
}

#[test]
fn tag_without_service_is_an_empty_collection() {
    let report = Container::build(&environment()).unwrap().get::<Report>();

    assert!(report.importers.is_empty());
}
