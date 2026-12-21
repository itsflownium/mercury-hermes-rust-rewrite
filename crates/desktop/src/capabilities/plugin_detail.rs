use super::*;
use iced::widget::column;

pub(super) fn review_install_label(state: &State, plugin: &Plugin) -> &'static str {
    if state
        .plugins_installed
        .iter()
        .any(|installed| installed.name == plugin.name)
    {
        tr("Update to this revision")
    } else {
        tr("Install this revision")
    }
}

pub(super) fn display(plugin: &Plugin) -> String {
    if plugin.entry.title.is_empty() {
        plugin.name.clone()
    } else {
        plugin.entry.title.clone()
    }
}

pub(super) fn plugin_field_placeholder<'a>(
    field: &'a mercury_engine::plugins::Field,
    secret_state: Option<mercury_engine::plugins::SecretState>,
    clearing: bool,
) -> &'a str {
    if field.secret && clearing {
        tr("will clear on save")
    } else if secret_state == Some(mercury_engine::plugins::SecretState::Unreadable) {
        tr("saved (unreadable) · paste to replace")
    } else if secret_state == Some(mercury_engine::plugins::SecretState::Saved) {
        tr("saved · paste to replace")
    } else if field.default.is_empty() {
        &field.kind
    } else {
        &field.default
    }
}

pub(super) fn plugin_detail<'a>(app: &'a Mercury, name: &'a str) -> Element<'a, Message> {
    let state = &app.capabilities;
    let p = ui::palette(app.dark);
    let root = app
        .library
        .as_ref()
        .map(|l| l.root().to_owned())
        .unwrap_or_default();
    let Some(record) = state.plugins_installed.iter().find(|i| i.name == name) else {
        return Space::new().into();
    };
    let catalog = state.plugin_catalog.iter().find(|p| p.name == name);
    let busy = state.plugin_busy.contains(name);
    let mut actions = row![].spacing(8).align_y(Alignment::Center);
    if let Some(entry) = catalog
        && mercury_engine::plugins::update_available(record, &entry.entry.sha)
    {
        actions = actions.push(
            button(
                text(if busy {
                    tr("Updating…")
                } else {
                    tr("Update")
                })
                .size(12),
            )
            .padding([5, 12])
            .on_press_maybe((!busy).then(|| pressed(Action::PluginReview(name.to_owned())))),
        );
    }
    let http = mercury_engine::plugins::http_servers(&root, name).unwrap_or_default();
    if !http.is_empty() {
        let signed = mercury_engine::plugins::signed_in(&root, name);
        actions = actions.push(
            button(
                text(if busy {
                    tr("Signing in…")
                } else if signed {
                    tr("Sign in again")
                } else {
                    tr("Sign in")
                })
                .size(12),
            )
            .padding([5, 12])
            .style(ui::quiet_button)
            .on_press_maybe((!busy).then(|| pressed(Action::PluginSignIn(name.to_owned())))),
        );
    }
    actions = actions.push(Space::new().width(Fill)).push(
        button(text(tr("Close")).size(12))
            .padding([5, 10])
            .style(ui::quiet_button)
            .on_press(pressed(Action::PluginClose)),
    );
    let facts = crate::tr_format!(
        "{} · version {} · pinned {} · {} server{} · {} skill{}",
        "{} · 版本 {} · 已固定 {} · {} 台服务器{} · {} 项技能{}",
        "{} · 版本 {} · 已固定 {} · {} 臺伺服器{} · {} 項技能{}",
        if record.enabled { tr("On") } else { tr("Off") },
        if record.version.is_empty() {
            "—"
        } else {
            &record.version
        },
        &record.sha[..record.sha.len().min(8)],
        record.servers.len(),
        crate::i18n::plural(record.servers.len()),
        record.skills.len(),
        crate::i18n::plural(record.skills.len())
    );
    let mut body = column![
        text(record.title.clone()).size(18).font(ui::medium()),
        text(facts).size(12).color(p.muted)
    ]
    .spacing(8);
    if !record.description.is_empty() {
        body = body.push(text(record.description.clone()).size(13).color(p.muted));
    }
    if !record.skills.is_empty() {
        body = body.push(
            text(crate::tr_format!(
                "Skills: {}",
                "技能：{}",
                "技能：{}",
                record.skills.join(", ")
            ))
            .size(12)
            .color(p.muted),
        );
    }
    let schema = mercury_engine::plugins::config_schema(&root, name);
    if !schema.is_empty() {
        let secret_states = mercury_engine::plugins::secret_states(&root, name);
        body = body.push(text(tr("Settings")).size(13).font(ui::medium()));
        for field in schema {
            let value = state
                .plugin_form
                .get(&field.key)
                .cloned()
                .unwrap_or_default();
            let key = field.key.clone();
            let secret_state = field.secret.then(|| {
                secret_states
                    .get(&field.key)
                    .copied()
                    .unwrap_or(mercury_engine::plugins::SecretState::Unset)
            });
            let clearing = state.plugin_clear_secrets.contains(&field.key);
            let placeholder = plugin_field_placeholder(&field, secret_state, clearing);
            let input = text_input(placeholder, &value)
                .secure(field.secret)
                .size(13)
                .padding([6, 9])
                .width(320)
                .on_input(move |v| pressed(Action::PluginField(key.clone(), v)));
            let mut control = row![input].spacing(8).align_y(Alignment::Center);
            if matches!(
                secret_state,
                Some(
                    mercury_engine::plugins::SecretState::Saved
                        | mercury_engine::plugins::SecretState::Unreadable
                )
            ) {
                let clear_key = field.key.clone();
                control = control.push(
                    button(text(if clearing { tr("Undo") } else { tr("Clear") }).size(11))
                        .padding([5, 9])
                        .style(ui::quiet_button)
                        .on_press(pressed(Action::PluginClearSecret(clear_key))),
                );
            }
            body = body.push(
                row![
                    column![
                        text(field.key.clone()).size(13),
                        text(field.description.clone()).size(11).color(p.muted)
                    ]
                    .spacing(2)
                    .width(Fill),
                    control
                ]
                .spacing(16)
                .align_y(Alignment::Center),
            );
        }
        body = body.push(row![
            Space::new().width(Fill),
            button(text(tr("Save settings")).size(12))
                .padding([5, 12])
                .on_press(pressed(Action::PluginSaveConfig))
        ]);
    }
    body = body.push(actions);
    container(body)
        .padding(16)
        .width(Fill)
        .style(move |_| ui::panel(p.card, 10.0, Some(Color { a: 0.4, ..p.accent })))
        .into()
}

