use symfony_http_kernel::{KernelRequest, listener};

#[listener]
async fn on_request(event: KernelRequest) {
    let _ = event;
}

fn main() {}
