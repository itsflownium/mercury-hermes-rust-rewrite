use mercury_gateway_core::messaging::Ingress;
use rusqlite::{OptionalExtension, params};

pub(super) const TABLE: &str = "
CREATE TABLE IF NOT EXISTS messaging_teams_state (
    connection TEXT NOT NULL,
    conversation TEXT NOT NULL,
    service_url TEXT NOT NULL,
    PRIMARY KEY (connection, conversation)
);";

pub(super) fn read_service_url(
    ingress: &Ingress,
    conversation: &str,
) -> anyhow::Result<Option<String>> {
    ingress.storage().read(|db| {
        Ok(db
            .query_row(
                "SELECT service_url FROM messaging_teams_state WHERE connection = ?1 AND conversation = ?2",
                params![ingress.connection_name(), conversation],
                |row| row.get(0),
            )
            .optional()?)
    })
}

pub(super) fn write_service_url(
    ingress: &Ingress,
    conversation: &str,
    service_url: &str,
) -> anyhow::Result<()> {
    ingress.storage().write(|tx| {
        tx.execute(
            "INSERT INTO messaging_teams_state (connection, conversation, service_url)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(connection, conversation) DO UPDATE SET service_url = excluded.service_url",
            params![ingress.connection_name(), conversation, service_url],
        )?;
        Ok(())
    })
}
