mod db;
mod state;

use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        State,
    },
    response::IntoResponse,
    routing::get,
    Json, Router,
};
use clap::Parser;
use db::Database;
use futures_util::{SinkExt, StreamExt};
use shared::{
    normalize_player_name, normalize_room_code, ClientMessage, ServerMessage, MAX_TRANSFER_AMOUNT,
};
use state::AppState;
use std::net::SocketAddr;
use std::path::PathBuf;
use tokio::sync::mpsc;
use tracing::{error, info, warn};
use uuid::Uuid;

#[derive(Parser, Debug)]
#[command(name = "ets2-bank-server", about = "Relay & ledger server for ETS2 Bank")]
struct Cli {
    #[arg(long, env = "HOST", default_value = "0.0.0.0")]
    host: String,

    #[arg(long, env = "PORT", default_value_t = 8787)]
    port: u16,

    #[arg(long, env = "DB_PATH", default_value = "ets2-bank.db")]
    db: PathBuf,
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "ets2_bank_server=info".into()),
        )
        .init();

    let cli = Cli::parse();
    let database = Database::open(&cli.db).expect("Failed to initialize SQLite database");
    let state = AppState::new(database);

    let app = Router::new()
        .route("/health", get(health))
        .route("/ws", get(ws_handler))
        .with_state(state);

    let addr: SocketAddr = format!("{}:{}", cli.host, cli.port)
        .parse()
        .expect("Invalid bind address");
    info!(%addr, db = %cli.db.display(), "ETS2 Bank server listening");

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("Failed to bind TCP listener");
    axum::serve(listener, app)
        .await
        .expect("Server exited with error");
}

async fn health() -> impl IntoResponse {
    Json(serde_json::json!({ "status": "ok", "service": "ets2-bank-server" }))
}

async fn ws_handler(ws: WebSocketUpgrade, State(state): State<AppState>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_socket(socket, state))
}

