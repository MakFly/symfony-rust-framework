use symfony_http_kernel::{KernelRequest, listener};

#[listener]
async fn on_request(event: &mut KernelRequest) -> bool {
    event.has_response()
}

fn main() {}
