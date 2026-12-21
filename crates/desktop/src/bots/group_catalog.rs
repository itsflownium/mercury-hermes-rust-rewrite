use super::*;

pub(super) fn remote_current(app: &Mercury, key: &str, epoch: u64) -> bool {
    app.chat.connected()
        && remote_view_matches(
            key,
            epoch,
            app.chat.route_key().as_deref(),
            app.run_id,
            &app.bots.remote_key,
        )
}
pub(super) fn remote_view_matches(
    key: &str,
    epoch: u64,
    current_key: Option<&str>,
    current_epoch: u64,
    roster_key: &str,
) -> bool {
    current_epoch == epoch && current_key == Some(key) && roster_key == key
}

/// The most groups one host page returns; the gateway refuses more.
pub(super) const HOST_PAGE: usize = 200;
/// A bound on paging, so a gateway that never clears `next_offset` cannot spin.
pub(super) const HOST_PAGES: usize = 20;

/// Whether `groups.list_all` was refused rather than failing. An older gateway
/// has no such method and a profile-bound client is answered `permission_denied`;
/// both keep their own `groups.list`.
pub(super) fn host_listing_unavailable(reason: Option<&str>) -> bool {
    matches!(
        reason,
        Some(
            "method_not_found" | "unsupported_method" | "unsupported_control" | "permission_denied"
        )
    )
}

/// Offsets index the combined inventory. If a store drops out mid-read, even
/// the other profiles' rows can shift and the result cannot confirm removals.
pub(super) fn next_page(
    page: &mut HostPage,
    offset: usize,
    unread: &[String],
) -> Result<Option<usize>, String> {
    page.unread_profiles.sort_unstable();
    page.unread_profiles.dedup();
    if page.groups.len() > HOST_PAGE
        || (offset != 0 && (page.groups.is_empty() || page.unread_profiles != unread))
        || page
            .groups
            .iter()
            .any(|row| page.unread_profiles.contains(&row.profile_key()))
        || page
            .next_offset
            .is_some_and(|next| next <= offset || next != offset + page.groups.len())
    {
        return Err(
            tr("The gateway returned an incomplete group list. Refresh to try again.").into(),
        );
    }
    Ok(page.next_offset)
}

/// Read the host-wide group inventory, one page at a time, or fall back to the
/// caller's own profile when the gateway does not offer it.
pub(super) async fn list_groups(
    conn: std::sync::Arc<super::super::remote::Connection>,
) -> Result<GroupListing, String> {
    let mut offset = 0;
    let mut rows = Vec::new();
    let mut unread = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for _ in 0..HOST_PAGES {
        match conn
            .request_reason(
                "groups.list_all",
                json!({"limit":HOST_PAGE,"offset":offset}),
            )
            .await
        {
            Ok(value) => {
                let mut page = serde_json::from_value::<HostPage>(value)
                    .map_err(|_| tr("The gateway returned an invalid group list.").to_owned())?;
                let next = next_page(&mut page, offset, &unread)?;
                // A rename can move a previously listed room onto this page and skip another.
                if page.groups.iter().any(|row| !seen.insert(row.identity())) {
                    return Err(tr("The gateway group list changed. Refresh to try again.").into());
                }
                rows.extend(page.groups);
                unread = page.unread_profiles;
                let Some(next) = next else {
                    return Ok(GroupListing::Host { rows, unread });
                };
                offset = next;
            }
            Err((_, reason)) if host_listing_unavailable(reason.as_deref()) => {
                let value = conn.request("groups.list", json!({})).await?;
                let rows = serde_json::from_value::<Vec<RemoteGroup>>(value["groups"].clone())
                    .map_err(|_| tr("The gateway returned an invalid group list.").to_owned())?;
                return Ok(GroupListing::Scoped(rows));
            }
            Err((error, _)) => return Err(error),
        }
    }
    Err(tr("The gateway group list exceeded the page limit. The previous list was kept.").into())
}

