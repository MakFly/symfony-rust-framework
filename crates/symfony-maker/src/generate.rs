//! What each command writes: the templates and the lines registering them.
//! The generated code names the framework through the `symfony` facade, as
//! an application depends on it alone.

use std::path::Path;

use crate::naming::{Field, Names};
use crate::source::Changes;
use crate::{MakeError, Report};

/// `make:controller`: `src/Controller/<name>.rs` with `GET /<name>`, its
/// module declared in `src/Controller/mod.rs` and its handler listed in
/// `config/routes.rs`. A `Controller` suffix is dropped, as the module
/// names say what they hold: `ProductController` gives `product`.
pub fn make_controller(project: &Path, name: &str) -> Result<Report, MakeError> {
    let name = name.trim();
    let trimmed = name
        .strip_suffix("Controller")
        .or_else(|| name.strip_suffix("_controller"))
        .filter(|rest| !rest.is_empty())
        .unwrap_or(name);
    let Names { snake, pascal } = Names::parse(trimmed)?;
    let file = format!("src/Controller/{snake}.rs");
    let path = format!("/{}", snake.replace('_', "-"));
    let handler = format!("controller::{snake}::index");

    let mut changes = Changes::new(project);
    changes.create(
        &file,
        format!(
            r#"use std::sync::Arc;

use symfony::axum::extract::State;
use symfony::routing::route;

use crate::kernel::Container;

/// A service is `container.get::<T>()`.
#[route(GET, "{path}", name = "{snake}_index")]
pub async fn index(State(_container): State<Arc<Container>>) -> String {{
    "{pascal}::index".to_owned()
}}
"#
        ),
    )?;
    changes.declare("src/Controller/mod.rs", &[format!("pub mod {snake};")])?;
    changes.route("config/routes.rs", &handler)?;
    changes.write(format!("GET {path} is served by {handler}."))
}

/// `make:service`: a `#[service]` struct in `src/Service/<name>.rs`,
/// declared and re-exported by `src/Service/mod.rs`.
pub fn make_service(project: &Path, name: &str) -> Result<Report, MakeError> {
    let Names { snake, pascal } = Names::parse(name)?;
    let file = format!("src/Service/{snake}.rs");

    let mut changes = Changes::new(project);
    changes.create(
        &file,
        format!(
            r#"use symfony::container::service;

/// Built once by the container. A field is injected: `Arc<T>` for another
/// service, `#[autowire(param = "...")]` for a parameter of
/// `config/services.rs`, `#[autowire(default)]` for its own state.
#[service]
pub struct {pascal};

impl {pascal} {{}}
"#
        ),
    )?;
    changes.declare(
        "src/Service/mod.rs",
        &[
            format!("pub mod {snake};"),
            format!("pub use {snake}::{pascal};"),
        ],
    )?;
    changes.write(format!(
        "Inject it with a field `Arc<{pascal}>`, or get it with `container.get::<{pascal}>()`."
    ))
}

/// `make:entity`: the entity in `src/Entity/<name>.rs`, an `id: u64` and
/// `fields`, and its repository in `src/Repository/<name>_repository.rs`,
/// both declared and re-exported by their `mod.rs`.
///
/// The repository keeps the entities in memory until the persistence
/// component brings `#[entity]` and `Repository<T>`.
pub fn make_entity(project: &Path, name: &str, fields: &[String]) -> Result<Report, MakeError> {
    let Names { snake, pascal } = Names::parse(name)?;
    let fields = fields
        .iter()
        .map(|field| Field::parse(field))
        .collect::<Result<Vec<_>, _>>()?;
    let field_lines: String = fields
        .iter()
        .map(|Field { name, ty }| format!("    pub {name}: {ty},\n"))
        .collect();

    let mut changes = Changes::new(project);
    changes.create(
        &format!("src/Entity/{snake}.rs"),
        format!(
            r#"/// Plain data, kept by `{pascal}Repository`.
#[derive(Debug, Clone)]
pub struct {pascal} {{
    pub id: u64,
{field_lines}}}
"#
        ),
    )?;
    changes.create(
        &format!("src/Repository/{snake}_repository.rs"),
        format!(
            r#"use std::collections::BTreeMap;
use std::sync::{{Mutex, MutexGuard, PoisonError}};

use symfony::container::service;

use crate::entity::{pascal};

/// The `{pascal}` entities, in memory: they last as long as the process.
#[service]
pub struct {pascal}Repository {{
    #[autowire(default)]
    rows: Mutex<BTreeMap<u64, {pascal}>>,
}}

impl {pascal}Repository {{
    pub fn find(&self, id: u64) -> Option<{pascal}> {{
        self.rows().get(&id).cloned()
    }}

    pub fn find_all(&self) -> Vec<{pascal}> {{
        self.rows().values().cloned().collect()
    }}

    /// The id the next new entity can take.
    pub fn next_id(&self) -> u64 {{
        self.rows().keys().next_back().map_or(1, |id| id + 1)
    }}

    /// Inserts the entity, or replaces the one with the same id.
    pub fn save(&self, entity: {pascal}) {{
        self.rows().insert(entity.id, entity);
    }}

    pub fn remove(&self, id: u64) -> Option<{pascal}> {{
        self.rows().remove(&id)
    }}

    fn rows(&self) -> MutexGuard<'_, BTreeMap<u64, {pascal}>> {{
        self.rows.lock().unwrap_or_else(PoisonError::into_inner)
    }}
}}
"#
        ),
    )?;
    changes.declare(
        "src/Entity/mod.rs",
        &[
            format!("pub mod {snake};"),
            format!("pub use {snake}::{pascal};"),
        ],
    )?;
    changes.declare(
        "src/Repository/mod.rs",
        &[
            format!("pub mod {snake}_repository;"),
            format!("pub use {snake}_repository::{pascal}Repository;"),
        ],
    )?;
    changes.write(format!(
        "Inject the repository with a field `Arc<{pascal}Repository>`, or get it with `container.get::<{pascal}Repository>()`."
    ))
}
