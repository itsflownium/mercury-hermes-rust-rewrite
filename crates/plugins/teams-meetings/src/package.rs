use mercury_engine::plugins::{
    PluginSource, ProvenanceState, installed, provenance_status, updates,
};
use mercury_gateway_core::stock_plugins::MeetingPackageStatus;
use std::path::Path;

pub const PACKAGE_NAME: &str = "teams-pipeline";
pub const TESTED_PACKAGE_VERSION: &str = "0.2.2";

fn make(
    active: bool,
    installed: bool,
    enabled: bool,
    version: Option<String>,
    reason: &str,
) -> MeetingPackageStatus {
    MeetingPackageStatus {
        active,
        installed,
        enabled,
        version,
        tested_version: TESTED_PACKAGE_VERSION.into(),
        reason: reason.into(),
    }
}

/// Read-only evidence about the profile's `teams-pipeline` catalog package.
pub(super) fn status(root: &Path) -> MeetingPackageStatus {
    let rows = match updates::catalog_for_review(root) {
        Ok(rows) => rows,
        Err(_) => return make(false, false, false, None, "catalog is unavailable"),
    };
    let mut matching = rows.into_iter().filter(|row| row.name == PACKAGE_NAME);
    let Some(row) = matching.next() else {
        return make(false, false, false, None, "catalog package is unavailable");
    };
    if matching.next().is_some() {
        return make(
            false,
            false,
            false,
            None,
            "catalog has multiple package entries",
        );
    }
    let Ok(source) = PluginSource::from_catalog(&row.entry) else {
        return make(false, false, false, None, "catalog package pin is invalid");
    };
    let packages = match installed(root) {
        Ok(packages) => packages,
        Err(_) => {
            return make(
                false,
                false,
                false,
                None,
                "installed plugin index is unavailable",
            );
        }
    };
    let mut matching = packages
        .into_iter()
        .filter(|package| package.name == PACKAGE_NAME);
    let Some(package) = matching.next() else {
        return make(
            false,
            false,
            false,
            None,
            "catalog package is not installed",
        );
    };
    if matching.next().is_some() {
        return make(
            false,
            true,
            false,
            None,
            "multiple package installations exist",
        );
    }
    if package
        .provenance
        .as_ref()
        .map(|provenance| &provenance.source)
        != Some(&source)
        || provenance_status(root, &package).state != ProvenanceState::Trusted
    {
        return make(
            false,
            true,
            package.enabled,
            None,
            "package provenance or pin is unverified",
        );
    }
    if !package.enabled {
        return make(
            false,
            true,
            false,
            Some(package.version),
            "catalog package is disabled",
        );
    }
    make(
        true,
        true,
        true,
        Some(package.version),
        "catalog package is enabled",
    )
}