/// Fold a host listing into the per-profile cache. A profile named in `unread`
/// keeps the rows last seen for it; every other profile is replaced by what the
/// listing returned, so a group it no longer carries is removed.
pub(super) fn merge_host_groups(
    cache: &mut std::collections::BTreeMap<String, Vec<RemoteGroup>>,
    rows: Vec<RemoteGroup>,
    unread: &[String],
) -> Vec<RemoteGroup> {
    let mut fresh: std::collections::BTreeMap<String, Vec<RemoteGroup>> = Default::default();
    for row in rows {
        fresh.entry(row.profile_key()).or_default().push(row);
    }
    let listed: std::collections::BTreeSet<String> = fresh.keys().cloned().collect();
    for (profile, rows) in fresh {
        cache.insert(profile, rows);
    }
    cache
        .retain(|profile, _| listed.contains(profile) || unread.iter().any(|name| name == profile));
    let mut seen = std::collections::HashSet::new();
    let mut rows: Vec<RemoteGroup> = cache
        .values()
        .flatten()
        .filter(|row| seen.insert(row.identity()))
        .cloned()
        .collect();
    rows.sort_by_cached_key(|row| (row.name.to_lowercase(), row.profile.clone(), row.id.clone()));
    rows
}

/// A `groups.list` row arrives without a profile: it belongs to the connection that listed it.
/// Binding it where the listing arrives is what lets display, open, confirmation and the write
/// agree on one owner instead of falling back to `default`.
pub(super) fn scoped_group(mut group: RemoteGroup, owner: Option<&str>) -> RemoteGroup {
    group.profile = owner.map(str::to_owned);
    group
}

/// Whether a roster reply belongs to this window's connection, generation and request.
pub(super) fn roster_reply_current(app: &Mercury, key: &str, epoch: u64, revision: u64) -> bool {
    app.chat.route_key().as_deref() == Some(key)
        && app.run_id == epoch
        && app.bots.remote_key == key
        && app.bots.remote_revision == revision
}

/// The row's label: a group from another profile names it, so repeated names stay apart.
pub(super) fn group_label(group: &RemoteGroup, active_profile: Option<&str>) -> String {
    match group
        .profile
        .as_deref()
        .filter(|profile| *profile != active_profile.unwrap_or("default"))
    {
        Some(profile) => format!("{} \u{00b7} {}", group.name, profile),
        None => group.name.clone(),
    }
}

/// What the roster says about profiles whose last listing could not be read.
pub(super) fn unread_note(unread: &[String]) -> Option<String> {
    (!unread.is_empty()).then(|| {
        crate::tr_format!(
            "Showing the last known groups for: {}",
            "显示以下配置文件的最近已知群聊：{}",
            "顯示以下設定檔的最近已知群組：{}",
            unread.join(", ")
        )
    })
}

/// Whether the row's owner is the profile this window serves. A row whose owner is not
/// established is withheld on a named route, never sent to `default` on its behalf.
pub(super) fn same_profile(group: &RemoteGroup, active_profile: Option<&str>) -> bool {
    owns_profile(group.profile.as_deref(), active_profile)
}

/// Whether a row's profile is the one this window serves.
pub(super) fn owns_profile(profile: Option<&str>, active_profile: Option<&str>) -> bool {
    profile.unwrap_or("default") == active_profile.unwrap_or("default")
}

/// The profile this window's connection serves, when it names one.
pub(super) fn active_profile(app: &Mercury) -> Option<String> {
    app.chat
        .connection()
        .and_then(|connection| connection.route.profile().map(str::to_owned))
}

/// Whether the roster audience is this row, not a same-id row on another profile.
pub(super) fn selected_group(
    group: &RemoteGroup,
    audience: &Option<mercury_library::RosterAudience>,
    active: Option<&str>,
) -> bool {
    same_profile(group, active)
        && matches!(audience, Some(mercury_library::RosterAudience::Group{group_id}) if group_id == &group.id)
}

