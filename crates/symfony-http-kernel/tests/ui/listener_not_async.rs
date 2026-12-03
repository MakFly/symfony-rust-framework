use symfony_http_kernel::{KernelRequest, listener};

#[listener]
fn on_request(event: &mut KernelRequest) {
    let _ = event;
}

fn main() {}
