use symfony_http_kernel::{KernelRequest, listener};

#[listener(order = 1)]
async fn on_request(event: &mut KernelRequest) {
    let _ = event;
}

fn main() {}