pub(super) fn roster_summary(
    root: &std::path::Path,
    key: &str,
    bot: bool,
    id: &str,
    value: &Value,
) -> Result<mercury_library::SessionSummary, String> {
    let session = value["session_id"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .ok_or(tr("The gateway returned no chat."))?;
    let entry = if bot { &value["bot"] } else { &value["group"] };
    if entry["id"].as_str() != Some(id) {
        return Err(tr("The gateway returned a different roster entry.").into());
    }
    let audience = if bot {
        let name = entry["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(tr("The gateway returned an invalid bot."))?;
        mercury_library::RosterAudience::Bot {
            registration_id: id.into(),
            profile_name: name.into(),
        }
    } else {
        mercury_library::RosterAudience::Group {
            group_id: id.into(),
        }
    };
    let title = entry["display_name"]
        .as_str()
        .or_else(|| entry["name"].as_str())
        .unwrap_or("Chat");
    super::super::remote::remote_summary(
        root,
        key,
        &json!({"id":session,"title":title,"project_id":null,"roster_audience":audience}),
    )
    .ok_or_else(|| tr("The gateway returned an invalid chat.").into())
}
pub(super) fn remote_refresh(app: &mut Mercury) -> Task<Message> {
    let (Some(key), Some(conn)) = (app.chat.route_key(), app.chat.connection()) else {
        app.bots.error = Some(tr("Select a signed-in gateway first.").into());
        return Task::none();
    };
    if app.bots.remote_key != key {
        app.bots.clear_remote();
        app.bots.remote_key = key.clone();
    }
    app.bots.error = None;
    app.bots.remote_revision = app.bots.remote_revision.wrapping_add(1);
    let revision = app.bots.remote_revision;
    let epoch = app.run_id;
    let bots = conn.clone();
    let bot_key = key.clone();
    let groups = conn;
    let group_key = key;
    Task::batch([
        Task::perform(
            async move { bots.request("bots.list", json!({})).await },
            move |result| {
                Message::Bot(Action::RemoteLoaded(
                    bot_key.clone(),
                    epoch,
                    revision,
                    true,
                    result,
                ))
            },
        ),
        Task::perform(async move { list_groups(groups).await }, move |result| {
            Message::Bot(Action::RemoteGroupsLoaded(
                group_key.clone(),
                epoch,
                revision,
                result,
            ))
        }),
    ])
}
/// Why a group row was not opened: this window addresses one profile, and a row opens only on the
/// profile it names. A row listed without an owner is not `default`'s on a named route, so it is
/// refused rather than sent to a profile the row does not carry.
pub(super) fn open_refusal(profile: Option<&str>, active: Option<&str>) -> String {
    let served = active.unwrap_or("default");
    match profile {
        Some(profile) => crate::tr_format!(
            "This window serves {}. Open {}'s window to reach its group.",
            "此窗口服务{}。请打开{}的窗口以访问其群聊。",
            "此視窗服務{}。請開啟{}的視窗以存取其群組。",
            served,
            profile
        ),
        None => crate::tr_format!(
            "This window serves {}. That group is listed without a profile, so it opens only from its own profile's window.",
            "此窗口服务{}。该群聊未标明配置文件，只能从其配置文件的窗口打开。",
            "此視窗服務{}。該群組未標明設定檔，只能從其設定檔的視窗開啟。",
            served
        ),
    }
}
/// Resolve the connection and optional target profile for opening a roster row.
/// Same-profile rows and bots open on the active connection. A row from another profile on a
/// shared stock host opens on that profile's route when the host advertises it, without touching
/// the active connection until the open succeeds.
pub(super) fn open_target(
    app: &Mercury,
    conn: &std::sync::Arc<super::super::remote::Connection>,
    bot: bool,
    profile: Option<&str>,
) -> Result<
    (
        std::sync::Arc<super::super::remote::Connection>,
        Option<String>,
        bool,
    ),
    String,
> {
    if bot || owns_profile(profile, conn.route.profile()) {
        return Ok((conn.clone(), None, false));
    }
    if let Some(target) = profile
        && conn.route.is_stock()
        && app
            .connections
            .stock_profiles
            .iter()
            .any(|candidate| candidate.name == target)
        && let Some(root) = app
            .library
            .as_ref()
            .map(|library| library.root().to_owned())
    {
        let route = conn.route.clone().for_stock_profile(target)?;
        if let Some(live) = app
            .gateway_pool
            .get(&route)
            .filter(|live| live.matches(&root, &route))
        {
            return Ok((live.clone(), Some(target.to_owned()), false));
        }
        return Ok((
            super::super::remote::Connection::new(root, route, app.config.clone()),
            Some(target.to_owned()),
            true,
        ));
    }
    Err(open_refusal(profile, conn.route.profile()))
}
pub(super) fn remote_open(
    app: &mut Mercury,
    id: String,
    bot: bool,
    profile: Option<String>,
) -> Task<Message> {
    if app.running || app.bots.remote_busy {
        app.bots.error = Some(tr("Wait for the current work before switching chats.").into());
        return Task::none();
    }
    let (Some(key), Some(conn)) = (app.chat.route_key(), app.chat.connection()) else {
        return Task::none();
    };
    if app.bots.remote_key != key {
        return Task::none();
    }
    let (target_conn, target_profile, close_after) =
        match open_target(app, &conn, bot, profile.as_deref()) {
            Ok(resolved) => resolved,
            Err(error) => {
                app.bots.error = Some(error);
                return Task::none();
            }
        };
    let target_key = target_conn.route.view_key().unwrap_or_default();
    app.bots.remote_open = app.bots.remote_open.wrapping_add(1);
    let serial = app.bots.remote_open;
    let epoch = app.run_id;
    let params = if bot {
        json!({"bot_id":id})
    } else {
        json!({"group_id":id})
    };
    Task::perform(
        async move {
            let result = target_conn
                .request(if bot { "bots.open" } else { "groups.open" }, params)
                .await;
            if close_after {
                target_conn.close();
            }
            result
        },
        move |result| {
            Message::Bot(Action::RemoteOpened(
                key.clone(),
                target_key.clone(),
                target_profile.clone(),
                epoch,
                serial,
                bot,
                id.clone(),
                result,
            ))
        },
    )
}
pub(super) fn remote_opened(
    app: &mut Mercury,
    target_key: &str,
    target_profile: Option<String>,
    bot: bool,
    id: &str,
    result: Result<Value, String>,
) -> Task<Message> {
    match result {
        Ok(value) => {
            let Some(root) = app
                .library
                .as_ref()
                .map(|library| library.root().to_owned())
            else {
                return Task::none();
            };
            match roster_summary(&root, target_key, bot, id, &value) {
                Ok(summary) => {
                    app.bots.error = None;
                    if let Some(profile) = target_profile {
                        app.open_remote_roster_on_profile(&profile, summary);
                        return Task::none();
                    }
                    app.open_remote_roster(summary);
                    remote_refresh(app)
                }
                Err(error) => {
                    app.bots.error = Some(error);
                    Task::none()
                }
            }
        }
        Err(error) => {
            app.bots.error = Some(error);
            Task::none()
        }
    }
}
pub(super) fn remote_write(
    app: &mut Mercury,
    method: &'static str,
    params: Value,
    deleted: bool,
    id: String,
) -> Task<Message> {
    if app.bots.remote_busy || app.running {
        return Task::none();
    }
    let (Some(key), Some(conn)) = (app.chat.route_key(), app.chat.connection()) else {
        return Task::none();
    };
    if app.bots.remote_key != key {
        return Task::none();
    }
    app.bots.remote_busy = true;
    app.bots.remote_write = app.bots.remote_write.wrapping_add(1);
    let serial = app.bots.remote_write;
    let epoch = app.run_id;
    Task::perform(
        async move { conn.request(method, params).await },
        move |result| {
            Message::Bot(Action::RemoteSaved(
                key.clone(),
                epoch,
                serial,
                deleted,
                id.clone(),
                result,
            ))
        },
    )
}
/// Open the edit form for the row this window owns. A row from another profile, or one whose
/// owner is not established on this route, is refused by name instead of being written on `default`.
pub(super) fn remote_edit(app: &mut Mercury, id: String, profile: Option<String>) {
    let active = active_profile(app);
    if !owns_profile(profile.as_deref(), active.as_deref()) {
        app.bots.error = Some(crate::tr_format!(
            "That group belongs to {}. Open that profile's window to edit it.",
            "该群聊属于{}。请打开该配置文件的窗口进行编辑。",
            "該群組屬於{}。請開啟該設定檔的視窗進行編輯。",
            profile.as_deref().unwrap_or("default")
        ));
    } else if let Some(group) = app
        .bots
        .remote_groups
        .iter()
        .find(|group| group.id == id && group.profile == profile)
    {
        app.bots.remote_open = app.bots.remote_open.wrapping_add(1);
        app.bots.group_form = Some((
            group.name.clone(),
            group
                .members
                .iter()
                .map(|member| member.id.clone())
                .collect(),
        ));
        app.bots.remote_editing = Some(GroupKey { id, profile });
        app.bots.error = None;
        app.screen = Screen::Bots;
    }
}

/// Write the group form on the profile the edit came from, and refuse a form whose target is no
/// longer a row this window owns.
pub(super) fn remote_save(app: &mut Mercury) -> Task<Message> {
    let Some((name, members)) = &app.bots.group_form else {
        return Task::none();
    };
    let editing = app.bots.remote_editing.clone();
    if let Some(key) = &editing
        && !key.owns(active_profile(app).as_deref())
    {
        app.bots.error = Some(crate::tr_format!(
            "That group belongs to another profile. Switch to it before saving.",
            "该群聊属于其他配置文件。保存前请切换到该配置文件。",
            "該群組屬於其他設定檔。儲存前請切換到該設定檔。"
        ));
        return Task::none();
    }
    let params = if let Some(key) = &editing {
        json!({"group_id":key.id,"name":name,"members":members})
    } else {
        json!({"name":name,"members":members})
    };
    remote_write(
        app,
        if editing.is_some() {
            "groups.update"
        } else {
            "groups.create"
        },
        params,
        false,
        String::new(),
    )
}

/// Open the delete confirmation for a row this window owns, and name another profile's row instead.
pub(super) fn remote_delete(app: &mut Mercury, id: String, profile: Option<String>) {
    let active = active_profile(app);
    if !owns_profile(profile.as_deref(), active.as_deref()) {
        app.bots.error = Some(crate::tr_format!(
            "That group belongs to {}. Open that profile's window to delete it.",
            "该群聊属于{}。请打开该配置文件的窗口进行删除。",
            "該群組屬於{}。請開啟該設定檔的視窗進行刪除。",
            profile.as_deref().unwrap_or("default")
        ));
    } else {
        app.bots.remote_open = app.bots.remote_open.wrapping_add(1);
        app.bots.remote_deleting = Some(GroupKey { id, profile });
        app.bots.error = None;
        app.screen = Screen::Bots;
    }
}

/// Delete the row its confirmation names, after checking it still belongs to this window's profile.
pub(super) fn remote_confirm_delete(app: &mut Mercury) -> Task<Message> {
    let Some(key) = app.bots.remote_deleting.clone() else {
        return Task::none();
    };
    if !key.owns(active_profile(app).as_deref()) {
        app.bots.error = Some(crate::tr_format!(
            "That group belongs to another profile. Switch to it before deleting.",
            "该群聊属于其他配置文件。删除前请切换到该配置文件。",
            "該群組屬於其他設定檔。刪除前請切換到該設定檔。"
        ));
        return Task::none();
    }
    remote_write(
        app,
        "groups.delete",
        json!({"group_id":key.id}),
        true,
        key.id,
    )
}
/// Apply a landed roster write: close the form, announce a scope the Teams administrator must
/// register when the write created the group, close a roster the delete removed, and refresh.
pub(super) fn remote_saved(
    app: &mut Mercury,
    deleted: bool,
    id: String,
    value: &Value,
) -> Task<Message> {
    let created = !deleted && app.bots.remote_editing.is_none();
    app.bots.group_form = None;
    app.bots.remote_editing = None;
    app.bots.remote_deleting = None;
    app.bots.error = None;
    app.screen = Screen::Chat;
    if created && value["group"]["scope_id"].is_string() {
        app.note(tr(
            "Group created. An administrator must register its scope and grant access in Teams.",
        ));
    }
    if deleted
        && matches!(&app.chat.roster_audience,Some(mercury_library::RosterAudience::Group{group_id}) if *group_id==id)
    {
        app.close_deleted_roster();
    }
    remote_refresh(app)
}
