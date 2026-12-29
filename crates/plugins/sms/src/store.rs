use mercury_gateway_core::messaging::Ingress;
use rusqlite::{OptionalExtension, params};

pub(super) const TABLE: &str = "
CREATE TABLE IF NOT EXISTS messaging_sms_consent_events (
    connection TEXT NOT NULL,
    sid TEXT NOT NULL,
    PRIMARY KEY (connection, sid)
);
CREATE TABLE IF NOT EXISTS messaging_sms_consent (
    connection TEXT NOT NULL,
    peer TEXT NOT NULL,
    opted_out INTEGER NOT NULL,
    PRIMARY KEY (connection, peer)
);
CREATE TABLE IF NOT EXISTS messaging_sms_messages (
    connection TEXT NOT NULL,
    sid TEXT NOT NULL,
    peer TEXT NOT NULL,
    delivery TEXT NOT NULL,
    part INTEGER NOT NULL,
    attempt INTEGER NOT NULL,
    status TEXT NOT NULL,
    PRIMARY KEY (connection, sid)
);";

pub(super) struct MessageRecord {
    pub peer: String,
    pub status: String,
}

pub(super) fn read_opted_out(ingress: &Ingress, peer: &str) -> anyhow::Result<bool> {
    ingress.storage().read(|db| {
        let value = db
            .query_row(
                "SELECT opted_out FROM messaging_sms_consent WHERE connection = ?1 AND peer = ?2",
                params![ingress.connection_name(), peer],
                |row| row.get::<_, i64>(0),
            )
            .optional()?;
        Ok(value.unwrap_or(0) != 0)
    })
}

pub(super) fn write_opted_out(
    ingress: &Ingress,
    peer: &str,
    sid: &str,
    opted_out: bool,
) -> anyhow::Result<()> {
    ingress.storage().write(|tx| {
        if tx.execute(
            "INSERT INTO messaging_sms_consent_events (connection, sid) VALUES (?1,?2)
             ON CONFLICT(connection, sid) DO NOTHING",
            params![ingress.connection_name(), sid],
        )? == 0 {
            return Ok(());
        }
        tx.execute(
            "INSERT INTO messaging_sms_consent (connection, peer, opted_out) VALUES (?1,?2,?3)
             ON CONFLICT(connection, peer) DO UPDATE SET opted_out = excluded.opted_out",
            params![ingress.connection_name(), peer, i64::from(opted_out)],
        )?;
        Ok(())
    })
}

pub(super) fn record_message(
    ingress: &Ingress,
    sid: &str,
    peer: &str,
    delivery: &str,
    part: u32,
    attempt: u32,
    status: &str,
) -> anyhow::Result<()> {
    ingress.storage().write(|tx| {
        tx.execute(
            "INSERT INTO messaging_sms_messages
                (connection, sid, peer, delivery, part, attempt, status)
             VALUES (?1,?2,?3,?4,?5,?6,?7)
             ON CONFLICT(connection, sid) DO UPDATE SET status = excluded.status",
            params![
                ingress.connection_name(),
                sid,
                peer,
                delivery,
                part,
                attempt,
                status
            ],
        )?;
        Ok(())
    })
}

pub(super) fn read_message(ingress: &Ingress, sid: &str) -> anyhow::Result<Option<MessageRecord>> {
    ingress.storage().read(|db| {
        Ok(db
            .query_row(
                "SELECT peer, status
                 FROM messaging_sms_messages WHERE connection = ?1 AND sid = ?2",
                params![ingress.connection_name(), sid],
                |row| {
                    Ok(MessageRecord {
                        peer: row.get(0)?,
                        status: row.get(1)?,
                    })
                },
            )
            .optional()?)
    })
}

pub(super) fn update_status(
    ingress: &Ingress,
    sid: &str,
    status: &str,
) -> anyhow::Result<Option<String>> {
    let Some(record) = read_message(ingress, sid)? else {
        return Ok(None);
    };
    if is_terminal(&record.status) || status_rank(status) < status_rank(&record.status) {
        return Ok(None);
    }
    if record.status == status {
        return Ok(None);
    }
    ingress.storage().write(|tx| {
        tx.execute(
            "UPDATE messaging_sms_messages SET status = ?3 WHERE connection = ?1 AND sid = ?2",
            params![ingress.connection_name(), sid, status],
        )?;
        Ok(())
    })?;
    Ok(Some(record.peer))
}

pub(super) fn status_rank(status: &str) -> u8 {
    match status {
        "queued" | "accepted" | "scheduled" => 1,
        "sending" | "sent" => 2,
        "delivered" | "read" => 3,
        "failed" | "undelivered" | "canceled" | "partially_delivered" => 3,
        _ => 0,
    }
}

pub(super) fn is_terminal(status: &str) -> bool {
    matches!(
        status,
        "delivered" | "read" | "failed" | "undelivered" | "canceled" | "partially_delivered"
    )
}
