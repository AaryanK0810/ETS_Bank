use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Maximum single transfer amount (€100,000,000) to guard against typos or overflow.
pub const MAX_TRANSFER_AMOUNT: i64 = 100_000_000;

/// Status of a player-to-player transfer in the server ledger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TransferStatus {
    /// Sender requested the transfer and server reserved the ID; awaiting local save deduction.
    Initiated,
    /// Sender deducted money from their save; waiting for recipient to claim into their save.
    Pending,
    /// Recipient atomically claimed the transfer and added money to their save.
    Claimed,
    /// Sender rolled back or cancelled before funding.
    Cancelled,
}

/// Information about a player currently connected to a room.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberInfo {
    pub player_name: String,
    pub online: bool,
    pub last_known_balance: Option<i64>,
}

/// A persisted transfer record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferRecord {
    pub id: Uuid,
    pub room_code: String,
    pub from_player: String,
    pub to_player: String,
    pub amount: i64,
    pub note: String,
    pub status: TransferStatus,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Messages sent from the native desktop client to the relay server.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    /// Join a Convoy/friend room with a display name.
    Join {
        room_code: String,
        player_name: String,
        current_balance: Option<i64>,
    },
    /// Inform the room of an updated local ETS2 balance (optional display info).
    BalanceUpdate {
        current_balance: Option<i64>,
    },
    /// Phase 1 of sending: reserve transfer ID on server before modifying local game.sii.
    TransferInit {
        transfer_id: Uuid,
        to_player: String,
        amount: i64,
        note: String,
    },
    /// Phase 2 of sending: confirm sender deducted money from their local game.sii.
    TransferFunded {
        transfer_id: Uuid,
        new_sender_balance: Option<i64>,
    },
    /// Cancel an initiated transfer if local save modification failed.
    TransferCancel {
        transfer_id: Uuid,
        reason: String,
    },
    /// Request atomic authorization to claim a PENDING incoming transfer.
    TransferClaimRequest {
        transfer_id: Uuid,
    },
    /// Request full room snapshot (members, pending incoming transfers, history).
    SyncRequest,
    /// Keepalive ping.
    Ping,
}

/// Messages sent from the relay server to native desktop clients.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    /// Initial state after joining a room (or on SyncRequest).
    RoomState {
        room_code: String,
        player_name: String,
        members: Vec<MemberInfo>,
        pending_incoming: Vec<TransferRecord>,
        history: Vec<TransferRecord>,
    },
    /// Broadcast whenever online members or displayed balances change.
    MembersUpdated {
        members: Vec<MemberInfo>,
    },
    /// Phase 1 response: sender is cleared to deduct locally from game.sii.
    TransferApproved {
        transfer: TransferRecord,
    },
    /// Notification pushed to recipient (and sender) once funded and ready to claim.
    TransferIncoming {
        transfer: TransferRecord,
    },
    /// Atomic claim authorization: server transitioned PENDING -> CLAIMED in SQLite.
    /// The recipient app must immediately add `transfer.amount` to their local game.sii.
    TransferClaimAuthorized {
        transfer: TransferRecord,
    },
    /// Broadcast to sender & recipient when a transfer changes state (e.g., Claimed/Cancelled).
    TransferUpdated {
        transfer: TransferRecord,
    },
    /// Recoverable error message for the requesting client.
    Error {
        message: String,
        transfer_id: Option<Uuid>,
    },
    /// Keepalive pong.
    Pong,
}

/// Normalize a room code (trim + uppercase).
pub fn normalize_room_code(raw: &str) -> String {
    raw.trim().to_uppercase()
}

/// Normalize a player name (trim internal whitespace kept, leading/trailing stripped).
pub fn normalize_player_name(raw: &str) -> String {
    raw.trim().to_string()
}

/// Format an integer Euro balance with thousands separators (e.g. `€1,250,000` or `-€5,000`).
pub fn format_euros(amount: i64) -> String {
    let negative = amount < 0;
    let digits = amount.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 4);
    if negative {
        out.push('-');
    }
    out.push('€');
    let len = digits.len();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (len - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_euros() {
        assert_eq!(format_euros(0), "€0");
        assert_eq!(format_euros(500), "€500");
        assert_eq!(format_euros(50000), "€50,000");
        assert_eq!(format_euros(1234567), "€1,234,567");
        assert_eq!(format_euros(-12500), "-€12,500");
    }
}
