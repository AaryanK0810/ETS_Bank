use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use shared::{TransferRecord, TransferStatus};
use std::path::Path;
use uuid::Uuid;

pub struct Database {
    conn: Connection,
}

impl Database {
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "busy_timeout", 5000)?;
        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS known_members (
                room_code   TEXT NOT NULL,
                player_name TEXT NOT NULL,
                last_seen   TEXT NOT NULL,
                PRIMARY KEY (room_code, player_name)
            );

            CREATE TABLE IF NOT EXISTS transfers (
                id          TEXT PRIMARY KEY,
                room_code   TEXT NOT NULL,
                from_player TEXT NOT NULL,
                to_player   TEXT NOT NULL,
                amount      INTEGER NOT NULL,
                note        TEXT NOT NULL,
                status      TEXT NOT NULL,
                created_at  TEXT NOT NULL,
                updated_at  TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_transfers_pending
                ON transfers (room_code, to_player, status);

            CREATE INDEX IF NOT EXISTS idx_transfers_history
                ON transfers (room_code, created_at DESC);
            ",
        )?;
        Ok(Self { conn })
    }

    pub fn upsert_member(&self, room_code: &str, player_name: &str) -> rusqlite::Result<()> {
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "INSERT INTO known_members (room_code, player_name, last_seen)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(room_code, player_name) DO UPDATE SET last_seen = excluded.last_seen",
            params![room_code, player_name, now],
        )?;
        Ok(())
    }

    pub fn list_known_members(&self, room_code: &str) -> rusqlite::Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT player_name FROM known_members WHERE room_code = ?1 ORDER BY player_name COLLATE NOCASE ASC",
        )?;
        let rows = stmt.query_map(params![room_code], |row| row.get::<_, String>(0))?;
        let mut names = Vec::new();
        for r in rows {
            names.push(r?);
        }
        Ok(names)
    }

    pub fn init_transfer(
        &self,
        id: Uuid,
        room_code: &str,
        from_player: &str,
        to_player: &str,
        amount: i64,
        note: &str,
    ) -> rusqlite::Result<TransferRecord> {
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let status = TransferStatus::Initiated;
        self.conn.execute(
            "INSERT INTO transfers (id, room_code, from_player, to_player, amount, note, status, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                id.to_string(),
                room_code,
                from_player,
                to_player,
                amount,
                note,
                status_to_str(status),
                now_str,
                now_str,
            ],
        )?;

        // Also record recipient as a known member so offline transfers show them in the roster.
        let _ = self.upsert_member(room_code, to_player);

        Ok(TransferRecord {
            id,
            room_code: room_code.to_string(),
            from_player: from_player.to_string(),
            to_player: to_player.to_string(),
            amount,
            note: note.to_string(),
            status,
            created_at: now,
            updated_at: now,
        })
    }

    pub fn mark_funded(
        &self,
        id: Uuid,
        room_code: &str,
        from_player: &str,
    ) -> rusqlite::Result<Option<TransferRecord>> {
        let now_str = Utc::now().to_rfc3339();
        let changed = self.conn.execute(
            "UPDATE transfers
             SET status = 'PENDING', updated_at = ?1
             WHERE id = ?2 AND room_code = ?3 AND from_player = ?4 AND status = 'INITIATED'",
            params![now_str, id.to_string(), room_code, from_player],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        self.get_transfer(id)
    }

    pub fn cancel_transfer(
        &self,
        id: Uuid,
        room_code: &str,
        from_player: &str,
    ) -> rusqlite::Result<Option<TransferRecord>> {
        let now_str = Utc::now().to_rfc3339();
        let changed = self.conn.execute(
            "UPDATE transfers
             SET status = 'CANCELLED', updated_at = ?1
             WHERE id = ?2 AND room_code = ?3 AND from_player = ?4 AND status = 'INITIATED'",
            params![now_str, id.to_string(), room_code, from_player],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        self.get_transfer(id)
    }

    /// Atomically transitions a transfer from PENDING -> CLAIMED.
    /// Guarantees a transfer can never be claimed twice.
    pub fn claim_transfer(
        &self,
        id: Uuid,
        room_code: &str,
        to_player: &str,
    ) -> rusqlite::Result<Option<TransferRecord>> {
        let now_str = Utc::now().to_rfc3339();
        let changed = self.conn.execute(
            "UPDATE transfers
             SET status = 'CLAIMED', updated_at = ?1
             WHERE id = ?2 AND room_code = ?3 AND to_player = ?4 AND status = 'PENDING'",
            params![now_str, id.to_string(), room_code, to_player],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        self.get_transfer(id)
    }

    pub fn get_transfer(&self, id: Uuid) -> rusqlite::Result<Option<TransferRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, room_code, from_player, to_player, amount, note, status, created_at, updated_at
             FROM transfers WHERE id = ?1",
        )?;
        stmt.query_row(params![id.to_string()], row_to_transfer)
            .optional()
    }

    pub fn list_pending_incoming(
        &self,
        room_code: &str,
        player_name: &str,
    ) -> rusqlite::Result<Vec<TransferRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, room_code, from_player, to_player, amount, note, status, created_at, updated_at
             FROM transfers
             WHERE room_code = ?1 AND to_player = ?2 AND status = 'PENDING'
             ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map(params![room_code, player_name], row_to_transfer)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn list_history(
        &self,
        room_code: &str,
        player_name: &str,
        limit: usize,
    ) -> rusqlite::Result<Vec<TransferRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, room_code, from_player, to_player, amount, note, status, created_at, updated_at
             FROM transfers
             WHERE room_code = ?1
               AND (from_player = ?2 OR to_player = ?2)
               AND status IN ('PENDING', 'CLAIMED')
             ORDER BY created_at DESC
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![room_code, player_name, limit as i64], row_to_transfer)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }
}

