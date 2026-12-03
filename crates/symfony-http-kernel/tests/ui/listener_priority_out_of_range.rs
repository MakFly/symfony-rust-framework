use symfony_http_kernel::{KernelRequest, listener};

#[listener(priority = 3000000000)]
async fn on_request(event: &mut KernelRequest) {
    let _ = event;
}

fn main() {}
