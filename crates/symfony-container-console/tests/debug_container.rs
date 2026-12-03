use std::io::{self, Write};
use std::sync::{Arc, Mutex};

use symfony_console::Application;
use symfony_container::{Decoration, Scope, ServiceDefinition, Tag};
use symfony_container_console::DebugContainerCommand;

/// What `Container::definitions()` returns for a small application.
fn definitions() -> Vec<ServiceDefinition> {
    let service = |id: &'static str, type_name: &'static str| ServiceDefinition {
        id,
        type_name,
        scope: Scope::Shared,
        tags: Vec::new(),
        aliases: Vec::new(),
        decorates: None,
    };
    vec![
        ServiceDefinition {
            tags: vec![Tag {
                name: "Exporter",
                priority: 10,
            }],
            ..service("CsvExporter", "app::export::CsvExporter")
        },
        ServiceDefinition {
            tags: vec![Tag {
                name: "Exporter",
                priority: 20,
            }],
            ..service("XmlExporter", "app::export::XmlExporter")
        },
        ServiceDefinition {
            aliases: vec!["dyn Transport"],
            decorates: Some(Decoration {
                decorated: "dyn Transport",
                priority: 10,
            }),
            ..service("LoggingTransport", "app::transport::LoggingTransport")
        },
        ServiceDefinition {
            scope: Scope::Request,
            ..service("Session", "app::http::Session")
        },
        service("Logger", "bundle::log::Logger"),
    ]
}

#[derive(Clone, Default)]
struct Output(Arc<Mutex<Vec<u8>>>);

impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Runs `console <args>` with the command registered; returns what it printed.
async fn run(args: &[&str]) -> String {
    let output = Output::default();
    Application::new("console")
        .register(DebugContainerCommand::with_output(
            definitions(),
            output.clone(),
        ))
        .unwrap()
        .run(["console"].iter().chain(args))
        .await
        .unwrap();
    String::from_utf8(output.0.lock().unwrap().clone()).unwrap()
}

#[tokio::test]
async fn lists_id_type_scope_tags_aliases_and_decorators() {
    assert_eq!(
        run(&["debug:container"]).await,
        "\
Service ID        Type                              Scope    Tags                    Aliases        Decorates
CsvExporter       app::export::CsvExporter          shared   Exporter (priority 10)  -              -
Logger            bundle::log::Logger               shared   -                       -              -
LoggingTransport  app::transport::LoggingTransport  shared   -                       dyn Transport  dyn Transport (priority 10)
Session           app::http::Session                request  -                       -              -
XmlExporter       app::export::XmlExporter          shared   Exporter (priority 20)  -              -
"
    );
}

#[tokio::test]
async fn tag_option_filters_on_a_tag() {
    assert_eq!(
        run(&["debug:container", "--tag=Exporter"]).await,
        "\
Service ID   Type                      Scope   Tags                    Aliases  Decorates
XmlExporter  app::export::XmlExporter  shared  Exporter (priority 20)  -        -
CsvExporter  app::export::CsvExporter  shared  Exporter (priority 10)  -        -
"
    );
    assert_eq!(
        run(&["debug:container", "--tag", "Importer"]).await,
        "No service is tagged \"Importer\".\n"
    );
}
