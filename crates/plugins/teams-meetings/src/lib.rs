//! Optional Microsoft Teams meetings catalog integration for the native profile gateway.
//!
//! The gateway owns notification admission, durable meeting jobs, delivery
//! receipts and revocation. This crate translates Microsoft Graph change
//! notifications, resolves meetings and their transcript or recording
//! artifacts, reuses Mercury's local transcription service for recordings, and
//! sends summaries to the configured Teams destination.
mod graph;
mod package;
mod pipeline;
mod settings;
mod summary;

#[cfg(test)]
mod tests;

use mercury_gateway_core::stock_plugins::{
    MeetingDeliveryInput, MeetingDeliveryOutcome, MeetingFailure, MeetingFuture, MeetingJobInput,
    MeetingPackageStatus, MeetingProcessOutcome, TeamsMeetingsPlugin,
};
pub use package::{PACKAGE_NAME, TESTED_PACKAGE_VERSION};
use std::path::Path;

pub const PLUGIN: TeamsMeetingsPlugin = TeamsMeetingsPlugin {
    package: package::status,
    validate: settings::validate,
    authorize: settings::authorize,
    policy: settings::policy,
    process,
    deliver,
};

pub fn package_status(root: &Path) -> MeetingPackageStatus {
    package::status(root)
}

fn process(
    input: MeetingJobInput,
) -> MeetingFuture<'static, Result<MeetingProcessOutcome, MeetingFailure>> {
    Box::pin(pipeline::process(input))
}

fn deliver(
    input: MeetingDeliveryInput,
) -> MeetingFuture<'static, Result<MeetingDeliveryOutcome, MeetingFailure>> {
    Box::pin(pipeline::deliver(input))
}
