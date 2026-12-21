//! Teams authorization for gateway methods outside the profile registry.
use crate::profile_registry::{self, on};
pub use crate::profile_registry::{ClassificationError, Operation, Target};
use Target::*;
use serde_json::Value;

pub fn classify(method: &str, params: &Value) -> Result<Operation, ClassificationError> {
    if let Some((registered, _)) = profile_registry::resolve(method) {
        return registered.team_operation(params);
    }
    match method.split_once('.').map(|(namespace, _)| namespace) {
        Some("session") => session_operation(method, params),
        Some("approval" | "prompt" | "process" | "request" | "clarify") => turn_operation(method),
        Some("telegram" | "messaging") => messaging_operation(method),
        Some("groups" | "bots" | "catalog") => catalog_operation(method, params),
        _ => gateway_operation(method),
    }
}

fn session_operation(method: &str, params: &Value) -> Result<Operation, ClassificationError> {
    Ok(match method {
        "session.account_usage"
        | "session.activate"
        | "session.close"
        | "session.control.read"
        | "session.detach"
        | "session.events.since"
        | "session.events.stats"
        | "session.export"
        | "session.history"
        | "session.info"
        | "session.resume"
        | "session.stats"
        | "session.status"
        | "session.transcript" => on(Session, &["view_session"]),
        "session.active_list" | "session.list" => on(SessionCollection, &["view_session"]),
        "session.branch" | "session.branch_whole" | "session.create" => {
            on(SessionCreate, &["create_session", "view_session"])
        }
        "session.control" => on(Session, &["control_session"]),
        "session.cwd.set" => on(Session, &["set_session_cwd"]),
        "session.handoff" | "session.rewind.preview" | "session.route" => on(UnscopedProfile, &[]),
        "session.interrupt" => on(Session, &["interrupt_turn"]),
        "session.mutate" => session_mutate_operation(params)?,
        "session.redirect" => on(Session, &["redirect_turn"]),
        "session.steer" => on(Session, &["steer_turn"]),
        "session.title" => on(Session, &["rename_session"]),
        _ => return Err(ClassificationError::UnknownMethod),
    })
}

fn turn_operation(method: &str) -> Result<Operation, ClassificationError> {
    Ok(match method {
        "approval.pending" | "approval.received" => on(Session, &["view_approvals"]),
        "approval.respond" => on(Session, &["respond_to_approval"]),
        "clarify.respond" => on(Session, &["clarify_turn"]),
        "process.kill" => on(Session, &["kill_process"]),
        "process.list" => on(Session, &["list_processes"]),
        "process.stop" => on(Session, &["stop_process"]),
        "prompt.background" | "prompt.submit" => on(Session, &["use_session"]),
        "prompt.cancel" => on(Session, &["cancel_turn"]),
        "prompt.receipt" => on(Session, &["view_session"]),
        "prompt.replace_queued" => on(Session, &["edit_queued_input"]),
        "prompt.resolve_unknown" => on(Session, &["resolve_unknown_turn"]),
        "prompt.resume_parked" | "prompt.resume_queue" => on(Session, &["resume_parked_turn"]),
        "prompt.steer_queued" => on(Session, &["steer_turn"]),
        // A bare request id has no session scope, so only an owner may answer it.
        "request.answer" => on(UnscopedProfile, &[]),
        _ => return Err(ClassificationError::UnknownMethod),
    })
}

