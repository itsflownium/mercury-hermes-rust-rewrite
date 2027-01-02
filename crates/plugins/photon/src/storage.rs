use mercury_gateway_core::messaging::{
    GatewayError, Ingress, Response, Room, SendAttempt,
    runtime::{db, now},
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub(super) const TABLE: &str = "
CREATE TABLE IF NOT EXISTS messaging_photon_stream (
    connection TEXT PRIMARY KEY,
    cursor TEXT,
    updated_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS messaging_photon_prompts (
    connection TEXT NOT NULL,
    message_id TEXT NOT NULL,
    action_id TEXT NOT NULL,
    space_id TEXT NOT NULL,
    room TEXT NOT NULL,
    kind TEXT NOT NULL,
    options TEXT NOT NULL,
    expires_ms INTEGER NOT NULL,
    PRIMARY KEY(connection, message_id)
);
CREATE TABLE IF NOT EXISTS messaging_photon_sends (
    connection TEXT NOT NULL,
    delivery TEXT NOT NULL,
    part INTEGER NOT NULL,
    attempt INTEGER NOT NULL,
    account TEXT NOT NULL,
    space_id TEXT NOT NULL,
    operation_key TEXT NOT NULL,
    kind TEXT NOT NULL,
    receipt TEXT,
    state TEXT NOT NULL,
    PRIMARY KEY(connection, delivery, part, attempt)
);
CREATE TABLE IF NOT EXISTS messaging_photon_outbound (
    connection TEXT NOT NULL,
    message_id TEXT NOT NULL,
    room TEXT NOT NULL,
    operation_key TEXT NOT NULL,
    kind TEXT NOT NULL,
    PRIMARY KEY(connection, message_id)
);
";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct PromptOption {
    pub label: String,
    pub response: Response,
}

#[derive(Clone, Debug)]
pub(super) struct PromptBinding {
    pub action_id: String,
    pub space_id: String,
    pub room: Room,
    pub options: Vec<PromptOption>,
    pub expires_ms: i64,
}

#[derive(Clone, Debug)]
pub(super) struct Reservation {
    pub account: String,
    pub space_id: String,
    pub operation_key: String,
    pub kind: String,
    pub state: String,
    pub receipt: Option<String>,
}

#[derive(Clone, Debug)]
pub(super) struct Outbound {
    pub room: Room,
}

pub(super) fn operation_key(attempt: &SendAttempt) -> Result<String, GatewayError> {
    mercury_gateway_core::messaging::storage::key(
        "photon-op",
        &(&attempt.delivery_id, attempt.part),
    )
    .map_err(|_| GatewayError::Invalid)
}

pub(super) fn record_stream_offset(ingress: &Ingress, cursor: &str) -> Result<(), GatewayError> {
    ingress.checked(false, |_| {
        db(ingress.storage().write(|tx| {
            tx.execute(
                "INSERT INTO messaging_photon_stream(connection,cursor,updated_ms) VALUES(?1,?2,?3)
                 ON CONFLICT(connection) DO UPDATE SET cursor=excluded.cursor,updated_ms=excluded.updated_ms",
                params![ingress.connection_name(), cursor, now()],
            )?;
            Ok(())
        }))
    })
}

pub(super) fn reserve(
    ingress: &Ingress,
    attempt: &SendAttempt,
    operation_key: &str,
    kind: &str,
) -> Result<Reservation, GatewayError> {
    let account = ingress
        .installation()
        .map(|proof| proof.installation.clone())
        .unwrap_or_default();
    let space_id = attempt.payload.room.chat.clone();
    let connection = ingress.connection_name().to_owned();
    ingress.checked(true, |_| {
        db(ingress.storage().write(|tx| {
            let mut query = tx.prepare(
                "SELECT state,receipt,account,space_id,operation_key,kind FROM messaging_photon_sends
                 WHERE connection=?1 AND delivery=?2 AND part=?3 ORDER BY attempt DESC",
            )?;
            let rows = query
                .query_map(params![connection, attempt.delivery_id, attempt.part], |row| {
                    Ok(Reservation {
                        state: row.get(0)?,
                        receipt: row.get(1)?,
                        account: row.get(2)?,
                        space_id: row.get(3)?,
                        operation_key: row.get(4)?,
                        kind: row.get(5)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if let Some(done) = rows
                .iter()
                .find(|row| matches!(row.state.as_str(), "accepted" | "confirmed"))
            {
                return Ok(done.clone());
            }
            if rows
                .iter()
                .any(|row| matches!(row.state.as_str(), "sending" | "uncertain"))
            {
                let pending = rows
                    .iter()
                    .find(|row| matches!(row.state.as_str(), "sending" | "uncertain"))
                    .cloned()
                    .expect("pending row");
                return Ok(pending);
            }
            let saved = tx.execute(
                "INSERT INTO messaging_photon_sends
                    (connection,delivery,part,attempt,account,space_id,operation_key,kind,receipt,state)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,NULL,'sending')
                 ON CONFLICT(connection,delivery,part,attempt) DO UPDATE SET
                    account=excluded.account,space_id=excluded.space_id,
                    operation_key=excluded.operation_key,kind=excluded.kind,receipt=NULL,state='sending'",
                params![
                    connection,
                    attempt.delivery_id,
                    attempt.part,
                    attempt.attempt,
                    account,
                    space_id,
                    operation_key,
                    kind
                ],
            )?;
            let _ = saved;
            Ok(Reservation {
                account: account.clone(),
                space_id: space_id.clone(),
                operation_key: operation_key.to_owned(),
                kind: kind.to_owned(),
                state: "reserved".into(),
                receipt: None,
            })
        }))
    })
}

pub(super) fn record_result(
    ingress: &Ingress,
    attempt: &SendAttempt,
    state: &str,
    receipt: Option<&str>,
) -> Result<(), GatewayError> {
    ingress.checked(false, |_| {
        db(ingress.storage().write(|tx| {
            tx.execute(
                "UPDATE messaging_photon_sends SET state=?5,receipt=?6
                 WHERE connection=?1 AND delivery=?2 AND part=?3 AND attempt=?4",
                params![
                    ingress.connection_name(),
                    attempt.delivery_id,
                    attempt.part,
                    attempt.attempt,
                    state,
                    receipt
                ],
            )?;
            Ok(())
        }))
    })
}

pub(super) fn record_outbound(
    ingress: &Ingress,
    message_id: &str,
    room: &Room,
    operation_key: &str,
    kind: &str,
) -> Result<(), GatewayError> {
    let room = serde_json::to_string(room).map_err(|_| GatewayError::Invalid)?;
    ingress.checked(false, |_| {
        db(ingress.storage().write(|tx| {
            tx.execute(
                "INSERT INTO messaging_photon_outbound(connection,message_id,room,operation_key,kind)
                 VALUES(?1,?2,?3,?4,?5)
                 ON CONFLICT(connection,message_id) DO UPDATE SET
                    room=excluded.room,operation_key=excluded.operation_key,kind=excluded.kind",
                params![
                    ingress.connection_name(),
                    message_id,
                    room,
                    operation_key,
                    kind
                ],
            )?;
            // Only authenticated acceptance can make a staged poll actionable.
            if kind == "poll" {
                tx.execute(
                    "UPDATE messaging_photon_prompts SET message_id=?3,kind='prompt'
                     WHERE connection=?1 AND message_id=?2 AND kind='pending' AND room=?4",
                    params![ingress.connection_name(), format!("pending:{operation_key}"), message_id, room],
                )?;
            }
            Ok(())
        }))
    })
}

pub(super) fn outbound(
    ingress: &Ingress,
    message_id: &str,
) -> Result<Option<Outbound>, GatewayError> {
    ingress.checked(true, |_| {
        db(ingress.storage().read(|db| {
            let row: Option<String> = db
                .query_row(
                    "SELECT room FROM messaging_photon_outbound
                     WHERE connection=?1 AND message_id=?2",
                    params![ingress.connection_name(), message_id],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(room) = row else {
                return Ok(None);
            };
            Ok(Some(Outbound {
                room: serde_json::from_str(&room).map_err(anyhow::Error::from)?,
            }))
        }))
    })
}

pub(super) fn reservation(
    ingress: &Ingress,
    delivery: &str,
    part: u32,
    attempt: u32,
) -> Result<Option<Reservation>, GatewayError> {
    ingress.checked(true, |_| {
        db(ingress.storage().read(|db| {
            Ok(db
                .query_row(
                    "SELECT account,space_id,operation_key,kind,state,receipt FROM messaging_photon_sends
                     WHERE connection=?1 AND delivery=?2 AND part=?3 AND attempt=?4",
                    params![ingress.connection_name(), delivery, part, attempt],
                    |row| {
                        Ok(Reservation {
                            account: row.get(0)?,
                            space_id: row.get(1)?,
                            operation_key: row.get(2)?,
                            kind: row.get(3)?,
                            state: row.get(4)?,
                            receipt: row.get(5)?,
                        })
                    },
                )
                .optional()?)
        }))
    })
}

pub(super) fn confirm(
    ingress: &Ingress,
    delivery: &str,
    part: u32,
    attempt: u32,
    receipt: &str,
) -> Result<(), GatewayError> {
    ingress.checked(false, |_| {
        db(ingress.storage().write(|tx| {
            tx.execute(
                "UPDATE messaging_photon_sends SET state='confirmed',receipt=?5
                 WHERE connection=?1 AND delivery=?2 AND part=?3 AND attempt=?4",
                params![ingress.connection_name(), delivery, part, attempt, receipt],
            )?;
            Ok(())
        }))
    })
}

pub(super) fn retry(
    ingress: &Ingress,
    delivery: &str,
    part: u32,
    attempt: u32,
) -> Result<(), GatewayError> {
    ingress.checked(false, |_| {
        db(ingress.storage().write(|tx| {
            tx.execute(
                "UPDATE messaging_photon_sends SET state='retryable'
                 WHERE connection=?1 AND delivery=?2 AND part=?3 AND attempt=?4",
                params![ingress.connection_name(), delivery, part, attempt],
            )?;
            Ok(())
        }))
    })
}

pub(super) fn stage_prompt(
    ingress: &Ingress,
    operation_key: &str,
    action_id: &str,
    space_id: &str,
    room: &Room,
    options: &[PromptOption],
    lifetime: Duration,
) -> Result<(), GatewayError> {
    let room = serde_json::to_string(room).map_err(|_| GatewayError::Invalid)?;
    let options = serde_json::to_string(options).map_err(|_| GatewayError::Invalid)?;
    let expires = now().saturating_add(i64::try_from(lifetime.as_millis()).unwrap_or(i64::MAX));
    ingress.checked(false, |_| {
        db(ingress.storage().write(|tx| {
            tx.execute(
                "DELETE FROM messaging_photon_prompts WHERE connection=?1 AND expires_ms<=?2",
                params![ingress.connection_name(), now()],
            )?;
            tx.execute(
                "INSERT INTO messaging_photon_prompts
                    (connection,message_id,action_id,space_id,room,kind,options,expires_ms)
                 VALUES(?1,?2,?3,?4,?5,'pending',?6,?7)
                 ON CONFLICT(connection,message_id) DO UPDATE SET
                    action_id=excluded.action_id,space_id=excluded.space_id,room=excluded.room,
                    kind=excluded.kind,options=excluded.options,expires_ms=excluded.expires_ms",
                params![
                    ingress.connection_name(),
                    format!("pending:{operation_key}"),
                    action_id,
                    space_id,
                    room,
                    options,
                    expires
                ],
            )?;
            Ok(())
        }))
    })
}

pub(super) fn prompt(
    ingress: &Ingress,
    message_id: &str,
) -> Result<Option<PromptBinding>, GatewayError> {
    ingress.checked(true, |_| {
        db(ingress.storage().read(|db| {
            let row: Option<(String, String, String, String, i64)> = db
                .query_row(
                    "SELECT action_id,space_id,room,options,expires_ms FROM messaging_photon_prompts
                     WHERE connection=?1 AND message_id=?2 AND kind='prompt'",
                    params![ingress.connection_name(), message_id],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                        ))
                    },
                )
                .optional()?;
            let Some((action_id, space_id, room, options, expires_ms)) = row else {
                return Ok(None);
            };
            if expires_ms <= now() {
                return Ok(None);
            }
            let room: Room = serde_json::from_str(&room).map_err(anyhow::Error::from)?;
            let options: Vec<PromptOption> =
                serde_json::from_str(&options).map_err(anyhow::Error::from)?;
            Ok(Some(PromptBinding {
                action_id,
                space_id,
                room,
                options,
                expires_ms,
            }))
        }))
    })
}
