use super::{Element, Fill, button, column, container, row, scrollable, text, tr};
use crate::remote::inbox::{Action, Inbox};

impl Inbox {
    pub fn list(&self, current: bool) -> Element<'_, Action> {
        let mut rows = column![button(tr("Refresh")).on_press(Action::Refresh)].spacing(8);
        if current {
            rows =
                rows.push(text(format!("{} · {}", tr("Inbox"), self.page.unread_count)).size(15));
            for item in &self.page.items {
                let dot = if item.unread { "● " } else { "" };
                rows = rows.push(
                    button(
                        column![
                            text(format!("{dot}{}", item.job_name)).size(14),
                            text(&item.preview).size(12)
                        ]
                        .spacing(4),
                    )
                    .width(Fill)
                    .on_press_maybe(
                        (!self.busy).then(|| Action::Read(self.request, item.id.clone())),
                    ),
                );
            }
            if self.page.next_offset.is_some() {
                rows = rows.push(
                    button(tr("Load older results"))
                        .on_press_maybe((!self.busy).then_some(Action::More(self.request))),
                );
            }
        }
        scrollable(rows).height(Fill).into()
    }

    pub fn detail(&self, current: bool) -> Element<'_, Action> {
        let mut body = column![text(tr("Inbox")).size(22)].spacing(10);
        if !current || self.error.is_some() {
            body = body
                .push(text(tr("Remote Inbox unavailable")))
                .push(button(tr("Refresh")).on_press(Action::Refresh));
            if current && let Some(reason) = &self.error {
                body = body.push(text(reason).size(13));
            }
        } else if self.busy {
            body = body.push(text(tr("Loading Inbox...")));
        } else if let Some(item) = self.item() {
            let mut links =
                column![button(tr("Show run")).on_press(Action::Run(self.request))].spacing(6);
            for (id, label) in [
                (&item.session_id, tr("Open result chat")),
                (&item.routine_session_id, tr("Routine chat")),
            ] {
                if let Some(id) = id {
                    links =
                        links.push(button(label).on_press(Action::Chat(self.request, id.clone())));
                }
            }
            body = body
                .push(text(&item.job_name).size(18))
                .push(text(&item.delivered_at).size(12))
                .push(links);
            if let Some(run) = &self.run {
                body = body
                    .push(text(format!(
                        "{} · {}",
                        item.run_id,
                        run["status"].as_str().unwrap_or_default()
                    )))
                    .push(text(run["finished_at"].as_str().unwrap_or_default()).size(12));
            }
            if let Some(error) = &self.run_error {
                body = body.push(text(format!("{} · {error}", item.run_id)));
            }
            body = body.push(text(&item.output).size(14));
        } else {
            body = body.push(text(if self.page.items.is_empty() {
                tr("No results yet")
            } else {
                tr("Select a result")
            }));
        }
        container(scrollable(body).height(Fill))
            .padding(16)
            .width(Fill)
            .height(Fill)
            .into()
    }

    pub fn view(&self, current: bool) -> Element<'_, Action> {
        row![
            container(self.list(current)).width(260),
            self.detail(current)
        ]
        .spacing(12)
        .height(Fill)
        .into()
    }
}
