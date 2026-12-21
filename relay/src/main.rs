//! `ferry-relay --dir /data --name relay.example.com`: runs the relay and prints the address and
//! pin to enter on each device. Add each device's id (Settings shows it; `ferry id` on the CLI)
//! to `<dir>/allowed.txt`, one per line; changes apply to the next connection.

use std::net::SocketAddr;
use std::path::PathBuf;

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("ferry-relay [--dir DIR] [--name HOSTNAME]... [--https ADDR] [--http ADDR]");
        return Ok(());
    }
    let dir = PathBuf::from(arg(&args, "--dir").unwrap_or_else(|| "/data".into()));
    let mut names: Vec<String> = args
        .windows(2)
        .filter(|w| w[0] == "--name")
        .map(|w| w[1].clone())
        .collect();
    if names.is_empty() {
        names.push("localhost".into());
    }
    let https: SocketAddr = arg(&args, "--https")
        .unwrap_or_else(|| "0.0.0.0:443".into())
        .parse()?;
    let http: SocketAddr = arg(&args, "--http")
        .unwrap_or_else(|| "0.0.0.0:80".into())
        .parse()?;
    let allowed = dir.join(ferry_relay::ALLOWED);
    if !allowed.exists() {
        std::fs::create_dir_all(&dir)?;
        std::fs::write(
            &allowed,
            "# One Ferry device id per line. Nobody is allowed until you add them.\n",
        )?;
    }
    let (server, pin) = ferry_relay::serve(&dir, &names, http, https).await?;
    let port = server.https_addr().map(|a| a.port()).unwrap_or(443);
    let url = if port == 443 {
        format!("https://{}", names[0])
    } else {
        format!("https://{}:{port}", names[0])
    };
    println!(
        "Ferry relay running.\n  Address: {url}\n  Pin:     {pin}\n  Allowed devices: {}",
        allowed.display()
    );
    tokio::signal::ctrl_c().await?;
    server.shutdown().await?;
    Ok(())
}
