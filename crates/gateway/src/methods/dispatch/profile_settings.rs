//! Profile discovery, branding and settings edits.
use super::*;

pub(super) async fn list(gateway: &Arc<Shared>, peer: &Peer) -> RpcResult {
    let library = gateway.library.clone();
    // bot_mode_protocol: true — the engine injects the roster
    // protocol section + message_agent tool into canonical Bot
    // Chat sessions (gateway marks them at open; engine gate).
    let hosted = !gateway.mount.is_empty() || !peer.canonical;
    let profiles = blocking(move || {
        if hosted {
            Ok(vec![library.current_profile()])
        } else {
            library.registry()?.profiles()
        }
    })
    .await?;
    Ok(
        json!({"profiles":profiles.iter().filter(|p| !p.is_bot && (peer.member.is_none() || p.name == gateway.profile_name)).map(|p| json!({"name":p.name,"path":p.path,"is_default":p.is_default,"model":p.model,"skill_count":p.skill_count})).collect::<Vec<_>>(),"bot_mode_protocol":true}),
    )
}

pub(super) async fn create(library: Library, params: &Value) -> RpcResult {
    let name = required_string(params, "name")?.to_owned();
    let soul = optional_string(params, "soul")?.map(str::to_owned);
    let (profile, wrote) = blocking(move || {
        let library = library.registry()?;
        let profile = library.create_profile_with_soul(&name, soul.as_deref())?;
        Ok((profile, soul.is_some()))
    })
    .await?;
    Ok(
        json!({"ok":true,"name":profile.name,"path":profile.path,"soul_written":wrote,"model_set":false,"mirrored":{},"warnings":[]}),
    )
}

pub(super) async fn describe(gateway: &Arc<Shared>, params: &Value, peer: &Peer) -> RpcResult {
    let library = gateway.library.clone();
    let requested = optional_string(params, "name")?;
    let hosted = !gateway.mount.is_empty() || !peer.canonical;
    if hosted
        && requested.is_some_and(|name| {
            name != gateway.profile_name && name != gateway.profile_id && name != "current"
        })
    {
        return Err(RpcError::new(
            4403,
            "permission_denied",
            "This authority describes its own profile",
        ));
    }
    let name = if hosted {
        gateway.profile_name.clone()
    } else {
        requested.unwrap_or(&gateway.profile_name).to_owned()
    };
    blocking(move || {
    let (home, model, soul) = if hosted {
        let profile = library.current_profile();
        (profile.path, profile.model, library.profile_soul("default")?)
    } else {
        let library = library.registry()?;
        let home = library.profile_path(&name)?;
        ensure!(home.is_dir(), "No such profile");
        let model = library.profiles()?.into_iter().find(|p| p.name == name).map(|p| p.model).unwrap_or_default();
        (home, model, library.profile_soul(&name)?)
    };
    let skills = skill_catalog::status(&home)?;
    let settings = ProfileSettings::load(&home)?;
    Ok(json!({"name":name,"soul":soul,"model":{"default":model},
        "skills":skills.installed.iter().map(|id| json!({"name":id,"enabled":!skills.disabled.contains(id)})).collect::<Vec<_>>(),
        "toolsets":toolsets(&settings)}))
}).await
}

pub(super) async fn get_asset(gateway: &Arc<Shared>, params: &Value) -> RpcResult {
    let library = gateway.library.clone();
    let asset = profile_asset(params)?;
    let (requested, hosted) = gateway.profile_asset_scope(params)?;
    blocking(move || {
        let home = profile_asset_home(&library, hosted, &requested)?;
        for (ext, mime) in PROFILE_ASSET_EXTS {
            let target = home.join("assets").join(format!("{asset}.{ext}"));
            if target.is_file() {
                let blob = fs::read(&target)?;
                let data = format!(
                    "data:{mime};base64,{}",
                    base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &blob)
                );
                return Ok(json!({"found":true,"mime":mime,"size":blob.len(),"data":data}));
            }
        }
        Ok(json!({"found":false}))
    })
    .await
}

pub(super) async fn set_asset(gateway: &Arc<Shared>, params: &Value) -> RpcResult {
    let library = gateway.library.clone();
    let asset = profile_asset(params)?;
    let (requested, hosted) = gateway.profile_asset_scope(params)?;
    let stored = if profile_asset_clear(params) {
        None
    } else {
        Some(profile_asset_blob(params)?)
    };
    blocking(move || {
        let home = profile_asset_home(&library, hosted, &requested)?;
        let dir = home.join("assets");
        let Some((blob, ext)) = stored else {
            let removed = unlink_profile_assets(&dir, &asset)?;
            return Ok(json!({"ok":true,"asset":asset,"size":0,"removed":removed}));
        };
        fs::create_dir_all(&dir)?;
        unlink_profile_assets(&dir, &asset)?;
        let tmp = dir.join(format!("{asset}.{ext}.tmp"));
        fs::write(&tmp, &blob)?;
        fs::rename(&tmp, dir.join(format!("{asset}.{ext}")))?;
        Ok(json!({"ok":true,"asset":asset,"size":blob.len()}))
    })
    .await
}

