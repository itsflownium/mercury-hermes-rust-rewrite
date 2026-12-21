use super::*;

impl State {
    /// `endpoint` is the saved endpoint the last session chose.
    pub fn open(config: &mut Config, endpoint: Option<&str>) -> Self {
        let mut state = Self::default();
        let result = (|| -> anyhow::Result<()> {
            let dir = Session::default_dir()?.join("providers");
            let vault = EndpointStore::open(&dir)?;
            state.endpoints = vault.list()?;
            if let Some(profile) = restore_endpoint(&vault, &state.endpoints, config, endpoint)? {
                state.selected_endpoint = Some(profile.id);
                state.endpoint_name = profile.name;
            }
            let options = dir.join("model-options.json");
            match std::fs::read(&options) {
                Ok(bytes) => {
                    anyhow::ensure!(
                        bytes.len() <= 1_048_576,
                        tr("Saved model options are too large")
                    );
                    state.saved = serde_json::from_slice(&bytes)?;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            state.dir = Some(dir);
            state.vault = Some(vault);
            Ok(())
        })();
        if let Err(error) = result {
            state.error = Some(crate::tr_format!(
                "Could not load provider settings: {error}",
                "无法加载提供商设置：{error}",
                "無法載入供應商設定：{error}"
            ));
            state.options_readable = false;
        }
        state.restore_catalog(config);
        state.load_options(config);
        if config.kind.uses_catalog_route()
            && let Some(profile) = state
                .selected_endpoint
                .as_ref()
                .and_then(|id| state.endpoints.iter().find(|profile| &profile.id == id))
        {
            state
                .options
                .fill_native_route(&saved_native_route(profile));
        }
        state
    }
    pub fn current_model<'a>(&'a self, config: &Config) -> Option<std::borrow::Cow<'a, Model>> {
        self.model_for_group(&config.model, self.options.provider_group.as_deref())
    }

    pub(in super::super) fn selected_image_support(
        &self,
        config: &Config,
    ) -> Option<(String, bool)> {
        let scope = scope_for(&config.base_url, config.kind).ok()?;
        let endpoint = image_endpoint(config)?;
        if self.catalog_scope.as_ref() != Some(&scope)
            || self.catalog_endpoint.as_ref() != Some(&endpoint)
            || self.error.is_some()
            || config.model == portal::AUTO_MODEL
            || self
                .options
                .api_base_url
                .as_deref()
                .is_some_and(|base| scope_for(base, config.kind).ok().as_ref() != Some(&endpoint))
            || config
                .cliproxyapi
                .as_deref()
                .is_some_and(|proxy| proxy.billing.is_some() || proxy.imported.is_some())
        {
            return None;
        }
        let mut matches = self.catalog.iter().filter(|model| model.id == config.model);
        let model = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        let support = match self.options.provider_group.as_deref() {
            Some(group) if model.provider_groups.iter().any(|listed| listed == group) => {
                model.group_metadata.get(group)?.supports_vision
            }
            None if !model.group_only
                && model.provider_groups.is_empty()
                && model.group_metadata.is_empty() =>
            {
                model.supports_vision
            }
            _ => None,
        }?;
        Some((endpoint, support))
    }

