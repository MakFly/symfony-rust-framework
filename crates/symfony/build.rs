fn main() {
    // Each provider component and the module `src/lib.rs` re-exports it as.
    symfony_container_codegen::export_services_reexporting(&[
        ("symfony_clock", "clock"),
        ("symfony_console", "console"),
        ("symfony_maker", "maker"),
        ("symfony_profiler", "profiler"),
        ("symfony_stopwatch", "stopwatch"),
    ]);
}