fn messaging_operation(method: &str) -> Result<Operation, ClassificationError> {
    Ok(match method {
        "messaging.bind_conversation" => on(Messaging, &["bind_conversation"]),
        "messaging.bind_provisioned_destination" => on(Messaging, &["bind_destination"]),
        "messaging.profile.enable" => on(Messaging, &["enable_connector"]),
        "messaging.profile.enrollment_begin" | "messaging.profile.enrollment_complete" => {
            on(Messaging, &["enroll_connector"])
        }
        "messaging.profile.pair" => on(Messaging, &["pair_connector"]),
        "messaging.profile.pending_pairings" => on(Messaging, &["view_pairings"]),
        "messaging.profile.policy" => on(Messaging, &["edit_route_policy"]),
        "messaging.profile.settings" => on(Messaging, &["view_connector_settings"]),
        "messaging.profile.unpair" => on(Messaging, &["unpair_connector"]),
        "messaging.resolve_delivery" | "telegram.resolve_delivery" => {
            on(Messaging, &["resolve_delivery"])
        }
        "messaging.restore_route" => on(Messaging, &["restore_route"]),
        "messaging.send" | "telegram.send" => on(Messaging, &["send_message"]),
        "messaging.status" | "telegram.status" => on(Messaging, &["view_connector_state"]),
        "messaging.wake_target" => on(Messaging, &["wake_target"]),
        "telegram.connect" => on(Messaging, &["connect_connector"]),
        "telegram.disconnect" => on(Messaging, &["disconnect_connector"]),
        _ => return Err(ClassificationError::UnknownMethod),
    })
}

fn catalog_operation(method: &str, params: &Value) -> Result<Operation, ClassificationError> {
    Ok(match method {
        "bots.create" => on(Profile, &["create_bot"]),
        "bots.delete" | "catalog.bot.delete" => on(Bot, &["delete_bot"]),
        "bots.list" => on(BotCollection, &["view_session"]),
        "bots.open" => on(Bot, &["view_session", "create_session"]),
        "bots.update" => on(Bot, &["edit_bot"]),
        "catalog.archive_inactive" => on(BulkSessions, &["archive_session"]),
        "catalog.session.delete" => on(Session, &["delete_session"]),
        "catalog.session.move" => on(Session, &["rename_session"]),
        "catalog.session.move_pin" => on(UnscopedProfile, &[]),
        "catalog.session.set" => catalog_flags(params)?,
        "groups.capabilities" => on(Admission, &[]),
        "groups.create" => on(Profile, &["create_group"]),
        "groups.delete" => on(Group, &["delete_group"]),
        "groups.get" => on(Group, &["view_session"]),
        "groups.list" | "groups.list_all" => on(GroupCollection, &["view_session"]),
        "groups.open" => on(Group, &["view_session", "create_session"]),
        "groups.update" => on(Group, &["edit_group"]),
        _ => return Err(ClassificationError::UnknownMethod),
    })
}

fn gateway_operation(method: &str) -> Result<Operation, ClassificationError> {
    Ok(match method {
        "client.capabilities"
        | "client.hello"
        | "gateway.capabilities"
        | "rpc.discover"
        | "runtime.describe" => on(Admission, &[]),
        "commands.catalog" => on(Profile, &["discover_commands"]),
        "cron.chat" => on(Routine, &["view_routines", "view_session"]),
        "cron.trigger" => on(Routine, &["run_routine"]),
        "a2a.forward" | "delegation.cancel" | "delegation.list" | "peer.cancel" | "peer.result"
        | "peer.submit" | "room.handoff" => on(UnscopedProfile, &[]),
        "file.attach" => on(Session, &["attach_files"]),
        "gateway.ping" | "ping" => on(Public, &[]),
        "memory.provider.set" => on(Profile, &["set_memory_provider"]),
        "memory.providers" => on(Profile, &["discover_memory_providers"]),
        "model.disconnect" | "model.save_key" | "provider.get" | "provider.set" => {
            on(ProviderAdministration, &[])
        }
        "plugins.memory.archive_search" | "plugins.memory.source_read" => {
            on(Session, &["view_session"])
        }
        "plugins.memory.sync" => on(Profile, &["sync_memory"]),
        "provider.usage" => on(Profile, &["view_model_options"]),
        "shell.exec" => on(Workspace, &["run_shell"]),
        "slash.exec" => on(Slash, &[]),
        _ => return Err(ClassificationError::UnknownMethod),
    })
}

fn session_mutate_operation(params: &Value) -> Result<Operation, ClassificationError> {
    match params["operation"].as_str() {
        Some("rename") => Ok(on(Target::Session, &["rename_session"])),
        Some("model") => Ok(on(Target::Session, &["set_session_model"])),
        Some("rewind") => Ok(on(Target::Session, &["rewind_session"])),
        _ => Err(ClassificationError::UnknownAction),
    }
}

