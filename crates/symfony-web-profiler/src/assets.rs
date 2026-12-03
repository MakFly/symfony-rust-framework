//! The WebProfilerBundle's static files, copied from Symfony 8.1.12 (MIT,
//! `LICENSE-symfony`) with their Twig comments removed.

pub const PROFILER_CSS: &str = include_str!("../assets/profiler.css");
pub const TOOLBAR_CSS: &str = include_str!("../assets/toolbar.css");
/// The exception page's styles (ErrorHandler's `exception.css`) and
/// the panel's own (`exception.css.twig`), as the panel prints them.
pub const EXCEPTION_CSS: &str = include_str!("../assets/exception_panel.css");
pub const TIME_CSS: &str = include_str!("../assets/time.css");
pub const OPEN_CSS: &str = include_str!("../assets/open.css");
/// `base_js.html.twig`, without its `<script>` tags.
pub const BASE_JS: &str = include_str!("../assets/base.js");
pub const TIME_JS: &str = include_str!("../assets/time.js");
/// VarDumper's `HtmlDumper` header (its `<script>` and `<style>`), as the
/// profiler prints it before the first dump of a page.
pub const SFDUMP_HEADER: &str = include_str!("../assets/sfdump.html");
pub const MERMAID_JS: &str = include_str!("../assets/script/Mermaid/mermaid-flowchart-v2.min.js");
/// JetBrains Mono (SIL Open Font License, `assets/JetBrainsMono-LICENSE.txt`).
pub const JETBRAINS_MONO: &[u8] = include_bytes!("../assets/JetBrainsMono.woff2");