pub(super) async fn configure(gateway: &Arc<Shared>, params: &Value) -> RpcResult {
    let library = gateway.library.clone();
    let (requested, hosted) = gateway.profile_asset_scope(params)?;
    let soul = params
        .get("soul")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let pin_model = params
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .filter(|_| {
            params
                .get("provider")
                .and_then(Value::as_str)
                .is_some_and(|text| !text.trim().is_empty())
        })
        .map(str::to_owned);
    let cleaned = |key: &str| {
        params.get(key).and_then(Value::as_array).map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
                .collect::<std::collections::BTreeSet<_>>()
        })
    };
    let (has_ui_meta, has_description) = (
        params.get("ui_meta").and_then(Value::as_object).is_some(),
        params.get("description").and_then(Value::as_str).is_some(),
    );
    let (disabled_skills, enabled_toolsets, enabled_mcp_servers) = (
        cleaned("disabled_skills"),
        cleaned("enabled_toolsets"),
        cleaned("enabled_mcp_servers"),
    );
    blocking(move || {
        let home = profile_asset_home(&library, hosted, &requested)?;
        let profile = if home == library.root() {
            library
        } else {
            Library::open(&home)?
        };
        let mut applied = serde_json::Map::new();
        // No local ui_meta or description store serves a reader, so those
        // sections report not applied instead of landing in an unread file.
        if has_ui_meta {
            applied.insert("ui_meta".to_owned(), json!(false));
        }
        if let Some(text) = &soul {
            let saved = profile.set_profile_soul("default", text, profile.identity());
            applied.insert("soul".to_owned(), json!(saved.is_ok()));
        }
        if has_description {
            applied.insert("description".to_owned(), json!(false));
        }
        if let Some(model) = &pin_model {
            // No provider-name pin or expensive-model guard exists locally, so a
            // pin writes the model alone and never asks for confirmation.
            applied.insert(
                "model".to_owned(),
                json!(
                    profile
                        .with_profile_write(|root| pin_profile_model(root, model))
                        .is_ok()
                ),
            );
        }
        if let Some(wanted) = &disabled_skills {
            let landed = profile.with_profile_write(|home| {
                for id in skill_catalog::status(home)?.installed {
                    skill_catalog::enable(home, &id, !wanted.contains(&id))?;
                }
                let now = skill_catalog::status(home)?;
                Ok(now
                    .disabled
                    .iter()
                    .filter(|id| now.installed.contains(*id))
                    .collect::<std::collections::BTreeSet<_>>()
                    == wanted
                        .iter()
                        .filter(|id| now.installed.contains(*id))
                        .collect::<std::collections::BTreeSet<_>>())
            });
            applied.insert("skills".to_owned(), json!(landed.unwrap_or(false)));
        }
        if let Some(wanted) = &enabled_toolsets {
            let saved = (|| -> Result<()> {
                let mut keys = std::collections::BTreeSet::new();
                for name in wanted {
                    keys.insert(
                        tool_setting_key(name)
                            .ok_or_else(|| anyhow::anyhow!("Unknown toolset: {name}"))?,
                    );
                }
                let mut changes = serde_json::Map::new();
                for key in [
                    "file_tools",
                    "terminal_tools",
                    "skill_tools",
                    "memory_tool",
                    "clock_tools",
                ] {
                    changes.insert(key.to_owned(), json!(keys.contains(key)));
                }
                ProfileSettings::update(&profile, &changes)?;
                Ok(())
            })();
            applied.insert("toolsets".to_owned(), json!(saved.is_ok()));
        }
        if let Some(wanted) = &enabled_mcp_servers {
            let saved = (|| -> Result<()> {
                // The local granularity is the profile-wide mcp_tools flag, as in
                // tools.configure; a server this profile does not have applies nothing.
                let mut known: std::collections::BTreeSet<String> = plugin_records(&home)?
                    .iter()
                    .flat_map(|(plugin, _)| {
                        plugin
                            .servers
                            .iter()
                            .filter(|kind| *kind != "python")
                            .cloned()
                    })
                    .collect();
                for server in mercury_engine::connector::servers(&home)? {
                    known.insert(server.name);
                }
                ensure!(
                    wanted.iter().all(|name| known.contains(name)),
                    "Unknown MCP server"
                );
                let mut changes = serde_json::Map::new();
                changes.insert("mcp_tools".to_owned(), json!(!wanted.is_empty()));
                ProfileSettings::update(&profile, &changes)?;
                Ok(())
            })();
            applied.insert("mcp_servers".to_owned(), json!(saved.is_ok()));
        }
        let ok = applied
            .values()
            .all(|value| value.as_bool().unwrap_or(false));
        Ok(json!({"ok":ok,"applied":applied}))
    })
    .await
}
