//! hypomnema: a local writing desk for a Zola site.
//!
//! Loopback only. Files are the truth: it edits the site's markdown in place and keeps
//! nothing of its own. The preview is a real `zola build`, served behind the host guard.

mod app;
mod doc;
mod git;
mod guard;
mod layout;
mod links;
mod preview;
mod publish;
mod site;
mod tokens;

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use anyhow::{Context, Result, bail};

#[tokio::main]
async fn main() -> Result<()> {
    let cfg = site::Config::load()?;
    // `topcoat dev` passes HOST/PORT; otherwise the config decides. Never a non-loopback bind.
    let host: IpAddr = std::env::var("HOST").ok().map_or(Ok(IpAddr::from([127, 0, 0, 1])), |h| h.parse()).context("HOST")?;
    if !host.is_loopback() {
        bail!("refusing to bind {host}: hypomnema writes files and is loopback-only");
    }
    let port = std::env::var("PORT").ok().map_or(Ok(cfg.port), |p| p.parse()).context("PORT")?;

    let state = Arc::new(app::App {
        site: site::Site::new(cfg.site.clone()),
        preview: preview::Preview::new(cfg.site.clone(), port)?,
        design: cfg.design.clone(),
        publish: cfg.publish.clone(),
        writes: Default::default(),
        publishing: Default::default(),
        changes: tokio::sync::watch::channel(0).0,
        last_write_ms: Default::default(),
    });
    // The watcher: any change to the site's sources, from the desk or anywhere else, bumps the
    // generation that /_live waits on.
    {
        let st = state.clone();
        let root = cfg.site.clone();
        tokio::spawn(async move {
            let scan = move |r: std::path::PathBuf| async move { tokio::task::spawn_blocking(move || preview::newest_source(&r)).await.ok().flatten() };
            let mut last = scan(root.clone()).await;
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(400)).await;
                let now = scan(root.clone()).await;
                if now != last {
                    last = now;
                    st.changes.send_modify(|g| *g += 1);
                }
            }
        });
    }
    let first = state.preview.rebuild().await;
    if let Some(e) = first.error {
        eprintln!("first preview build failed:\n{e}");
    }
    let listener = tokio::net::TcpListener::bind(SocketAddr::new(host, port)).await?;
    eprintln!("hypomnema on http://{host}:{port}/ for {}", cfg.site.display());
    topcoat::serve(listener, app::router(state)).await?;
    Ok(())
}