/// "Plugins update at launch and daily · checked 3 hours ago  [Check now]" above the catalog.
pub(super) fn update_line(app: &Mercury, p: ui::Palette) -> Element<'_, Message> {
    let state = &app.capabilities;
    let auto = app.profile_settings.saved.plugin_auto_update;
    let checked = state.plugin_updates.checked_at.map_or_else(
        || tr("not checked yet").to_owned(),
        |at| {
            crate::tr_format!(
                "checked {}",
                "检查时间：{}",
                "檢查時間：{}",
                ago(chrono::Utc::now().timestamp() - at)
            )
        },
    );
    let mut line = format!(
        "{} · {checked}",
        if auto {
            tr("Plugins update at launch and daily to the catalog’s versions")
        } else {
            tr("Automatic plugin updates are off")
        }
    );
    if let Some(error) = &state.plugin_updates.catalog_error {
        line.push_str(&crate::tr_format!(
            " · newest catalog unavailable ({error})",
            " · 最新目录不可用（{error}）",
            " · 最新目錄不可用（{error}）"
        ));
    }
    row![
        text(line).size(12).color(p.muted).width(Fill),
        button(
            text(if state.plugin_checking {
                tr("Checking…")
            } else {
                tr("Check now")
            })
            .size(12)
        )
        .padding([4, 10])
        .style(ui::quiet_button)
        .on_press_maybe((!state.plugin_checking).then_some(pressed(Action::PluginsCheck))),
    ]
    .spacing(10)
    .align_y(Alignment::Center)
    .into()
}

pub(super) fn ago(seconds: i64) -> String {
    let (n, unit) = match seconds.max(0) {
        s if s < 90 => return tr("just now").into(),
        s if s < 5400 => (s / 60, tr("minute")),
        s if s < 129_600 => (s / 3600, tr("hour")),
        s => (s / 86_400, tr("day")),
    };
    crate::tr_format!(
        "{n} {unit}{} ago",
        "{n} {unit}{}前",
        "{n} {unit}{}前",
        crate::i18n::plural(usize::try_from(n).unwrap_or(usize::MAX))
    )
}
