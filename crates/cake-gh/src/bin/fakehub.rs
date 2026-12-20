//! `fakehub [PORT]`: the local fake GitHub for `cake serve pr`. Binds 127.0.0.1 only (port 0 picks
//! one) and prints the address. DEV/TEST only; there is no way to bind elsewhere.

use std::sync::{Arc, Mutex};

use cake_gh::{Fake, fakehub};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let port: u16 = match std::env::args().nth(1) {
        Some(p) => p.parse()?,
        None => 0,
    };
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    cake_core::redacted_println!("fakehub listening on http://{}", listener.local_addr()?);
    fakehub::serve(listener, Arc::new(Mutex::new(Fake::default()))).await;
    Ok(())
}
