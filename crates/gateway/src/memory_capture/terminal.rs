use super::*;

impl Shared {
    pub(super) fn terminal_memory_source(&self, id: &str) -> Result<bool> {
        let deletion = self.library.memory_deletion_source(id)?;
        #[cfg(feature = "reliquary")]
        if let Some(protected) = deletion.protected {
            if !self.governed_memory_selected()? {
                return Ok(false);
            }
            let deletion: ProtectedDeletion = serde_json::from_value(protected)?;
            if let Some(head) = deletion.preceding_head {
                self.change_protected_source(
                    &deletion.actor,
                    id,
                    head,
                    &format!("delete-{id}"),
                    None,
                    true,
                )?;
            }
            return Ok(true);
        }
        if self.requires_governed_memory()? {
            return Ok(false);
        }
        let Some(slot) = self.memory.slot_for_audience(deletion.roster.as_ref())? else {
            return Ok(false);
        };
        Ok(slot
            .with_selected(|memory| memory.terminal_source(id, &self.provider()))
            .transpose()?
            .unwrap_or(false))
    }

    pub(in super::super) async fn deliver_memory_deletion(
        self: &Arc<Self>,
        session_id: &str,
    ) -> Result<bool> {
        let shared = self.clone();
        let session_id = session_id.to_owned();
        tokio::task::spawn_blocking(move || -> Result<bool> {
            if !shared
                .library
                .pending_memory_deletions()?
                .contains(&session_id)
            {
                return Ok(true);
            }
            let synced = shared.terminal_memory_source(&session_id)?;
            if synced {
                shared.library.acknowledge_memory_deletion(&session_id)?;
            }
            Ok(synced)
        })
        .await?
    }
}
