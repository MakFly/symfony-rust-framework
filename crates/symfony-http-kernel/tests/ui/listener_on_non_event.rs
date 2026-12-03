use symfony_http_kernel::listener;

struct NotAnEvent;

#[listener(priority = 10)]
async fn on_something(event: &mut NotAnEvent) {
    let _ = event;
}

fn main() {}
