//! A fake Discord gateway on a local websocket. The bot connects, identifies, and then receives
//! whatever dispatches a test sends. Heartbeats are acknowledged, as Discord does, so the bot can
//! measure its latency.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::{Context, Result};
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message as Frame;

const HEARTBEAT_INTERVAL_MS: u64 = 1_000;
const OP_DISPATCH: u64 = 0;
const OP_HEARTBEAT: u64 = 1;
const OP_IDENTIFY: u64 = 2;
const OP_HELLO: u64 = 10;
const OP_HEARTBEAT_ACK: u64 = 11;

pub struct FakeGateway {
    pub url: String,
    dispatches: mpsc::UnboundedSender<(&'static str, Value)>,
    identified: Arc<AtomicUsize>,
    acks: Arc<AtomicUsize>,
    task: JoinHandle<()>,
}

impl FakeGateway {
    /// Listens on a free local port. The bot is served by the first connection only.
    pub async fn start() -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .context("could not bind the fake gateway")?;
        let url = format!("ws://{}", listener.local_addr()?);
        let (dispatches, queue) = mpsc::unbounded_channel();
        let identified = Arc::new(AtomicUsize::new(0));
        let acks = Arc::new(AtomicUsize::new(0));
        let task = tokio::spawn(serve(
            listener,
            queue,
            Arc::clone(&identified),
            Arc::clone(&acks),
        ));
        Ok(Self {
            url,
            dispatches,
            identified,
            acks,
            task,
        })
    }

    /// Sends a gateway dispatch (`t` and `d`) to the bot.
    pub fn dispatch(&self, name: &'static str, data: Value) {
        // The connection ends only when the test ends, so a failed send means nothing is listening.
        let _ = self.dispatches.send((name, data));
    }

    pub fn identified(&self) -> bool {
        self.identified.load(Ordering::SeqCst) > 0
    }

    /// How many heartbeats the bot has sent that were acknowledged.
    pub fn heartbeats_acknowledged(&self) -> usize {
        self.acks.load(Ordering::SeqCst)
    }
}

impl Drop for FakeGateway {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn serve(
    listener: TcpListener,
    mut queue: mpsc::UnboundedReceiver<(&'static str, Value)>,
    identified: Arc<AtomicUsize>,
    acks: Arc<AtomicUsize>,
) {
    let Ok((stream, _)) = listener.accept().await else {
        return;
    };
    let Ok(mut socket) = tokio_tungstenite::accept_async(stream).await else {
        return;
    };
    let hello = json!({"op": OP_HELLO, "d": {"heartbeat_interval": HEARTBEAT_INTERVAL_MS}});
    if socket
        .send(Frame::Text(hello.to_string().into()))
        .await
        .is_err()
    {
        return;
    }

    let mut sequence = 0_u64;
    loop {
        tokio::select! {
            incoming = socket.next() => {
                let Some(Ok(Frame::Text(text))) = incoming else {
                    // Close frames, pings and errors all end the connection.
                    return;
                };
                let Ok(payload) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                match payload["op"].as_u64() {
                    Some(OP_IDENTIFY) => {
                        identified.fetch_add(1, Ordering::SeqCst);
                    }
                    Some(OP_HEARTBEAT) => {
                        let ack = json!({"op": OP_HEARTBEAT_ACK});
                        if socket.send(Frame::Text(ack.to_string().into())).await.is_err() {
                            return;
                        }
                        acks.fetch_add(1, Ordering::SeqCst);
                    }
                    _ => {}
                }
            }
            outgoing = queue.recv() => {
                let Some((name, data)) = outgoing else {
                    return;
                };
                sequence += 1;
                let frame = json!({"op": OP_DISPATCH, "s": sequence, "t": name, "d": data});
                if socket.send(Frame::Text(frame.to_string().into())).await.is_err() {
                    return;
                }
            }
        }
    }
}

/// Polls until the bot has identified, which is when it is allowed to receive dispatches.
pub async fn wait_until_identified(gateway: &FakeGateway) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(30), async {
        while !gateway.identified() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .context("the bot never identified itself to the gateway")
}
