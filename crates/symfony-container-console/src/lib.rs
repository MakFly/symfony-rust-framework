//! The `debug:container` command (US-3.6, DEV-SFR-18).
//!
//! It lists what `Container::definitions()` describes: each service's id,
//! type, scope, tags, aliases and decoration. `--tag=<name>` keeps the
//! services with that tag, highest priority first. The command lives in
//! its own crate so the container runtime does not depend on the console.
//!
//! ```ignore
//! Application::new("app")
//!     .register(Arc::new(DebugContainerCommand::new(Container::definitions())))?
//!     .run_from_env()
//!     .await;
//! ```

use clap::{Arg, ArgMatches};
use symfony_console::{Command, CommandFuture};
use symfony_container::ServiceDefinition;
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::sync::Mutex;

/// `debug:container [--tag=<name>]`.
pub struct DebugContainerCommand {
    definitions: Vec<ServiceDefinition>,
    /// Commands are shared, so the output is behind a lock.
    output: Mutex<Box<dyn AsyncWrite + Send + Sync + Unpin>>,
}

impl DebugContainerCommand {
    /// Prints to the standard output.
    pub fn new(definitions: Vec<ServiceDefinition>) -> Self {
        Self::with_output(definitions, tokio::io::stdout())
    }

    /// Writes asynchronously, so a slow or full pipe does not block the executor.
    pub fn with_output(
        definitions: Vec<ServiceDefinition>,
        output: impl AsyncWrite + Send + Sync + Unpin + 'static,
    ) -> Self {
        Self {
            definitions,
            output: Mutex::new(Box::new(output)),
        }
    }
}

impl Command for DebugContainerCommand {
    fn definition(&self) -> clap::Command {
        clap::Command::new("debug:container")
            .about("Lists the services of the container: id, type, scope, tags, aliases and decorators")
            .arg(
                Arg::new("tag")
                    .long("tag")
                    .value_name("NAME")
                    .help("Lists only the services with this tag, highest priority first"),
            )
    }

    fn run(&self, args: ArgMatches) -> CommandFuture<'_> {
        let table = render(
            &self.definitions,
            args.get_one::<String>("tag").map(String::as_str),
        );
        Box::pin(async move {
            let mut output = self.output.lock().await;
            output.write_all(table.as_bytes()).await?;
            output.flush().await?;
            Ok(())
        })
    }
}

/// The table `debug:container` prints: every service sorted by id, or with
/// `tag`, the services with that tag by descending priority.
pub fn render(definitions: &[ServiceDefinition], tag: Option<&str>) -> String {
    let priority = |definition: &ServiceDefinition| {
        tag.and_then(|tag| definition.tags.iter().find(|t| t.name == tag))
            .map(|t| t.priority)
    };
    let mut listed: Vec<&ServiceDefinition> = definitions
        .iter()
        .filter(|definition| tag.is_none() || priority(definition).is_some())
        .collect();
    if let Some(tag) = tag
        && listed.is_empty()
    {
        return format!("No service is tagged \"{tag}\".\n");
    }
    listed.sort_by(|a, b| priority(b).cmp(&priority(a)).then(a.id.cmp(b.id)));
    let or_dash = |cell: String| {
        if cell.is_empty() {
            "-".to_owned()
        } else {
            cell
        }
    };
    let mut rows = vec![
        [
            "Service ID",
            "Type",
            "Scope",
            "Tags",
            "Aliases",
            "Decorates",
        ]
        .map(str::to_owned),
    ];
    for definition in listed {
        let tags: Vec<String> = definition
            .tags
            .iter()
            .map(|tag| format!("{} (priority {})", tag.name, tag.priority))
            .collect();
        let decorates = definition.decorates.as_ref().map_or_else(String::new, |d| {
            format!("{} (priority {})", d.decorated, d.priority)
        });
        rows.push([
            definition.id.to_owned(),
            definition.type_name.to_owned(),
            definition.scope.as_str().to_owned(),
            or_dash(tags.join(", ")),
            or_dash(definition.aliases.join(", ")),
            or_dash(decorates),
        ]);
    }
    let widths: Vec<usize> = (0..6)
        .map(|column| {
            rows.iter()
                .map(|row| row[column].chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    let mut table = String::new();
    for row in &rows {
        let line: Vec<String> = row
            .iter()
            .zip(&widths)
            .map(|(cell, width)| format!("{cell:<width$}"))
            .collect();
        table.push_str(line.join("  ").trim_end());
        table.push('\n');
    }
    table
}
