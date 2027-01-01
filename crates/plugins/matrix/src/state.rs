use mercury_gateway_core::messaging::{Ingress, Room};
use mercury_matrix_protocol::sync::DeviceKeys;
use rusqlite::{OptionalExtension, params};
use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};

pub const TABLES: &str = "
CREATE TABLE IF NOT EXISTS messaging_matrix_state (
    connection TEXT PRIMARY KEY,
    homeserver TEXT NOT NULL,
    user_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    sync_token TEXT,
    crypto_fingerprint TEXT,
    gap INTEGER NOT NULL DEFAULT 0,
    updated_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS messaging_matrix_rooms (
    connection TEXT NOT NULL,
    room_id TEXT NOT NULL,
    is_direct INTEGER NOT NULL DEFAULT 0,
    encrypted INTEGER NOT NULL DEFAULT 0,
    algorithm TEXT,
    joined INTEGER NOT NULL DEFAULT 0,
    baseline INTEGER NOT NULL DEFAULT 0,
    last_event_id TEXT,
    gap INTEGER NOT NULL DEFAULT 0,
    power TEXT,
    PRIMARY KEY(connection, room_id)
);
CREATE TABLE IF NOT EXISTS messaging_matrix_room_keys (
    connection TEXT NOT NULL,
    room_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    key_b64 TEXT NOT NULL,
    updated_ms INTEGER NOT NULL,
    PRIMARY KEY(connection, room_id, session_id)
);
CREATE TABLE IF NOT EXISTS messaging_matrix_devices (
    connection TEXT NOT NULL,
    user_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    curve25519 TEXT NOT NULL,
    ed25519 TEXT NOT NULL,
    verified INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL,
    PRIMARY KEY(connection, user_id, device_id)
);
CREATE TABLE IF NOT EXISTS messaging_matrix_events (
    connection TEXT NOT NULL,
    event_id TEXT NOT NULL,
    room_id TEXT NOT NULL,
    state TEXT NOT NULL,
    reason TEXT,
    raw TEXT,
    sender TEXT,
    room TEXT,
    mentioned INTEGER NOT NULL DEFAULT 0,
    received_ms INTEGER NOT NULL,
    PRIMARY KEY(connection, event_id)
);
CREATE TABLE IF NOT EXISTS messaging_matrix_batches (
    connection TEXT NOT NULL,
    batch_id TEXT NOT NULL,
    previous TEXT,
    next_batch TEXT NOT NULL,
    payload TEXT NOT NULL,
    committed INTEGER NOT NULL DEFAULT 0,
    received_ms INTEGER NOT NULL,
    PRIMARY KEY(connection, batch_id)
);
CREATE TABLE IF NOT EXISTS messaging_matrix_transactions (
    connection TEXT NOT NULL,
    txn_id TEXT NOT NULL,
    room_id TEXT NOT NULL,
    event_type TEXT NOT NULL,
    request_hash TEXT NOT NULL,
    event_id TEXT,
    created_ms INTEGER NOT NULL,
    PRIMARY KEY(connection, txn_id)
);
CREATE TABLE IF NOT EXISTS messaging_matrix_members (
    connection TEXT NOT NULL,
    room_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    membership TEXT NOT NULL,
    PRIMARY KEY(connection, room_id, user_id)
);
CREATE TABLE IF NOT EXISTS messaging_matrix_threads (
    connection TEXT NOT NULL,
    room_id TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    PRIMARY KEY(connection, room_id, thread_id)
);
";

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or_default()
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StateRow {
    pub sync_token: Option<String>,
    pub crypto_fingerprint: Option<String>,
    pub gap: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RoomRow {
    pub room_id: String,
    pub is_direct: bool,
    pub encrypted: bool,
    pub algorithm: Option<String>,
    pub joined: bool,
    pub baseline: bool,
    pub last_event_id: Option<String>,
    pub gap: bool,
    pub power: Option<Value>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingEvent {
    pub event_id: String,
    pub room_id: String,
    pub raw: String,
    pub sender: String,
    pub received_ms: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BatchRow {
    pub batch_id: String,
    pub previous: Option<String>,
    pub next_batch: String,
    pub payload: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ScopeCheck {
    Fresh,
    Resumed {
        token: Option<String>,
        fingerprint: Option<String>,
    },
    FingerprintMismatch {
        stored: String,
        current: String,
    },
}

fn read_state(ingress: &Ingress) -> anyhow::Result<Option<(String, String, String, StateRow)>> {
    ingress.storage().read(|db| {
        Ok(db
            .query_row(
                "SELECT homeserver,user_id,device_id,sync_token,crypto_fingerprint,gap
                 FROM messaging_matrix_state WHERE connection = ?1",
                [ingress.connection_name()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        StateRow {
                            sync_token: row.get(3)?,
                            crypto_fingerprint: row.get(4)?,
                            gap: row.get::<_, i64>(5)? != 0,
                        },
                    ))
                },
            )
            .optional()?)
    })
}

pub fn state(ingress: &Ingress) -> anyhow::Result<StateRow> {
    Ok(read_state(ingress)?
        .map(|(_, _, _, row)| row)
        .unwrap_or_default())
}

/// Establish or resume the device-scoped replay scope. A changed homeserver,
/// account or device starts a fresh protocol replay scope; gateway receipts stay.
pub fn open_scope(
    ingress: &Ingress,
    homeserver: &str,
    user_id: &str,
    device_id: &str,
    fingerprint: Option<&str>,
) -> anyhow::Result<ScopeCheck> {
    let existing = read_state(ingress)?;
    let same_scope = existing.as_ref().is_some_and(|(host, user, device, _)| {
        host == homeserver && user == user_id && device == device_id
    });
    if same_scope {
        let (_, _, _, row) = existing.expect("checked scope row");
        if let (Some(stored), Some(current)) = (row.crypto_fingerprint.as_deref(), fingerprint)
            && stored != current
        {
            return Ok(ScopeCheck::FingerprintMismatch {
                stored: stored.to_owned(),
                current: current.to_owned(),
            });
        }
        if row.crypto_fingerprint.is_none() && fingerprint.is_some() {
            ingress.storage().write(|tx| {
                tx.execute(
                    "UPDATE messaging_matrix_state SET crypto_fingerprint=?2, updated_ms=?3 WHERE connection=?1",
                    params![ingress.connection_name(), fingerprint, now_ms()],
                )?;
                Ok(())
            })?;
        }
        return Ok(ScopeCheck::Resumed {
            token: row.sync_token,
            fingerprint: row.crypto_fingerprint,
        });
    }
    ingress.storage().write(|tx| {
        let connection = ingress.connection_name();
        for table in [
            "messaging_matrix_rooms",
            "messaging_matrix_room_keys",
            "messaging_matrix_devices",
            "messaging_matrix_events",
            "messaging_matrix_batches",
            "messaging_matrix_transactions",
            "messaging_matrix_members",
            "messaging_matrix_threads",
        ] {
            tx.execute(
                &format!("DELETE FROM {table} WHERE connection = ?1"),
                [connection],
            )?;
        }
        tx.execute(
            "INSERT INTO messaging_matrix_state
             (connection,homeserver,user_id,device_id,sync_token,crypto_fingerprint,gap,updated_ms)
             VALUES (?1,?2,?3,?4,NULL,?5,0,?6)
             ON CONFLICT(connection) DO UPDATE SET
               homeserver=excluded.homeserver, user_id=excluded.user_id,
               device_id=excluded.device_id, sync_token=NULL,
               crypto_fingerprint=excluded.crypto_fingerprint, gap=0,
               updated_ms=excluded.updated_ms",
            params![
                connection,
                homeserver,
                user_id,
                device_id,
                fingerprint,
                now_ms()
            ],
        )?;
        Ok(())
    })?;
    Ok(ScopeCheck::Fresh)
}

pub fn save_sync_token(ingress: &Ingress, token: &str) -> anyhow::Result<()> {
    ingress.storage().write(|tx| {
        tx.execute(
            "UPDATE messaging_matrix_state SET sync_token=?2, updated_ms=?3 WHERE connection=?1",
            params![ingress.connection_name(), token, now_ms()],
        )?;
        Ok(())
    })
}

pub fn save_gap(ingress: &Ingress, gap: bool) -> anyhow::Result<()> {
    ingress.storage().write(|tx| {
        tx.execute(
            "UPDATE messaging_matrix_state SET gap=?2, updated_ms=?3 WHERE connection=?1",
            params![ingress.connection_name(), gap as i64, now_ms()],
        )?;
        Ok(())
    })
}

pub fn room(ingress: &Ingress, room_id: &str) -> anyhow::Result<Option<RoomRow>> {
    ingress.storage().read(|db| {
        Ok(db
            .query_row(
                "SELECT room_id,is_direct,encrypted,algorithm,joined,baseline,last_event_id,gap,power
                 FROM messaging_matrix_rooms WHERE connection=?1 AND room_id=?2",
                params![ingress.connection_name(), room_id],
                |row| {
                    let power = row
                        .get::<_, Option<String>>(8)?
                        .and_then(|raw| serde_json::from_str(&raw).ok());
                    Ok(RoomRow {
                        room_id: row.get(0)?,
                        is_direct: row.get::<_, i64>(1)? != 0,
                        encrypted: row.get::<_, i64>(2)? != 0,
                        algorithm: row.get(3)?,
                        joined: row.get::<_, i64>(4)? != 0,
                        baseline: row.get::<_, i64>(5)? != 0,
                        last_event_id: row.get(6)?,
                        gap: row.get::<_, i64>(7)? != 0,
                        power,
                    })
                },
            )
            .optional()?)
    })
}

pub fn upsert_room(ingress: &Ingress, row: &RoomRow) -> anyhow::Result<()> {
    ingress.storage().write(|tx| {
        tx.execute(
            "INSERT INTO messaging_matrix_rooms
             (connection,room_id,is_direct,encrypted,algorithm,joined,baseline,last_event_id,gap,power)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
             ON CONFLICT(connection,room_id) DO UPDATE SET
               is_direct=excluded.is_direct, encrypted=excluded.encrypted,
               algorithm=excluded.algorithm, joined=excluded.joined,
               baseline=excluded.baseline, last_event_id=excluded.last_event_id,
               gap=excluded.gap, power=excluded.power",
            params![
                ingress.connection_name(),
                row.room_id,
                row.is_direct as i64,
                row.encrypted as i64,
                row.algorithm,
                row.joined as i64,
                row.baseline as i64,
                row.last_event_id,
                row.gap as i64,
                row.power.as_ref().map(serde_json::to_string).transpose()?,
            ],
        )?;
        Ok(())
    })
}

pub fn mark_direct(ingress: &Ingress, room_id: &str, direct: bool) -> anyhow::Result<()> {
    ingress.storage().write(|tx| {
        tx.execute(
            "INSERT INTO messaging_matrix_rooms (connection,room_id,is_direct)
             VALUES (?1,?2,?3)
             ON CONFLICT(connection,room_id) DO UPDATE SET is_direct=excluded.is_direct",
            params![ingress.connection_name(), room_id, direct as i64],
        )?;
        Ok(())
    })
}

pub fn store_room_key(
    ingress: &Ingress,
    room_id: &str,
    session_id: &str,
    key_b64: &str,
) -> anyhow::Result<()> {
    ingress.storage().write(|tx| {
        tx.execute(
            "INSERT INTO messaging_matrix_room_keys (connection,room_id,session_id,key_b64,updated_ms)
             VALUES (?1,?2,?3,?4,?5)
             ON CONFLICT(connection,room_id,session_id) DO UPDATE SET
               key_b64=excluded.key_b64, updated_ms=excluded.updated_ms",
            params![ingress.connection_name(), room_id, session_id, key_b64, now_ms()],
        )?;
        Ok(())
    })
}

pub fn room_key(
    ingress: &Ingress,
    room_id: &str,
    session_id: &str,
) -> anyhow::Result<Option<String>> {
    ingress.storage().read(|db| {
        Ok(db
            .query_row(
                "SELECT key_b64 FROM messaging_matrix_room_keys
                 WHERE connection=?1 AND room_id=?2 AND session_id=?3",
                params![ingress.connection_name(), room_id, session_id],
                |row| row.get(0),
            )
            .optional()?)
    })
}

pub fn latest_room_key(
    ingress: &Ingress,
    room_id: &str,
) -> anyhow::Result<Option<(String, String)>> {
    ingress.storage().read(|db| {
        Ok(db
            .query_row(
                "SELECT session_id,key_b64 FROM messaging_matrix_room_keys
                 WHERE connection=?1 AND room_id=?2 ORDER BY updated_ms DESC, session_id DESC LIMIT 1",
                params![ingress.connection_name(), room_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?)
    })
}

pub fn store_device(ingress: &Ingress, keys: &DeviceKeys) -> anyhow::Result<()> {
    ingress.storage().write(|tx| {
        tx.execute(
            "INSERT INTO messaging_matrix_devices
             (connection,user_id,device_id,curve25519,ed25519,verified,updated_ms)
             VALUES (?1,?2,?3,?4,?5,?6,?7)
             ON CONFLICT(connection,user_id,device_id) DO UPDATE SET
               curve25519=excluded.curve25519, ed25519=excluded.ed25519,
               verified=excluded.verified, updated_ms=excluded.updated_ms",
            params![
                ingress.connection_name(),
                keys.user_id,
                keys.device_id,
                keys.curve25519,
                keys.ed25519,
                keys.verified as i64,
                now_ms(),
            ],
        )?;
        Ok(())
    })
}

pub fn device(
    ingress: &Ingress,
    user_id: &str,
    device_id: &str,
) -> anyhow::Result<Option<DeviceKeys>> {
    ingress.storage().read(|db| {
        Ok(db
            .query_row(
                "SELECT user_id,device_id,curve25519,ed25519,verified
                 FROM messaging_matrix_devices WHERE connection=?1 AND user_id=?2 AND device_id=?3",
                params![ingress.connection_name(), user_id, device_id],
                |row| {
                    Ok(DeviceKeys {
                        user_id: row.get(0)?,
                        device_id: row.get(1)?,
                        curve25519: row.get(2)?,
                        ed25519: row.get(3)?,
                        verified: row.get::<_, i64>(4)? != 0,
                    })
                },
            )
            .optional()?)
    })
}

pub fn set_member(
    ingress: &Ingress,
    room_id: &str,
    user_id: &str,
    membership: &str,
) -> anyhow::Result<()> {
    ingress.storage().write(|tx| {
        tx.execute(
            "INSERT INTO messaging_matrix_members (connection,room_id,user_id,membership)
             VALUES (?1,?2,?3,?4)
             ON CONFLICT(connection,room_id,user_id) DO UPDATE SET membership=excluded.membership",
            params![ingress.connection_name(), room_id, user_id, membership],
        )?;
        Ok(())
    })
}

pub fn members(
    ingress: &Ingress,
    room_id: &str,
) -> anyhow::Result<std::collections::BTreeMap<String, String>> {
    ingress.storage().read(|db| {
        let mut query = db.prepare(
            "SELECT user_id,membership FROM messaging_matrix_members
             WHERE connection=?1 AND room_id=?2 ORDER BY user_id",
        )?;
        let rows = query
            .query_map(params![ingress.connection_name(), room_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    })
}

pub fn record_thread(ingress: &Ingress, room_id: &str, thread_id: &str) -> anyhow::Result<()> {
    ingress.storage().write(|tx| {
        tx.execute(
            "INSERT OR IGNORE INTO messaging_matrix_threads (connection,room_id,thread_id)
             VALUES (?1,?2,?3)",
            params![ingress.connection_name(), room_id, thread_id],
        )?;
        Ok(())
    })
}

pub fn bot_participated(ingress: &Ingress, room_id: &str, thread_id: &str) -> anyhow::Result<bool> {
    ingress.storage().read(|db| {
        Ok(db
            .query_row(
                "SELECT 1 FROM messaging_matrix_threads
                 WHERE connection=?1 AND room_id=?2 AND thread_id=?3",
                params![ingress.connection_name(), room_id, thread_id],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    })
}

pub fn forget_devices(ingress: &Ingress, user_id: &str) -> anyhow::Result<()> {
    ingress.storage().write(|tx| {
        tx.execute(
            "DELETE FROM messaging_matrix_devices WHERE connection=?1 AND user_id=?2",
            params![ingress.connection_name(), user_id],
        )?;
        Ok(())
    })
}

pub fn event_state(
    ingress: &Ingress,
    event_id: &str,
) -> anyhow::Result<Option<(String, Option<String>)>> {
    ingress.storage().read(|db| {
        Ok(db
            .query_row(
                "SELECT state,reason FROM messaging_matrix_events
                 WHERE connection=?1 AND event_id=?2",
                params![ingress.connection_name(), event_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?)
    })
}

#[allow(clippy::too_many_arguments)]
pub fn record_event(
    ingress: &Ingress,
    event_id: &str,
    room_id: &str,
    state: &str,
    reason: Option<&str>,
    raw: Option<&str>,
    sender: Option<&str>,
    room: Option<&Room>,
    mentioned: bool,
) -> anyhow::Result<()> {
    ingress.storage().write(|tx| {
        tx.execute(
            "INSERT INTO messaging_matrix_events
             (connection,event_id,room_id,state,reason,raw,sender,room,mentioned,received_ms)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
             ON CONFLICT(connection,event_id) DO UPDATE SET
               room_id=excluded.room_id, state=excluded.state, reason=excluded.reason,
               raw=excluded.raw, sender=excluded.sender, room=excluded.room,
               mentioned=excluded.mentioned",
            params![
                ingress.connection_name(),
                event_id,
                room_id,
                state,
                reason,
                raw,
                sender,
                room.map(serde_json::to_string).transpose()?,
                mentioned as i64,
                now_ms(),
            ],
        )?;
        Ok(())
    })
}

pub fn pending_events(
    ingress: &Ingress,
    room_id: Option<&str>,
) -> anyhow::Result<Vec<PendingEvent>> {
    ingress.storage().read(|db| {
        let mut query = db.prepare(
            "SELECT event_id,room_id,raw,sender,received_ms
             FROM messaging_matrix_events
             WHERE connection=?1 AND state='pending' AND (?2 IS NULL OR room_id=?2)
             ORDER BY received_ms, event_id",
        )?;
        let rows = query
            .query_map(params![ingress.connection_name(), room_id], |row| {
                Ok(PendingEvent {
                    event_id: row.get(0)?,
                    room_id: row.get(1)?,
                    raw: row.get(2)?,
                    sender: row.get(3)?,
                    received_ms: row.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    })
}

pub fn pending_count(ingress: &Ingress) -> anyhow::Result<i64> {
    ingress.storage().read(|db| {
        Ok(db.query_row(
            "SELECT count(*) FROM messaging_matrix_events WHERE connection=?1 AND state='pending'",
            [ingress.connection_name()],
            |row| row.get(0),
        )?)
    })
}

pub fn store_batch(
    ingress: &Ingress,
    batch_id: &str,
    previous: Option<&str>,
    next_batch: &str,
    payload: &str,
) -> anyhow::Result<bool> {
    ingress.storage().write(|tx| {
        let inserted = tx.execute(
            "INSERT OR IGNORE INTO messaging_matrix_batches
             (connection,batch_id,previous,next_batch,payload,committed,received_ms)
             VALUES (?1,?2,?3,?4,?5,0,?6)",
            params![
                ingress.connection_name(),
                batch_id,
                previous,
                next_batch,
                payload,
                now_ms(),
            ],
        )?;
        Ok(inserted == 1)
    })
}

pub fn uncommitted_batches(ingress: &Ingress) -> anyhow::Result<Vec<BatchRow>> {
    ingress.storage().read(|db| {
        let mut query = db.prepare(
            "SELECT batch_id,previous,next_batch,payload FROM messaging_matrix_batches
             WHERE connection=?1 AND committed=0 ORDER BY received_ms, batch_id",
        )?;
        let rows = query
            .query_map([ingress.connection_name()], |row| {
                Ok(BatchRow {
                    batch_id: row.get(0)?,
                    previous: row.get(1)?,
                    next_batch: row.get(2)?,
                    payload: row.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    })
}

pub fn mark_batch_committed(ingress: &Ingress, batch_id: &str) -> anyhow::Result<()> {
    ingress.storage().write(|tx| {
        tx.execute(
            "UPDATE messaging_matrix_batches SET committed=1 WHERE connection=?1 AND batch_id=?2",
            params![ingress.connection_name(), batch_id],
        )?;
        Ok(())
    })
}

// Pruning only bounds the local journal; committed batch rows are not
// observable through the messaging contract.
#[cfg_attr(test, mutants::skip)]
pub fn prune_batches(ingress: &Ingress) -> anyhow::Result<()> {
    ingress.storage().write(|tx| {
        tx.execute(
            "DELETE FROM messaging_matrix_batches
             WHERE connection=?1 AND committed=1 AND batch_id NOT IN (
               SELECT batch_id FROM messaging_matrix_batches
               WHERE connection=?1 AND committed=1 ORDER BY received_ms DESC LIMIT 16)",
            [ingress.connection_name()],
        )?;
        Ok(())
    })
}

pub fn transaction(
    ingress: &Ingress,
    txn_id: &str,
) -> anyhow::Result<Option<(String, String, Option<String>)>> {
    ingress.storage().read(|db| {
        Ok(db
            .query_row(
                "SELECT room_id,request_hash,event_id FROM messaging_matrix_transactions
                 WHERE connection=?1 AND txn_id=?2",
                params![ingress.connection_name(), txn_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?)
    })
}

// Transactions are deduplicated against the homeserver's own idempotency
// table; a confirmed send is never retried, so the stored event_id is only
// insurance for crashes the harness cannot express.
#[cfg_attr(test, mutants::skip)]
pub fn record_transaction(
    ingress: &Ingress,
    txn_id: &str,
    room_id: &str,
    event_type: &str,
    request_hash: &str,
    event_id: Option<&str>,
) -> anyhow::Result<()> {
    ingress.storage().write(|tx| {
        tx.execute(
            "INSERT INTO messaging_matrix_transactions
             (connection,txn_id,room_id,event_type,request_hash,event_id,created_ms)
             VALUES (?1,?2,?3,?4,?5,?6,?7)
             ON CONFLICT(connection,txn_id) DO UPDATE SET event_id=COALESCE(excluded.event_id, event_id)",
            params![
                ingress.connection_name(),
                txn_id,
                room_id,
                event_type,
                request_hash,
                event_id,
                now_ms(),
            ],
        )?;
        Ok(())
    })
}