    pub(in super::super) fn model_for_group(
        &self,
        id: &str,
        group: Option<&str>,
    ) -> Option<std::borrow::Cow<'_, Model>> {
        let model = self.catalog.iter().find(|model| model.id == id)?;
        Some(
            if group.is_some_and(|group| model.group_metadata.contains_key(group)) {
                std::borrow::Cow::Owned(model.clone().for_provider_group(group))
            } else {
                std::borrow::Cow::Borrowed(model)
            },
        )
    }
    pub fn model_label<'a>(&'a self, config: &'a Config) -> &'a str {
        self.catalog
            .iter()
            .find(|model| model.id == config.model)
            .map(|model| model.name.as_str())
            .unwrap_or(if config.model == portal::AUTO_MODEL {
                tr("Auto")
            } else {
                config.model.rsplit('/').next().unwrap_or(&config.model)
            })
    }
    pub fn reasoning_label(&self, kind: ProviderKind) -> &str {
        let effort = self.options.reasoning_effort.as_deref();
        if kind == ProviderKind::CliProxyApi && effort == Some("ultra") {
            tr("Ultra")
        } else {
            super::super::reasoning::short(
                effort.or((kind == ProviderKind::CliProxyApi).then_some("default")),
            )
        }
    }
    pub(super) fn restore_catalog(&mut self, config: &Config) {
        if let Some(models) = mercury_engine::models::cached_catalog(config) {
            self.catalog = models;
            self.catalog_scope = scope_for(&config.base_url, config.kind).ok();
            self.catalog_endpoint.clone_from(&self.catalog_scope);
            // A list restored from the provider's own disk cache has no known age: show it, and
            // revalidate it once when the picker next opens.
            self.catalog_at = None;
        }
    }

    /// How many models this endpoint listed when it last answered, for the form that tests it.
    /// `None` until the address in the form has answered.
    pub(in super::super) fn listed_models(&self, config: &Config) -> Option<usize> {
        let scope = scope_for(&config.base_url, config.kind).ok()?;
        (self.catalog_at.is_some() && self.catalog_scope.as_ref() == Some(&scope))
            .then_some(self.catalog.len())
    }

    pub fn invalidate(&mut self) {
        if self.usage_loading && self.usage_apply.is_none() {
            self.usage_request = None;
            self.usage_loading = false;
        }
        self.generation = self.generation.wrapping_add(1);
        self.loading = false;
        self.catalog.clear();
        self.catalog_scope = None;
        self.catalog_endpoint = None;
        self.catalog_at = None;
        self.catalog_retry_at = None;
        self.catalog_pending = false;
        self.catalog_apply_route = None;
        self.catalog_draft = false;
        self.error = None;
    }
    pub fn load_options(&mut self, config: &Config) {
        let endpoint = self.option_endpoint(config);
        self.options = scope_for(&config.base_url, config.kind)
            .ok()
            .and_then(|wanted| {
                self.saved
                    .entries
                    .iter()
                    .find(|entry| {
                        entry.scope == wanted
                            && entry.model == config.model
                            && entry.kind == config.kind
                            && entry.endpoint == endpoint
                    })
                    .map(|entry| entry.options.clone())
            })
            .unwrap_or_else(|| {
                let provider_group = config
                    .cliproxyapi
                    .as_deref()
                    .and_then(|settings| settings.imported.as_ref())
                    .and_then(|profile| profile.selected.as_ref())
                    .filter(|selected| {
                        selected
                            .model
                            .as_deref()
                            .is_none_or(|id| id == config.model)
                    })
                    .and_then(|selected| selected.group.clone());
                GenerationOptions {
                    provider_group,
                    ..Default::default()
                }
            });
        // The catalog is authoritative for a catalog-routed model's native protocol. Keep a
        // saved protocol when no catalog is loaded yet; clear a stale one once the list is known.
        if config.kind.uses_catalog_route() && !self.catalog.is_empty() {
            let route = self
                .catalog
                .iter()
                .find(|model| model.id == config.model)
                .and_then(|model| {
                    let protocol = model.recommended_api.clone();
                    protocol.map(|protocol| {
                        let base_url = model
                            .api
                            .get(&protocol)
                            .and_then(|api| api.base_url.clone());
                        let reasoning_field = model.reasoning_field(&protocol).map(str::to_owned);
                        (
                            protocol,
                            base_url,
                            reasoning_field,
                            model.reasoning_efforts.clone(),
                        )
                    })
                });
            match route {
                Some((protocol, base_url, reasoning_field, reasoning_efforts)) => {
                    self.options.api_protocol = Some(protocol);
                    self.options.api_base_url = base_url;
                    self.options.reasoning_field = reasoning_field;
                    self.options.reasoning_efforts = reasoning_efforts;
                }
                None => {
                    self.options.api_protocol = None;
                    self.options.api_base_url = None;
                    self.options.reasoning_field = None;
                    self.options.reasoning_efforts.clear();
                }
            }
        }
        self.show_options();
    }
    /// Fills the option fields from the options in use.
    pub(super) fn show_options(&mut self) {
        self.temperature = self
            .options
            .temperature
            .map(|value| value.to_string())
            .unwrap_or_default();
        self.max_output = self
            .options
            .max_output_tokens
            .map(|value| value.to_string())
            .unwrap_or_default();
        self.reasoning = self.options.reasoning_effort.clone().unwrap_or_default();
    }
    pub(super) fn option_endpoint(&self, config: &Config) -> Option<String> {
        (config.kind == ProviderKind::CliProxyApi)
            .then(|| self.selected_endpoint.clone())
            .flatten()
    }

    pub(in super::super) fn save_options(&mut self, config: &Config) -> Result<(), String> {
        if !self.options_readable {
            return Err(tr(
                "Saved model options could not be read; existing values were left unchanged.",
            )
            .into());
        }
        let wanted = scope_for(&config.base_url, config.kind).map_err(|e| e.to_string())?;
        self.options.validate().map_err(|e| e.to_string())?;
        let endpoint = self.option_endpoint(config);
        if let Some(entry) = self.saved.entries.iter_mut().find(|entry| {
            entry.scope == wanted
                && entry.model == config.model
                && entry.kind == config.kind
                && entry.endpoint == endpoint
        }) {
            entry.options = self.options.clone();
        } else {
            if self.saved.entries.len() >= 512 {
                return Err(tr("Model settings storage limit reached").into());
            }
            self.saved.entries.push(OptionEntry {
                scope: wanted,
                model: config.model.clone(),
                kind: config.kind,
                options: self.options.clone(),
                endpoint,
            });
        }
        let dir = self
            .dir
            .as_ref()
            .ok_or(tr("Private provider storage is unavailable"))?;
        let path = dir.join("model-options.json");
        if std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_symlink()) {
            return Err(tr("Model settings file must not be a link").into());
        }
        let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
        serde_json::to_writer_pretty(&mut file, &self.saved).map_err(|e| e.to_string())?;
        file.flush().map_err(|e| e.to_string())?;
        file.as_file().sync_all().map_err(|e| e.to_string())?;
        file.persist(path).map_err(|e| e.error.to_string())?;
        Ok(())
    }
    pub(super) fn reload_endpoints(&mut self) {
        if let Some(vault) = &self.vault {
            match vault.list() {
                Ok(endpoints) => self.endpoints = endpoints,
                Err(error) => self.error = Some(error.to_string()),
            }
        }
    }
}
