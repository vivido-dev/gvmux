//! A per-user, opt-in mobile companion for local vvmux sessions.

// Rust guideline compliant 2026-10-07

mod api;
mod devices;

use anyhow::{Context, Result, ensure};
use axum_server::tls_rustls::RustlsConfig;
use gvmux_core::client::{exe, process::Cancel, ssh::Computer};
use std::{net::SocketAddr, path::PathBuf, sync::Arc};
use tokio::sync::Semaphore;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

struct Host {
    dir: PathBuf,
    program: exe::Program,
    jobs: Arc<Semaphore>,
    screens: Arc<Semaphore>,
    connections: Arc<Semaphore>,
}

fn main() -> Result<()> {
    // SAFETY: this runs before any thread or async runtime exists.
    unsafe { exe::prepare_environment() };
    let dir = devices::directory()?;
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    match args.as_slice() {
        [cmd, addr] if cmd == "serve" => {
            let addr: SocketAddr = addr.parse()?;
            ensure!(
                addr.is_ipv4() && !addr.ip().is_unspecified() && addr.port() != 0,
                "Choose a specific IPv4 address and port"
            );
            let program = exe::locate(&Computer::This, None, &Cancel::default())
                .map_err(|_| anyhow::anyhow!("Install vvmux 0.5.7 or later on PATH"))?;
            let host = Host {
                dir,
                program,
                jobs: Arc::new(Semaphore::new(6)),
                screens: Arc::new(Semaphore::new(3)),
                connections: Arc::new(Semaphore::new(24)),
            };
            tokio::runtime::Runtime::new()?.block_on(serve(host, addr))
        }
        [cmd] if cmd == "pair" => devices::pair(&dir),
        [cmd] if cmd == "devices" => devices::list(&dir),
        [cmd, id] if cmd == "revoke" => devices::revoke(&dir, id),
        _ => anyhow::bail!("Usage: gvmux-server serve IP:PORT | pair | devices | revoke DEVICE_ID"),
    }
}

async fn serve(host: Host, addr: SocketAddr) -> Result<()> {
    let _lock = devices::lock(&host.dir, "server.lock")?;
    let listener = std::net::TcpListener::bind(addr)?;
    listener.set_nonblocking(true)?;
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let file = host.dir.join("identity");
    if !file.try_exists()? {
        let identity = rcgen::generate_simple_self_signed(vec![addr.ip().to_string()])?;
        devices::save(
            &file,
            &(
                identity.cert.der().to_vec(),
                identity.signing_key.serialize_der(),
            ),
        )?;
    }
    let (cert, key): (Vec<u8>, Vec<u8>) =
        serde_json::from_slice(&std::fs::read(file)?).context("Invalid server identity")?;
    let pin = devices::digest(&cert);
    let config = RustlsConfig::from_der(vec![cert], key).await?;
    devices::save(&host.dir.join("endpoint"), &(addr, pin))?;
    println!("gvmux mobile listening on {addr}. Run gvmux-server pair in another terminal.");
    axum_server::from_tcp_rustls(listener, config)?
        .serve(api::router(Arc::new(host)).into_make_service())
        .await?;
    Ok(())
}
