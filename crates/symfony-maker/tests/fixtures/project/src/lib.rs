#[path = "../config/routes.rs"]
pub mod routes;

#[path = "Controller/mod.rs"]
pub mod controller;
#[path = "Entity/mod.rs"]
pub mod entity;
pub mod kernel;
#[path = "Repository/mod.rs"]
pub mod repository;
#[path = "Service/mod.rs"]
pub mod service;

pub use kernel::Container;
pub use routes::routes;