async fn handle_socket(socket: WebSocket, state: AppState) {
    let session_id = Uuid::new_v4();
    let (mut ws_tx, mut ws_rx) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<ServerMessage>();

    // Outgoing writer task
    let writer = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            match serde_json::to_string(&msg) {
                Ok(text) => {
                    if ws_tx.send(Message::Text(text)).await.is_err() {
                        break;
                    }
                }
                Err(err) => {
                    error!(?err, "Failed to serialize ServerMessage");
                }
            }
        }
    });

    let mut current_room: Option<String> = None;
    let mut current_player: Option<String> = None;

    while let Some(Ok(frame)) = ws_rx.next().await {
        let text = match frame {
            Message::Text(t) => t,
            Message::Ping(_) => continue,
            Message::Close(_) => break,
            _ => continue,
        };

        let client_msg: ClientMessage = match serde_json::from_str(&text) {
            Ok(m) => m,
            Err(err) => {
                let _ = tx.send(ServerMessage::Error {
                    message: format!("Invalid message payload: {err}"),
                    transfer_id: None,
                });
                continue;
            }
        };

        match client_msg {
            ClientMessage::Ping => {
                let _ = tx.send(ServerMessage::Pong);
            }

            ClientMessage::Join {
                room_code,
                player_name,
                current_balance,
            } => {
                let room = normalize_room_code(&room_code);
                let player = normalize_player_name(&player_name);
                if room.is_empty() || player.is_empty() {
                    let _ = tx.send(ServerMessage::Error {
                        message: "Room code and player name cannot be empty.".into(),
                        transfer_id: None,
                    });
                    continue;
                }

                // Leave previous room if re-joining
                if let Some(prev_room) = current_room.take() {
                    state.remove_session(&prev_room, session_id).await;
                    state.broadcast_members(&prev_room).await;
                }

                state
                    .register_session(&room, session_id, player.clone(), current_balance, tx.clone())
                    .await;
                current_room = Some(room.clone());
                current_player = Some(player.clone());

                info!(%room, %player, "Player joined room");
                send_room_snapshot(&state, &room, &player, &tx).await;
                state.broadcast_members(&room).await;
            }

            ClientMessage::BalanceUpdate { current_balance } => {
                if let Some(room) = &current_room {
                    state.update_balance(room, session_id, current_balance).await;
                    state.broadcast_members(room).await;
                }
            }

            ClientMessage::SyncRequest => {
                if let (Some(room), Some(player)) = (&current_room, &current_player) {
                    send_room_snapshot(&state, room, player, &tx).await;
                }
            }

            ClientMessage::TransferInit {
                transfer_id,
                to_player,
                amount,
                note,
            } => {
                let (Some(room), Some(from_player)) = (&current_room, &current_player) else {
                    let _ = tx.send(ServerMessage::Error {
                        message: "Join a room before sending money.".into(),
                        transfer_id: Some(transfer_id),
                    });
                    continue;
                };

                let to = normalize_player_name(&to_player);
                if to.is_empty() {
                    let _ = tx.send(ServerMessage::Error {
                        message: "Recipient name cannot be empty.".into(),
                        transfer_id: Some(transfer_id),
                    });
                    continue;
                }
                if to.eq_ignore_ascii_case(from_player) {
                    let _ = tx.send(ServerMessage::Error {
                        message: "You cannot send money to yourself.".into(),
                        transfer_id: Some(transfer_id),
                    });
                    continue;
                }
                if amount <= 0 || amount > MAX_TRANSFER_AMOUNT {
                    let _ = tx.send(ServerMessage::Error {
                        message: format!(
                            "Amount must be between €1 and €{MAX_TRANSFER_AMOUNT}."
                        ),
                        transfer_id: Some(transfer_id),
                    });
                    continue;
                }

                let trimmed_note: String = note.trim().chars().take(120).collect();
                let res = state
                    .db
                    .lock()
                    .map_err(|_| "Database lock poisoned".to_string())
                    .and_then(|db| {
                        db.init_transfer(transfer_id, room, from_player, &to, amount, &trimmed_note)
                            .map_err(|e| e.to_string())
                    });

                match res {
                    Ok(transfer) => {
                        let _ = tx.send(ServerMessage::TransferApproved { transfer });
                    }
                    Err(err) => {
                        warn!(%err, "TransferInit rejected");
                        let _ = tx.send(ServerMessage::Error {
                            message: format!("Could not initiate transfer: {err}"),
                            transfer_id: Some(transfer_id),
                        });
                    }
                }
            }

            ClientMessage::TransferFunded {
                transfer_id,
                new_sender_balance,
            } => {
                let (Some(room), Some(from_player)) = (&current_room, &current_player) else {
                    continue;
                };

                if let Some(bal) = new_sender_balance {
                    state.update_balance(room, session_id, Some(bal)).await;
                }

                let res = state
                    .db
                    .lock()
                    .ok()
                    .and_then(|db| db.mark_funded(transfer_id, room, from_player).ok())
                    .flatten();

                match res {
                    Some(transfer) => {
                        info!(
                            %room,
                            from = %transfer.from_player,
                            to = %transfer.to_player,
                            amount = transfer.amount,
                            "Transfer funded and queued"
                        );
                        // Notify recipient in real time
                        state
                            .send_to_player(
                                room,
                                &transfer.to_player,
                                ServerMessage::TransferIncoming {
                                    transfer: transfer.clone(),
                                },
                            )
                            .await;
                        // Confirm to sender
                        let _ = tx.send(ServerMessage::TransferUpdated { transfer });
                        state.broadcast_members(room).await;
                    }
                    None => {
                        let _ = tx.send(ServerMessage::Error {
                            message: "Transfer could not be funded (not found or already processed)."
                                .into(),
                            transfer_id: Some(transfer_id),
                        });
                    }
                }
            }

            ClientMessage::TransferCancel {
                transfer_id,
                reason,
            } => {
                let (Some(room), Some(from_player)) = (&current_room, &current_player) else {
                    continue;
                };
                if let Some(transfer) = state
                    .db
                    .lock()
                    .ok()
                    .and_then(|db| db.cancel_transfer(transfer_id, room, from_player).ok())
                    .flatten()
                {
                    info!(%room, %from_player, %reason, "Transfer cancelled before funding");
                    let _ = tx.send(ServerMessage::TransferUpdated { transfer });
                }
            }

            ClientMessage::TransferClaimRequest { transfer_id } => {
                let (Some(room), Some(player)) = (&current_room, &current_player) else {
                    continue;
                };

                let claimed = state
                    .db
                    .lock()
                    .ok()
                    .and_then(|db| db.claim_transfer(transfer_id, room, player).ok())
                    .flatten();

                match claimed {
                    Some(transfer) => {
                        info!(
                            %room,
                            from = %transfer.from_player,
                            to = %transfer.to_player,
                            amount = transfer.amount,
                            "Transfer claimed atomically"
                        );
                        // Authorize recipient to add funds locally
                        let _ = tx.send(ServerMessage::TransferClaimAuthorized {
                            transfer: transfer.clone(),
                        });
                        // Inform sender that recipient claimed it
                        let from_player = transfer.from_player.clone();
                        state
                            .send_to_player(
                                room,
                                &from_player,
                                ServerMessage::TransferUpdated { transfer },
                            )
                            .await;
                    }
                    None => {
                        let _ = tx.send(ServerMessage::Error {
                            message: "Transfer already claimed or unavailable.".into(),
                            transfer_id: Some(transfer_id),
                        });
                    }
                }
            }
        }
    }

    if let Some(room) = current_room {
        info!(%room, player = ?current_player, "Player disconnected");
        state.remove_session(&room, session_id).await;
        state.broadcast_members(&room).await;
    }

    writer.abort();
}

async fn send_room_snapshot(
    state: &AppState,
    room: &str,
    player: &str,
    tx: &mpsc::UnboundedSender<ServerMessage>,
) {
    let members = state.build_member_list(room).await;
    let (pending_incoming, history) = match state.db.lock() {
        Ok(db) => (
            db.list_pending_incoming(room, player).unwrap_or_default(),
            db.list_history(room, player, 50).unwrap_or_default(),
        ),
        Err(_) => (Vec::new(), Vec::new()),
    };

    let _ = tx.send(ServerMessage::RoomState {
        room_code: room.to_string(),
        player_name: player.to_string(),
        members,
        pending_incoming,
        history,
    });
}
