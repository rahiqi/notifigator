use crate::connectors::ConnectorContext;
use notifigator_core::ConnectorAuthState;
use serde::Deserialize;
use std::{path::PathBuf, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    time::{sleep, timeout},
};

#[derive(Deserialize)]
struct Reply {
    auth: ConnectorAuthState,
    inserted: bool,
}

pub async fn run_eitaa_connector(ctx: ConnectorContext, data: PathBuf) {
    let path = data.join(format!("agent_{}_outbox.db", ctx.node_id));
    loop {
        if !ctx.is_enabled().await {
            ctx.set_auth_state(ConnectorAuthState::Disabled).await;
        } else if serve(&ctx, &path).await.is_err() {
            ctx.set_auth_state(ConnectorAuthState::Error {
                message: "Eitaa worker unavailable. Check that the direct connector is installed.".into(),
            }).await;
        }
        sleep(Duration::from_secs(2)).await;
    }
}

async fn serve(ctx: &ConnectorContext, path: &std::path::Path) -> Result<(), ()> {
    let mut child = Command::new("bun")
        .arg(std::env::var("EITAA_WORKER_PATH").unwrap_or_else(|_| "/app/eitaa/worker.js".into()))
        .arg(path).arg(&ctx.node_id)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())
        .kill_on_drop(true).spawn().map_err(|_| ())?;
    let mut input = child.stdin.take().ok_or(())?;
    let mut lines = BufReader::new(child.stdout.take().ok_or(())?).lines();
    while ctx.is_enabled().await {
        let value = ctx.try_recv_auth_submission().await;
        let mut command = serde_json::to_vec(&serde_json::json!({"value": value})).map_err(|_| ())?;
        command.push(b'\n');
        input.write_all(&command).await.map_err(|_| ())?;
        let line = timeout(Duration::from_secs(100), lines.next_line()).await
            .map_err(|_| ())?.map_err(|_| ())?.ok_or(())?;
        let reply: Reply = serde_json::from_str(&line).map_err(|_| ())?;
        if reply.inserted { let _ = ctx.event_notify_tx.send(()); }
        ctx.set_auth_state(reply.auth).await;
        sleep(Duration::from_millis(2400)).await;
    }
    Ok(())
}
