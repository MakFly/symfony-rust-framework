//! Tagged services: every `Exporter` is tagged, `Importer` has none.

use symfony_container::{Tagged, autoconfigure_tag, service, tag};

#[autoconfigure_tag]
pub trait Exporter: Send + Sync {
    fn format(&self) -> &'static str;
}

#[service]
pub struct CsvExporter;

#[tag(priority = 10)]
impl Exporter for CsvExporter {
    fn format(&self) -> &'static str {
        "csv"
    }
}

/// Tagged by `#[autoconfigure_tag]` alone: priority 0.
#[service]
pub struct JsonExporter;

impl Exporter for JsonExporter {
    fn format(&self) -> &'static str {
        "json"
    }
}

#[service]
pub struct XmlExporter;

#[tag(priority = 20)]
impl Exporter for XmlExporter {
    fn format(&self) -> &'static str {
        "xml"
    }
}

#[autoconfigure_tag]
pub trait Importer: Send + Sync {}

#[service]
pub struct Report {
    pub exporters: Tagged<dyn Exporter>,
    pub importers: Tagged<dyn Importer>,
}
