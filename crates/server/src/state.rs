use crate::db::Database;
use shared::{MemberInfo, ServerMessage};
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, RwLock};
use uuid::Uuid;

pub type ClientTx = mpsc::UnboundedSender<ServerMessage>;

#[derive(Clone)]
pub struct ConnectedSession {
    pub player_name: String,
    pub balance: Option<i64>,
    pub tx: ClientTx,
}

#[derive(Clone)]
pub struct AppState {
    pub db: Arc<Mutex<Database>>,
    /// room_code -> (session_id -> ConnectedSession)
    pub rooms: Arc<RwLock<HashMap<String, HashMap<Uuid, ConnectedSession>>>>,
}

impl AppState {
    pub fn new(db: Database) -> Self {
        Self {
            db: Arc::new(Mutex::new(db)),
            rooms: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub async fn register_session(
        &self,
        room_code: &str,
        session_id: Uuid,
        player_name: String,
        balance: Option<i64>,
        tx: ClientTx,
    ) {
        if let Ok(db) = self.db.lock() {
            let _ = db.upsert_member(room_code, &player_name);
        }

        let mut rooms = self.rooms.write().await;
        let room = rooms.entry(room_code.to_string()).or_default();
        room.insert(
            session_id,
            ConnectedSession {
                player_name,
                balance,
                tx,
            },
        );
    }

    pub async fn update_balance(&self, room_code: &str, session_id: Uuid, balance: Option<i64>) {
        let mut rooms = self.rooms.write().await;
        if let Some(room) = rooms.get_mut(room_code) {
            if let Some(sess) = room.get_mut(&session_id) {
                sess.balance = balance;
            }
        }
    }

    pub async fn remove_session(&self, room_code: &str, session_id: Uuid) {
        let mut rooms = self.rooms.write().await;
        if let Some(room) = rooms.get_mut(room_code) {
            room.remove(&session_id);
            if room.is_empty() {
                rooms.remove(room_code);
            }
        }
    }

    /// Combines currently online sessions with persisted known room members so friends
    /// remain selectable even while offline.
    pub async fn build_member_list(&self, room_code: &str) -> Vec<MemberInfo> {
        let known = self
            .db
            .lock()
            .ok()
            .and_then(|db| db.list_known_members(room_code).ok())
            .unwrap_or_default();

        let rooms = self.rooms.read().await;
        let mut online_balances: HashMap<String, Option<i64>> = HashMap::new();
        if let Some(room) = rooms.get(room_code) {
            for sess in room.values() {
                online_balances.insert(sess.player_name.clone(), sess.balance);
            }
        }

        let mut all_names: BTreeSet<String> = known.into_iter().collect();
        for name in online_balances.keys() {
            all_names.insert(name.clone());
        }

        let mut members: Vec<MemberInfo> = all_names
            .into_iter()
            .map(|name| {
                let online = online_balances.contains_key(&name);
                let last_known_balance = online_balances.get(&name).copied().flatten();
                MemberInfo {
                    player_name: name,
                    online,
                    last_known_balance,
                }
            })
            .collect();

        // Online players first, then alphabetical.
        members.sort_by(|a, b| {
            b.online
                .cmp(&a.online)
                .then_with(|| a.player_name.to_lowercase().cmp(&b.player_name.to_lowercase()))
        });
        members
    }

    pub async fn broadcast_members(&self, room_code: &str) {
        let members = self.build_member_list(room_code).await;
        let msg = ServerMessage::MembersUpdated { members };
        let rooms = self.rooms.read().await;
        if let Some(room) = rooms.get(room_code) {
            for sess in room.values() {
                let _ = sess.tx.send(msg.clone());
            }
        }
    }

    pub async fn send_to_player(&self, room_code: &str, player_name: &str, msg: ServerMessage) {
        let rooms = self.rooms.read().await;
        if let Some(room) = rooms.get(room_code) {
            for sess in room.values() {
                if sess.player_name == player_name {
                    let _ = sess.tx.send(msg.clone());
                }
            }
        }
    }
}
