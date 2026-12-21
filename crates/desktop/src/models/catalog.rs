use super::*;

pub(super) fn normalize(value: &str) -> String {
    value
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

pub(super) fn group_label<'a>(config: &'a Config, group: &'a str) -> &'a str {
    config.cliproxyapi.as_ref().map_or_else(
        || provider_group_label(group),
        |settings| settings.group_label(group),
    )
}

pub(super) fn catalog_groups(app: &Mercury) -> Vec<(Option<&str>, Vec<&Model>)> {
    let mut groups = BTreeMap::<&str, Vec<&Model>>::new();
    let mut default = Vec::new();
    for model in &app.models.catalog {
        // The Go catalog also lists decision and embedding models; the chat picker
        // only offers text chat models. Command Code's catalog carries no `type`, so keep
        // every row (future-proof for a `type` field).
        if app.config.kind == ProviderKind::OpenCodeGo && !model.is_chat() {
            continue;
        }
        for group in &model.provider_groups {
            groups.entry(group).or_default().push(model);
        }
        if !model.group_only {
            default.push(model);
        }
    }
    let mut sections: Vec<_> = groups
        .into_iter()
        .map(|(group, models)| (Some(group), models))
        .collect();
    if !default.is_empty() {
        sections.push((None, default));
    }
    sections
}
