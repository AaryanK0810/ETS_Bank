use futures_util::{SinkExt, StreamExt};
use shared::{ClientMessage, ServerMessage};
use std::sync::mpsc as std_mpsc;
use std::time::Duration;
use tokio::sync::mpsc as tokio_mpsc;
use tokio_tungstenite::{connect_async, tungstenite::Message};

#[derive(Debug, Clone)]
pub enum NetCommand {
    Connect {
        server_url: String,
        room_code: String,
        player_name: String,
        current_balance: Option<i64>,
    },
    Disconnect,
    Send(ClientMessage),
}

#[derive(Debug, Clone)]
pub enum NetEvent {
    Connecting,
    Connected,
    Disconnected(String),
    Message(ServerMessage),
}

pub struct NetClient {
    cmd_tx: tokio_mpsc::UnboundedSender<NetCommand>,
    event_rx: std_mpsc::Receiver<NetEvent>,
    _runtime: tokio::runtime::Runtime,
}

impl NetClient {
    pub fn spawn(egui_ctx: egui::Context) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("Failed to start Tokio runtime");

        let (cmd_tx, cmd_rx) = tokio_mpsc::unbounded_channel();
        let (event_tx, event_rx) = std_mpsc::channel();

        runtime.spawn(net_loop(cmd_rx, event_tx, egui_ctx));

        Self {
            cmd_tx,
            event_rx,
            _runtime: runtime,
        }
    }

    pub fn send_cmd(&self, cmd: NetCommand) {
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn drain_events(&self) -> Vec<NetEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.event_rx.try_recv() {
            out.push(ev);
        }
        out
    }
}

struct TargetSession {
    server_url: String,
    room_code: String,
    player_name: String,
    current_balance: Option<i64>,
}

async fn net_loop(
    mut cmd_rx: tokio_mpsc::UnboundedReceiver<NetCommand>,
    event_tx: std_mpsc::Sender<NetEvent>,
    egui_ctx: egui::Context,
) {
    let emit = |ev: NetEvent| {
        let _ = event_tx.send(ev);
        egui_ctx.request_repaint();
    };

    let mut desired: Option<TargetSession> = None;

    loop {
        // Wait until user requests a connection.
        while desired.is_none() {
            match cmd_rx.recv().await {
                Some(NetCommand::Connect {
                    server_url,
                    room_code,
                    player_name,
                    current_balance,
                }) => {
                    desired = Some(TargetSession {
                        server_url,
                        room_code,
                        player_name,
                        current_balance,
                    });
                }
                Some(_) => {}
                None => return,
            }
        }

        let Some(session) = desired.as_ref() else {
            continue;
        };

        emit(NetEvent::Connecting);

        let connect_res = connect_async(&session.server_url).await;
        let ws_stream = match connect_res {
            Ok((stream, _)) => stream,
            Err(err) => {
                emit(NetEvent::Disconnected(format!(
                    "Connection failed: {err}"
                )));
                // Wait 3s before retrying, unless user disconnects or changes settings.
                let sleep = tokio::time::sleep(Duration::from_secs(3));
                tokio::pin!(sleep);
                tokio::select! {
                    _ = &mut sleep => {}
                    cmd = cmd_rx.recv() => {
                        match cmd {
                            Some(NetCommand::Disconnect) => {
                                desired = None;
                                emit(NetEvent::Disconnected("Disconnected".into()));
                            }
                            Some(NetCommand::Connect { server_url, room_code, player_name, current_balance }) => {
                                desired = Some(TargetSession { server_url, room_code, player_name, current_balance });
                            }
                            None => return,
                            _ => {}
                        }
                    }
                }
                continue;
            }
        };

        let (mut ws_tx, mut ws_rx) = ws_stream.split();

        // Send Join immediately upon connecting.
        let join_msg = ClientMessage::Join {
            room_code: session.room_code.clone(),
            player_name: session.player_name.clone(),
            current_balance: session.current_balance,
        };
        if let Ok(json) = serde_json::to_string(&join_msg) {
            if ws_tx.send(Message::Text(json)).await.is_err() {
                emit(NetEvent::Disconnected("Failed to send join handshake".into()));
                continue;
            }
        }

        emit(NetEvent::Connected);

        let mut ping_interval = tokio::time::interval(Duration::from_secs(25));
        ping_interval.tick().await; // consume initial tick

        let mut should_reconnect = true;

        loop {
            tokio::select! {
                _ = ping_interval.tick() => {
                    if let Ok(json) = serde_json::to_string(&ClientMessage::Ping) {
                        if ws_tx.send(Message::Text(json)).await.is_err() {
                            emit(NetEvent::Disconnected("Connection lost (ping failed)".into()));
                            break;
                        }
                    }
                }

                cmd = cmd_rx.recv() => {
                    match cmd {
                        Some(NetCommand::Disconnect) => {
                            let _ = ws_tx.send(Message::Close(None)).await;
                            desired = None;
                            should_reconnect = false;
                            emit(NetEvent::Disconnected("Disconnected".into()));
                            break;
                        }
                        Some(NetCommand::Connect { server_url, room_code, player_name, current_balance }) => {
                            let _ = ws_tx.send(Message::Close(None)).await;
                            desired = Some(TargetSession { server_url, room_code, player_name, current_balance });
                            break;
                        }
                        Some(NetCommand::Send(client_msg)) => {
                            if let ClientMessage::BalanceUpdate { current_balance } = &client_msg {
                                if let Some(s) = desired.as_mut() {
                                    s.current_balance = *current_balance;
                                }
                            }
                            if let Ok(json) = serde_json::to_string(&client_msg) {
                                if ws_tx.send(Message::Text(json)).await.is_err() {
                                    emit(NetEvent::Disconnected("Send failed; reconnecting...".into()));
                                    break;
                                }
                            }
                        }
                        None => return,
                    }
                }

                incoming = ws_rx.next() => {
                    match incoming {
                        Some(Ok(Message::Text(text))) => {
                            if let Ok(server_msg) = serde_json::from_str::<ServerMessage>(&text) {
                                emit(NetEvent::Message(server_msg));
                            }
                        }
                        Some(Ok(Message::Close(_))) | None => {
                            emit(NetEvent::Disconnected("Server closed connection; reconnecting...".into()));
                            break;
                        }
                        Some(Err(err)) => {
                            emit(NetEvent::Disconnected(format!("Socket error: {err}")));
                            break;
                        }
                        _ => {}
                    }
                }
            }
        }

        if should_reconnect && desired.is_some() {
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }
}
