//! Remote Inbox actions carry their originating connection. This view never opens a local store.
use super::Connection;
use crate::i18n::tr;
use iced::Task;
use mercury_engine::cron::{INBOX_LIST_LIMIT, InboxItem, InboxPage};
use serde_json::{Value, json};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub enum Action {
    Refresh,
    More(u64),
    Read(u64, String),
    Run(u64),
    Chat(u64, String),
    Located(u64, u64, String, Result<Value, String>),
    Loaded(u64, Result<InboxPage, String>),
    Details(u64, Result<Value, String>),
}

#[derive(Default)]
pub struct Inbox {
    owner: Option<Arc<Connection>>,
    pub(crate) request: u64,
    pub(crate) busy: bool,
    pub(crate) page: InboxPage,
    selected: Option<String>,
    pub(crate) run: Option<Value>,
    pub(crate) run_error: Option<String>,
    pub(crate) error: Option<String>,
}

impl Inbox {
    pub fn matches(&self, connection: &Arc<Connection>) -> bool {
        self.owner
            .as_ref()
            .is_some_and(|c| Arc::ptr_eq(c, connection))
    }

    pub(crate) fn item(&self) -> Option<&InboxItem> {
        self.page
            .items
            .iter()
            .find(|i| Some(&i.id) == self.selected.as_ref())
    }

    pub fn chat(&self, request: u64, id: &str) -> bool {
        request == self.request
            && self.item().is_some_and(|i| {
                i.session_id.as_deref() == Some(id) || i.routine_session_id.as_deref() == Some(id)
            })
    }

    pub fn start_lookup(&mut self) -> u64 {
        self.request = self.request.wrapping_add(1);
        self.request
    }

    fn begin(&mut self) -> u64 {
        self.start_lookup();
        self.busy = true;
        self.error = None;
        self.run = None;
        self.run_error = None;
        self.request
    }

    fn load(
        &mut self,
        connection: Arc<Connection>,
        more: bool,
        read: Option<String>,
    ) -> Task<Action> {
        let count = self.page.items.len().max(INBOX_LIST_LIMIT);
        let wanted = if more {
            count.saturating_add(INBOX_LIST_LIMIT)
        } else {
            count
        };
        let token = self.begin();
        Task::perform(
            fetch(connection, wanted, read, self.selected.clone()),
            move |result| Action::Loaded(token, result),
        )
    }

    pub fn update(&mut self, connection: Option<Arc<Connection>>, action: Action) -> Task<Action> {
        // The stock socket is shared. Inbox methods have no profile selector, so a
        // named sibling would otherwise read and acknowledge the default Inbox.
        let Some(conn) = connection
            .filter(|c| c.route.view_key().is_some() && c.route.stock_profile().is_none())
        else {
            self.reset(None);
            self.error = Some(tr("Remote Inbox unavailable").into());
            return Task::none();
        };
        if !self.matches(&conn) {
            if !matches!(action, Action::Refresh) {
                return Task::none();
            }
            self.reset(Some(conn.clone()));
        }
        match action {
            Action::Refresh => return self.load(conn, false, None),
            Action::More(token) if token == self.request && !self.busy => {
                return self.load(conn, true, None);
            }
            Action::Read(token, id) if token == self.request && !self.busy => {
                if self.page.items.iter().any(|i| i.id == id) {
                    self.selected = Some(id.clone());
                    return self.load(conn, false, Some(id));
                }
            }
            Action::Run(token) if token == self.request && !self.busy => {
                let Some(item) = self.item().cloned() else {
                    return Task::none();
                };
                let request = self.begin();
                return Task::perform(fetch_run(conn, item), move |result| {
                    Action::Details(request, result)
                });
            }
            Action::Loaded(token, result) if token == self.request => {
                self.busy = false;
                match result {
                    Ok(page) => {
                        self.page = page;
                        if self.item().is_none() {
                            self.selected = None;
                        }
                    }
                    Err(error) => self.error = Some(error),
                }
            }
            Action::Details(token, result) if token == self.request => {
                self.busy = false;
                match result {
                    Ok(run) => self.run = Some(run),
                    Err(error) => self.run_error = Some(error),
                }
            }
            _ => {}
        }
        Task::none()
    }

    fn reset(&mut self, owner: Option<Arc<Connection>>) {
        *self = Self {
            owner,
            request: self.request.wrapping_add(1),
            ..Self::default()
        };
    }
}

fn read_confirmed(ack: &Value, id: &str) -> bool {
    ack["id"] == id && ack["unread"] == false
}

fn append_page(page: &mut InboxPage, next: InboxPage, offset: usize) -> Result<(), String> {
    if next.offset != offset || next.next_offset.is_some_and(|n| n <= offset) {
        return Err(tr("Remote Inbox unavailable").into());
    }
    page.total_count = next.total_count;
    page.unread_count = next.unread_count;
    page.next_offset = next.next_offset;
    for item in next.items {
        if !page.items.iter().any(|old| old.id == item.id) {
            page.items.push(item);
        }
    }
    Ok(())
}

async fn fetch(
    conn: Arc<Connection>,
    wanted: usize,
    read: Option<String>,
    selected: Option<String>,
) -> Result<InboxPage, String> {
    if let Some(id) = read {
        let ack = conn
            .request("inbox.read", json!({"id":id,"read":true}))
            .await?;
        if !read_confirmed(&ack, &id) {
            return Err(tr("Remote Inbox unavailable").into());
        }
    }
    // Re-read the visible prefix so another client's read state and shifted page
    // boundaries are reflected together. Never duplicate an item across pages.
    let mut page = InboxPage::default();
    let mut offset = 0;
    let mut total = None;
    loop {
        let value = conn
            .request(
                "inbox.list",
                json!({"offset":offset,"limit":INBOX_LIST_LIMIT}),
            )
            .await?;
        let next: InboxPage =
            serde_json::from_value(value).map_err(|_| tr("Remote Inbox unavailable"))?;
        append_page(&mut page, next, offset)?;
        // A new result may have shifted the selected row onto the next page.
        let end = *total.get_or_insert(page.total_count);
        let missing = selected
            .as_ref()
            .is_some_and(|id| !page.items.iter().any(|i| &i.id == id));
        let limit = if missing { wanted.max(end) } else { wanted };
        let Some(n) = page.next_offset.filter(|n| *n < limit) else {
            return Ok(page);
        };
        offset = n;
    }
}

pub async fn locate(conn: Arc<Connection>, id: String) -> Result<Value, String> {
    conn.request(
        "session.list",
        json!({"scope":"stored","query":id,"include_hidden":true,"archive":"all"}),
    )
    .await
}

async fn fetch_run(conn: Arc<Connection>, item: InboxItem) -> Result<Value, String> {
    let params = match &item.session_id {
        Some(id) => json!({"session_id":id,"admission_id":item.run_id}),
        None => json!({"job_id":item.job_id,"run_id":item.run_id}),
    };
    let reply = conn.request("cron.status", params).await?;
    exact_run(&reply, &item)
}

fn exact_run(reply: &Value, item: &InboxItem) -> Result<Value, String> {
    let rows = reply["runs"].as_array().into_iter().flatten();
    std::iter::once(&reply["run"])
        .chain(rows)
        .find(|r| r["run_id"] == item.run_id && r["job_id"] == item.job_id)
        .cloned()
        .ok_or_else(|| tr("Remote run unavailable").into())
}

#[cfg(test)]
pub(crate) mod remote_inbox_tests;
