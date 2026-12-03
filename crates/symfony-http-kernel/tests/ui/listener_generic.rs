use symfony_http_kernel::{KernelRequest, listener};

#[listener]
async fn on_request<T>(event: &mut KernelRequest) {
    let _ = event;
}

fn main() {}