fn catalog_flags(params: &Value) -> Result<Operation, ClassificationError> {
    Ok(match (params.get("pinned"), params.get("archived")) {
        (Some(pin), Some(archive)) if pin.is_boolean() && archive.is_boolean() => {
            on(Session, &["pin_session", "archive_session"])
        }
        (Some(pin), None) if pin.is_boolean() => on(Session, &["pin_session"]),
        (None, Some(archive)) if archive.is_boolean() => on(Session, &["archive_session"]),
        _ => return Err(ClassificationError::UnknownAction),
    })
}

pub fn stock_adapter_operation(operation: &str) -> Result<Operation, ClassificationError> {
    match operation {
        "list" => Ok(on(Messaging, &["view_connector_settings"])),
        "create" => Ok(on(Messaging, &["create_connector"])),
        "edit" => Ok(on(Messaging, &["edit_connector"])),
        _ => Err(ClassificationError::UnknownAction),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn peer_controls_and_optional_forwarding_do_not_grant_member_session_access() {
        for method in ["peer.submit", "peer.result", "peer.cancel", "a2a.forward"] {
            let operation = classify(method, &json!({"session_id":"local"})).unwrap();
            assert_eq!(operation.target, Target::UnscopedProfile, "{method}");
            assert!(operation.actions.is_empty(), "{method}");
        }
    }

    #[test]
    fn plugins_manage_reads_discover_and_writes_manage() {
        for params in [
            json!({}),
            json!({"action":null}),
            json!({"action":"list"}),
            json!({"action":"inspect"}),
        ] {
            let classified = classify("plugins.manage", &params).unwrap();
            assert_eq!(classified.target, Target::Profile, "{params}");
            assert_eq!(classified.actions, &["discover_plugins"], "{params}");
        }
        for action in [
            "toggle",
            "install",
            "install_desktop",
            "remove_desktop",
            "update",
            "remove",
            "settings",
            "update_all",
            "auto_update",
        ] {
            let classified = classify("plugins.manage", &json!({"action":action})).unwrap();
            assert_eq!(classified.target, Target::Profile, "{action}");
            assert_eq!(classified.actions, &["manage_plugins"], "{action}");
        }
        for action in [" toggle ", "\tsettings\n", " update_all "] {
            let classified = classify("plugins.manage", &json!({"action":action})).unwrap();
            assert_eq!(classified.actions, &["manage_plugins"], "{action:?}");
        }
        for action in [" list ", " inspect ", "  "] {
            let classified = classify("plugins.manage", &json!({"action":action})).unwrap();
            assert_eq!(classified.actions, &["discover_plugins"], "{action:?}");
        }
        assert_eq!(
            classify("plugins.manage", &json!({"action":"explode"})),
            Err(ClassificationError::UnknownAction)
        );
        assert_eq!(
            classify("plugins.manage", &json!({"action":false})),
            Err(ClassificationError::UnknownAction)
        );
    }

    #[test]
    fn mutations_require_every_supplied_effect() {
        assert_eq!(
            classify(
                "catalog.session.set",
                &json!({"pinned":false,"archived":false})
            )
            .unwrap()
            .actions,
            &["pin_session", "archive_session"]
        );
        assert_eq!(
            classify("catalog.session.set", &json!({"pinned":false,"archived":1})),
            Err(ClassificationError::UnknownAction)
        );
        assert_eq!(
            classify("session.mutate", &json!({"operation":"rewind"}))
                .unwrap()
                .actions,
            &["rewind_session"]
        );
        let undo = classify("session.undo", &json!({"session_id":"session-1"})).unwrap();
        assert_eq!(undo.target, Target::Session);
        assert_eq!(undo.actions, &["rewind_session"]);
        let catalog = classify("i18n.catalog", &json!({"lang":"en"})).unwrap();
        assert_eq!(catalog.target, Target::Public);
        assert!(catalog.actions.is_empty());
        assert_eq!(
            classify("cron.manage", &json!({"action":"list"}))
                .unwrap()
                .actions,
            &["view_routines"]
        );
        assert_eq!(
            classify("cron.manage", &json!({"action":"run"}))
                .unwrap()
                .actions,
            &["run_routine", "view_routines"]
        );
        assert_eq!(
            classify("cron.manage", &json!({"action":false})),
            Err(ClassificationError::UnknownAction)
        );
        assert_eq!(
            classify("cron.submit", &json!({"job_id":"j","request_id":"r"}))
                .unwrap()
                .actions,
            &["run_routine", "view_routines"]
        );
        assert_eq!(
            classify("cron.submit", &json!({"prompt":"p"}))
                .unwrap()
                .actions,
            &["create_routine", "view_routines"]
        );
        assert_eq!(
            classify("cron.status", &json!({"job_id":"j"}))
                .unwrap()
                .actions,
            &["view_routines"]
        );
        assert_eq!(
            classify("cron.cancel", &json!({"run_id":"r"}))
                .unwrap()
                .actions,
            &["cancel_routine", "view_routines"]
        );
        assert_eq!(
            classify("cron.recover", &json!({"job_id":"j","request_id":"r"}))
                .unwrap()
                .actions,
            &["view_routines"]
        );
        assert_eq!(
            classify("cron.recover", &json!({})).unwrap().actions,
            &["cancel_routine", "view_routines"]
        );
        let asset_read = classify("profiles.get_asset", &json!({"name":"work"})).unwrap();
        assert_eq!(asset_read.target, Target::Profile);
        assert_eq!(asset_read.actions, &["view_profile"]);
        let asset_write = classify("profiles.set_asset", &json!({"name":"work"})).unwrap();
        assert_eq!(asset_write.target, Target::Profile);
        assert_eq!(asset_write.actions, &["edit_profile"]);
        assert!(!asset_write.actions.contains(&"view_profile"));
        let tree_read = classify("spawn_tree.load", &json!({"path":"snapshots/one.json"})).unwrap();
        assert_eq!(tree_read.target, Target::Profile);
        assert_eq!(tree_read.actions, &["view_profile"]);
        let tree_write = classify("spawn_tree.save", &json!({"subagents":[{}]})).unwrap();
        assert_eq!(tree_write.target, Target::Profile);
        assert_eq!(tree_write.actions, &["edit_profile"]);
        assert!(!tree_write.actions.contains(&"view_profile"));
        for method in ["session.branch", "session.branch_whole"] {
            let branched = classify(method, &json!({"session_id":"session-1"})).unwrap();
            assert_eq!(branched.target, Target::SessionCreate, "{method}");
            assert_eq!(
                branched.actions,
                &["create_session", "view_session"],
                "{method}"
            );
        }
        let export = classify("session.export", &json!({"session_id":"session-1"})).unwrap();
        assert_eq!(export.target, Target::Session);
        assert_eq!(export.actions, &["view_session"]);
        for method in [
            "session.transcript",
            "session.stats",
            "session.events.stats",
        ] {
            let classified = classify(method, &json!({"session_id":"session-1"})).unwrap();
            assert_eq!(classified.target, Target::Session, "{method}");
            assert_eq!(classified.actions, &["view_session"], "{method}");
        }
        let control_read = classify("session.control.read", &json!({"session_id":"s"})).unwrap();
        assert_eq!(control_read.target, Target::Session);
        assert_eq!(control_read.actions, &["view_session"]);
        let control = classify(
            "session.control",
            &json!({"session_id":"s", "action":"loop.pause"}),
        )
        .unwrap();
        assert_eq!(control.target, Target::Session);
        assert_eq!(control.actions, &["control_session"]);
        let steer_queued = classify(
            "prompt.steer_queued",
            &json!({"session_id":"s", "admission_id":"a"}),
        )
        .unwrap();
        assert_eq!(steer_queued.target, Target::Session);
        assert_eq!(steer_queued.actions, &["steer_turn"]);
        let workspace_move = classify(
            "session.workspace.move",
            &json!({"session_id":"s","cwd":"/tmp"}),
        )
        .unwrap();
        assert_eq!(workspace_move.target, Target::Session);
        assert_eq!(workspace_move.actions, &["set_session_cwd"]);

        let capabilities = classify("groups.capabilities", &json!({})).unwrap();
        assert_eq!(capabilities.target, Target::Admission);
        assert!(capabilities.actions.is_empty());
        for method in [
            "groups.send",
            "groups.state",
            "groups.context",
            "groups.log",
            "groups.stop",
            "groups.continue",
            "groups.retry",
            "groups.rename",
            "groups.disband",
            "groups.approve",
            "groups.promote",
            "groups.demote",
            "groups.discard",
        ] {
            assert_eq!(
                classify(method, &json!({"room_id":"g"})),
                Err(ClassificationError::UnknownMethod),
                "{method}"
            );
        }

        let btw = classify("prompt.btw", &json!({"session_id":"s", "text":"aside"})).unwrap();
        assert_eq!(btw.target, Target::Session);
        assert_eq!(btw.actions, &["view_session", "use_session"]);
        let session_diff = classify("rollback.session_diff", &json!({"session_id":"s"})).unwrap();
        assert_eq!(session_diff.target, Target::Session);
        assert_eq!(session_diff.actions, &["view_session"]);
        // Connector reads mirror telegram.status's view_connector_state
        // action on the Profile target.
        for method in [
            "connectors.catalog",
            "connectors.list",
            "connectors.tools",
            "connectors.policy.get",
        ] {
            let classified = classify(method, &json!({})).unwrap();
            assert_eq!(classified.target, Target::Profile, "{method}");
            assert_eq!(classified.actions, &["view_connector_state"], "{method}");
        }
        let policy_write = classify("connectors.policy.set", &json!({})).unwrap();
        assert_eq!(policy_write.target, Target::Profile);
        assert_eq!(policy_write.actions, &["configure_connector_policy"]);

        // Only local owners may read image paths on the host.
        for method in ["image.attach_bytes", "image.detach", "media.attach_bytes"] {
            let classified = classify(method, &json!({"session_id": "s"})).unwrap();
            assert_eq!(classified.target, Target::Session, "{method}");
            assert_eq!(classified.actions, &["attach_files"], "{method}");
        }
        let by_path = classify(
            "image.attach",
            &json!({"session_id": "s", "path": "/tmp/x.png"}),
        )
        .unwrap();
        assert_eq!(by_path.target, Target::UnscopedProfile);
        assert!(by_path.actions.is_empty());
        for params in [
            json!({"session_id": "s", "content_base64": "JVBERi0="}),
            json!({"session_id": "s", "data": "JVBERi0="}),
            json!({"session_id": "s", "path": "/tmp/x.pdf", "content_base64": "JVBERi0="}),
        ] {
            let classified = classify("pdf.attach", &params).unwrap();
            assert_eq!(classified.target, Target::Session, "{params}");
            assert_eq!(classified.actions, &["attach_files"], "{params}");
        }
        for params in [
            json!({"session_id": "s", "path": "/tmp/x.pdf"}),
            json!({"session_id": "s", "content_base64": "  ", "data": ""}),
            json!({"session_id": "s"}),
        ] {
            let classified = classify("pdf.attach", &params).unwrap();
            assert_eq!(classified.target, Target::UnscopedProfile, "{params}");
            assert!(classified.actions.is_empty(), "{params}");
        }
        assert_eq!(
            classify("unknown.operation", &json!({})),
            Err(ClassificationError::UnknownMethod)
        );
        let machine = classify("machine.facts", &json!({})).unwrap();
        assert_eq!(machine.target, Target::Profile);
        assert_eq!(machine.actions, &["view_system_status"]);
        let project = classify("project.facts", &json!({"cwd": "/tmp/x"})).unwrap();
        assert_eq!(project.target, Target::Profile);
        assert_eq!(project.actions, &["view_setup"]);
    }

    #[test]
    fn plugins_catalog_lookup_reads_discover() {
        for params in [json!({}), json!({"name": "example"}), json!({"name": null})] {
            let classified = classify("plugins.catalog.lookup", &params).unwrap();
            assert_eq!(classified.target, Target::Profile);
            assert_eq!(classified.actions, &["discover_plugins"]);
        }
    }
}