fn status_to_str(s: TransferStatus) -> &'static str {
    match s {
        TransferStatus::Initiated => "INITIATED",
        TransferStatus::Pending => "PENDING",
        TransferStatus::Claimed => "CLAIMED",
        TransferStatus::Cancelled => "CANCELLED",
    }
}

fn str_to_status(s: &str) -> TransferStatus {
    match s {
        "INITIATED" => TransferStatus::Initiated,
        "PENDING" => TransferStatus::Pending,
        "CLAIMED" => TransferStatus::Claimed,
        _ => TransferStatus::Cancelled,
    }
}

fn row_to_transfer(row: &rusqlite::Row<'_>) -> rusqlite::Result<TransferRecord> {
    let id_str: String = row.get(0)?;
    let status_str: String = row.get(6)?;
    let created_str: String = row.get(7)?;
    let updated_str: String = row.get(8)?;

    let id = Uuid::parse_str(&id_str).unwrap_or_else(|_| Uuid::nil());
    let created_at = DateTime::parse_from_rfc3339(&created_str)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now());
    let updated_at = DateTime::parse_from_rfc3339(&updated_str)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now());

    Ok(TransferRecord {
        id,
        room_code: row.get(1)?,
        from_player: row.get(2)?,
        to_player: row.get(3)?,
        amount: row.get(4)?,
        note: row.get(5)?,
        status: str_to_status(&status_str),
        created_at,
        updated_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn test_atomic_transfer_lifecycle() {
        let db = Database::open(&PathBuf::from(":memory:")).unwrap();
        let id = Uuid::new_v4();

        let rec = db
            .init_transfer(id, "CONVOY1", "Aaryan", "Alex", 50_000, "Truck repair")
            .unwrap();
        assert_eq!(rec.status, TransferStatus::Initiated);

        // Cannot claim before funded
        assert!(db.claim_transfer(id, "CONVOY1", "Alex").unwrap().is_none());

        // Fund transfer
        let funded = db.mark_funded(id, "CONVOY1", "Aaryan").unwrap().unwrap();
        assert_eq!(funded.status, TransferStatus::Pending);

        // Pending list shows it for Alex
        let pending = db.list_pending_incoming("CONVOY1", "Alex").unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].amount, 50_000);

        // First claim succeeds
        let claimed = db.claim_transfer(id, "CONVOY1", "Alex").unwrap().unwrap();
        assert_eq!(claimed.status, TransferStatus::Claimed);

        // Second claim is rejected atomically (no double spend)
        assert!(db.claim_transfer(id, "CONVOY1", "Alex").unwrap().is_none());
    }
}
