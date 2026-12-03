//! The panels of the profiler, one per collector template of Symfony.

use askama::Template;
use symfony_profiler::Profile;

use crate::context::WebProfiler;
use crate::page::Page;

mod config;
pub mod exception;
pub mod logger;
mod memory;
mod request;
mod router;
mod time;

use config::{ConfigPanel, ConfigView};
use exception::{ExceptionPanel, ExceptionView};
use logger::{LoggerPanel, LoggerView};
use memory::{MemoryPanel, MemoryView};
use request::{RequestPanel, RequestView};
use router::{RouterPanel, RouterView};
use time::{TimePanel, TimeView};

/// A collector's template: its `menu` and `toolbar` blocks and its page.
pub trait Panel {
    fn menu(&self) -> askama::Result<String>;
    fn toolbar(&self) -> askama::Result<String>;
    fn page(&self) -> askama::Result<String>;
}

macro_rules! panel {
    ($($ty:ident),* $(,)?) => {$(
        impl Panel for $ty<'_> {
            fn menu(&self) -> askama::Result<String> {
                self.as_menu().render()
            }
            fn toolbar(&self) -> askama::Result<String> {
                self.as_toolbar().render()
            }
            fn page(&self) -> askama::Result<String> {
                self.render()
            }
        }
    )*};
}

/// A panel whose collector the framework does not have yet: Symfony's
/// template with no data.
macro_rules! empty_panel {
    ($($ty:ident => $path:literal),* $(,)?) => {$(
        #[derive(Template)]
        #[template(path = $path, blocks = ["menu", "toolbar"])]
        pub struct $ty<'a> {
            pub p: &'a Page,
        }
    )*};
}

empty_panel!(
    AjaxPanel => "Collector/ajax.html",
    EventsPanel => "Collector/events.html",
    ValidatorPanel => "Collector/validator.html",
    FormPanel => "Collector/form.html",
    CachePanel => "Collector/cache.html",
    TranslationPanel => "Collector/translation.html",
    SecurityPanel => "Collector/security.html",
    TwigPanel => "Collector/twig.html",
    HttpClientPanel => "Collector/http_client.html",
    DbPanel => "Collector/db.html",
    DumpPanel => "Collector/dump.html",
    MessengerPanel => "Collector/messenger.html",
    MailerPanel => "Collector/mailer.html",
    NotifierPanel => "Collector/notifier.html",
    SerializerPanel => "Collector/serializer.html",
);

panel!(
    RequestPanel,
    TimePanel,
    ExceptionPanel,
    LoggerPanel,
    RouterPanel,
    ConfigPanel,
    MemoryPanel,
    AjaxPanel,
    EventsPanel,
    ValidatorPanel,
    FormPanel,
    CachePanel,
    TranslationPanel,
    SecurityPanel,
    TwigPanel,
    HttpClientPanel,
    DbPanel,
    DumpPanel,
    MessengerPanel,
    MailerPanel,
    NotifierPanel,
    SerializerPanel,
);

/// The panels, in the order of Symfony's menu with the webapp pack.
pub const NAMES: [&str; 20] = [
    "request",
    "time",
    "validator",
    "form",
    "exception",
    "logger",
    "events",
    "router",
    "cache",
    "translation",
    "security",
    "twig",
    "http_client",
    "db",
    "dump",
    "messenger",
    "mailer",
    "notifier",
    "serializer",
    "config",
];

/// The toolbar's blocks, in Symfony's order: the menu's, with the Ajax
/// block (toolbar only) after the time.
pub const TOOLBAR: [&str; 22] = [
    "request",
    "time",
    "memory",
    "ajax",
    "validator",
    "form",
    "exception",
    "logger",
    "events",
    "router",
    "cache",
    "translation",
    "security",
    "twig",
    "http_client",
    "db",
    "dump",
    "messenger",
    "mailer",
    "notifier",
    "serializer",
    "config",
];

/// Panel `name` of `profile`, `None` for an unknown name.
pub fn build<'a>(
    name: &str,
    page: &'a Page,
    profile: &Profile,
    profiler: &WebProfiler,
) -> Option<Box<dyn Panel + 'a>> {
    Some(match name {
        "request" => Box::new(RequestPanel {
            p: page,
            c: RequestView::new(page, profile),
        }),
        "time" => Box::new(TimePanel {
            p: page,
            c: TimeView::new(profile),
        }),
        "exception" => Box::new(ExceptionPanel {
            p: page,
            c: ExceptionView::new(profile),
        }),
        "logger" => Box::new(LoggerPanel {
            p: page,
            c: LoggerView::new(page, profile),
        }),
        "router" => Box::new(RouterPanel {
            p: page,
            c: RouterView::new(page, profile, &profiler.routes),
        }),
        "config" => Box::new(ConfigPanel {
            p: page,
            c: ConfigView::new(profiler),
        }),
        "memory" => Box::new(MemoryPanel {
            p: page,
            c: MemoryView::new(profile),
        }),
        "ajax" => Box::new(AjaxPanel { p: page }),
        "events" => Box::new(EventsPanel { p: page }),
        "validator" => Box::new(ValidatorPanel { p: page }),
        "form" => Box::new(FormPanel { p: page }),
        "cache" => Box::new(CachePanel { p: page }),
        "translation" => Box::new(TranslationPanel { p: page }),
        "security" => Box::new(SecurityPanel { p: page }),
        "twig" => Box::new(TwigPanel { p: page }),
        "http_client" => Box::new(HttpClientPanel { p: page }),
        "db" => Box::new(DbPanel { p: page }),
        "dump" => Box::new(DumpPanel { p: page }),
        "messenger" => Box::new(MessengerPanel { p: page }),
        "mailer" => Box::new(MailerPanel { p: page }),
        "notifier" => Box::new(NotifierPanel { p: page }),
        "serializer" => Box::new(SerializerPanel { p: page }),
        _ => return None,
    })
}
