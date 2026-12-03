use std::sync::Arc;

use symfony_clock::NativeClock;
use symfony_stopwatch::Stopwatch;

async fn misuse() {
    let stopwatch = Arc::new(Stopwatch::new(Arc::new(NativeClock)));
    let scope = stopwatch.open_scope();
    let running = scope.run(async {
        stopwatch.start("work", None);
    });
    drop(scope);
    running.await;
}

fn main() {
    drop(misuse());
}
