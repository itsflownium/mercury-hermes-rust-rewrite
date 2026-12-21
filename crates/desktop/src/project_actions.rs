use super::*;

impl Mercury {
    /// The machine and profile a project folder is chosen for.
    pub(super) fn project_owner(&self) -> ProjectOwner {
        (
            self.connections.config.mode,
            self.chat.route_event_key(),
            self.library
                .as_ref()
                .map(|library| library.root().to_owned()),
        )
    }
    /// Projects are folders on this computer. Says so when another machine is selected.
    pub(super) fn local_projects(&mut self) -> bool {
        let local = self.connections.config.mode == connections::Mode::Local;
        if !local {
            self.error(tr("Folders on this computer can only be added as projects while This computer is selected."));
        }
        local
    }
    /// Switching machine or profile is a message, so the one after it finds a picker request the
    /// selection has left and drops it. Returning to that selection later cannot revive it.
    pub(super) fn retire_stale_project_folder(&mut self) {
        if self.project_folder.is_open() {
            let owner = self.project_owner();
            self.project_folder.retire_unless(&owner);
        }
    }
    /// The palette's Open Folder: refused before leaving the current screen when it cannot run.
    pub(super) fn open_folder_as_project(&mut self) -> Task<Message> {
        if self.running || !self.local_projects() {
            return Task::none();
        }
        self.screen = Screen::Workspaces;
        self.browse_project_folder(true)
    }
    pub(super) fn browse_project_folder(&mut self, add: bool) -> Task<Message> {
        if self.running || !self.local_projects() {
            return Task::none();
        }
        let Some(id) = self.project_folder.open(self.project_owner(), add) else {
            return Task::none();
        };
        Task::perform(
            async {
                tokio::task::spawn_blocking(|| choose_folder(picker::choose))
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|r| r)
            },
            move |chosen| Message::FolderChosen(id, chosen),
        )
    }
    pub(super) fn project_folder_chosen(
        &mut self,
        id: u64,
        chosen: Result<Option<PathBuf>, String>,
    ) -> Task<Message> {
        let Some(add) = self.project_folder.settle(id, &self.project_owner()) else {
            return Task::none();
        };
        match chosen {
            Ok(Some(path)) => {
                self.workspace_path = path.to_string_lossy().into_owned();
                if add {
                    return self.add_project_folder();
                }
            }
            Ok(None) => {}
            Err(error) => self.error(error),
        }
        Task::none()
    }
    pub(super) fn add_project_folder(&mut self) -> Task<Message> {
        if self.running || !self.local_projects() {
            return Task::none();
        }
        let Some(library) = &self.library else {
            return Task::none();
        };
        match library.add_project(&expand_path(self.workspace_path.trim())) {
            Ok(project) => {
                let root = library.root().to_owned();
                self.projects = library.projects().unwrap_or_default();
                self.workspace_path.clear();
                Task::batch([
                    self.update(Message::SelectWorkspace(Some(project.id))),
                    self.sync_workspace_memory(root),
                ])
            }
            Err(error) => {
                self.error(crate::tr_format!(
                    "Could not add workspace: {error:#}",
                    "无法添加工作区：{error:#}",
                    "無法新增工作區：{error:#}"
                ));
                Task::none()
            }
        }
    }
    pub(super) fn show_memory_recall(&mut self, status: mercury_engine::RecallStatus) {
        if status.count == 0 {
            self.note(format!("{} recalled context", status.provider_label));
        } else {
            let noun = if status.count == 1 {
                "memory"
            } else {
                "memories"
            };
            self.note(format!(
                "{} recalled {} {noun}",
                status.provider_label, status.count
            ));
        }
    }
}
