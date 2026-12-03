use symfony_http_kernel::{KernelRequest, listener};

#[listener]
async fn on_request(event: &mut KernelRequest, extra: u8) {
    let _ = (event, extra);
}

fn main() {}
