//! `hermes.desktop.long_frames.sum` (hermes_cli/observability/shared_metrics_desktop_frames.py):
//! how often the desktop window stutters, per UTC day, reported under the shared-metrics v4 contract.
//!
//! Only frames the window actually produced are timed. iced broadcasts `RedrawRequested` to raw event
//! subscriptions after `UserInterface::draw`, so the span from the instant carried by that event to
//! the moment this window handles it is the frame's foreground work: update, view, layout and draw.
//! That is the browser's long animation frame measured through rendering, which is what upstream
//! counts. Gaps between redraw requests are idle and are never a frame, and presentation is not
//! observable from an iced application, so neither is measured.
//!
//! A completed UTC day is frozen into `usage-frames.json` in the profile's data folder: one entry per
//! day, written under the same lock as the share answer, with a `package_id` that survives retries so a
//! lost acknowledgement is not a duplicate day. Delivery is its own package and its own request, so a
//! backend that refuses the histogram cannot take the day's ordinary activity package down with it.
//! Nothing is collected, kept or sent unless this profile answered Share.
//!
//! Every journal write re-reads the share answer under the journal's lock: consent and journal are
//! separate files, so a window still holding a stale answer would otherwise bring back the journal the
//! answering window deleted on withdrawal, and so would a delivery that completes after it.
//!
//! The open day has one slot in the journal and every window merges its own new counts into it, so two
//! windows of one profile report the day as one package. A window that restored the slot adds only what
//! it measured on top of it, and the slot is frozen once when the day rolls over.
use super::{Mercury, Message};
use crate::i18n::tr;
use chrono::{DateTime, Duration as Chrono, NaiveDate, SecondsFormat, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The journal lives beside the share answer, in this profile's own data folder.
pub(super) const FILE: &str = "usage-frames.json";
pub(super) const METRIC: &str = "hermes.desktop.long_frames.sum";
/// The closed duration buckets, smallest first. The browser reports frames of 50 ms or more, so
/// `50ms_to_100ms` is the mild band under the 100 ms slow-frame threshold and the rest match it.
pub(super) const BUCKETS: [&str; 5] = [
    "50ms_to_100ms",
    "100ms_to_250ms",
    "250ms_to_1s",
    "1s_to_5s",
    "gte_5s",
];
/// Visible time is credited on this beat; the day's frames ride the same tick into the journal.
const TICK: Duration = Duration::from_secs(60);
/// Pending days are retried on this beat, apart from the daily activity package's own hour.
const DELIVER: Duration = Duration::from_secs(3600);
/// The tick period plus slack. A longer span means no tick ran in between, so the machine slept with
/// the window up: none of it was foreground time.
const MAX_CREDIT_MS: i64 = 2 * 60_000;
/// A frame that appears to have taken longer than this started before the machine slept; the draw
/// completed after the wake, so it is not a frame the person sat through.
const MAX_FRAME_MS: u64 = 5 * 60_000;
/// A claim older than this belongs to a window that is gone, so the day may be retried.
const CLAIM_SECS: i64 = 10 * 60;
/// Finished days are kept for retry, and days already reported are remembered, for this long.
const KEEP_DAYS: i64 = 8;

/// One day's histogram: closed bucket names, never capped, plus the day's visible time.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Day {
    #[serde(default)]
    pub(super) day: String,
    /// Stable across retries of the same frozen day, so a lost acknowledgement is deduplicated.
    #[serde(default)]
    pub(super) package_id: String,
    #[serde(default)]
    pub(super) visible_ms: u64,
    #[serde(default)]
    pub(super) frames: BTreeMap<String, u64>,
}

impl Day {
    /// Nothing counted and no visible time: not worth a journal entry and not a package.
    fn is_empty(&self) -> bool {
        self.visible_ms == 0 && self.frames.is_empty()
    }

    /// What this window measured on top of a copy it restored from the journal. Two windows that
    /// restore the same copy must not both carry the restored counts into the finished day, so only the
    /// difference belongs to the window that measured it. A copy from another day is no baseline.
    fn on_top_of(&self, baseline: &Day) -> Day {
        let empty = Day::default();
        let baseline = if baseline.day == self.day {
            baseline
        } else {
            &empty
        };
        let frames = self
            .frames
            .iter()
            .filter_map(|(bucket, count)| {
                let mine =
                    count.saturating_sub(baseline.frames.get(bucket).copied().unwrap_or_default());
                (mine > 0).then(|| (bucket.clone(), mine))
            })
            .collect();
        Day {
            day: self.day.clone(),
            package_id: String::new(),
            visible_ms: self.visible_ms.saturating_sub(baseline.visible_ms),
            frames,
        }
    }

    /// Fold another window's counts in: the open slot is one day shared by every window of the profile.
    fn plus(mut self, other: &Day) -> Day {
        self.visible_ms = self.visible_ms.saturating_add(other.visible_ms);
        for (bucket, count) in &other.frames {
            *self.frames.entry(bucket.clone()).or_default() += count;
        }
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Claim {
    attempt: String,
    at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Journal {
    /// The day this profile is still collecting, written on every tick so a restart resumes it.
    #[serde(default)]
    today: Option<Day>,
    /// Finished days waiting for a report, one entry per UTC day.
    #[serde(default)]
    pending: Vec<Day>,
    /// Days already accepted, so a retried or second window cannot report them again.
    #[serde(default)]
    reported: BTreeMap<String, i64>,
    /// Days a window is sending right now. A second window skips them instead of sending in parallel.
    #[serde(default)]
    claims: BTreeMap<String, Claim>,
}

impl Journal {
    /// Move a day into the pending list. A day that was already reported is dropped: the backend's
    /// own per-day latch would discard it anyway, and a second row would be a duplicate day.
    fn freeze(&mut self, mut day: Day) {
        if day.day.is_empty() || self.reported.contains_key(&day.day) {
            return;
        }
        if let Some(existing) = self.pending.iter_mut().find(|entry| entry.day == day.day) {
            existing.visible_ms = existing.visible_ms.saturating_add(day.visible_ms);
            for (bucket, count) in std::mem::take(&mut day.frames) {
                *existing.frames.entry(bucket).or_default() += count;
            }
            return;
        }
        if day.package_id.is_empty() {
            day.package_id = uuid::Uuid::new_v4().to_string();
        }
        self.pending.push(day);
        self.pending.sort_by(|left, right| left.day.cmp(&right.day));
    }

    /// Take the open slot when it belongs to `day`. A slot another window already carried into the next
    /// day is left where it is: consuming it here would drop that window's checkpoint.
    fn take_open(&mut self, day: &str) -> Option<Day> {
        if self.today.as_ref().is_some_and(|open| open.day == day) {
            self.today.take()
        } else {
            None
        }
    }

    /// Claim the oldest day no other window is sending, so two windows never report one day twice.
    fn claim(&mut self, attempt: String, now: i64) -> Option<(Day, String)> {
        let day = self
            .pending
            .iter()
            .find(|entry| !self.claims.contains_key(&entry.day))?
            .clone();
        self.claims.insert(
            day.day.clone(),
            Claim {
                attempt: attempt.clone(),
                at: now,
            },
        );
        Some((day, attempt))
    }

    fn accept(&mut self, day: &str, attempt: &str, now: i64) {
        if self.claims.get(day).map(|claim| claim.attempt.as_str()) != Some(attempt) {
            return;
        }
        self.claims.remove(day);
        self.pending.retain(|entry| entry.day != day);
        self.reported.insert(day.to_owned(), now);
    }

    fn release(&mut self, day: &str, attempt: &str) {
        if self.claims.get(day).map(|claim| claim.attempt.as_str()) == Some(attempt) {
            self.claims.remove(day);
        }
    }

    /// Forget claims whose window is gone and days too old to be reported, so the journal stays bounded.
    fn prune(&mut self, now: i64) {
        let now_at = DateTime::from_timestamp(now, 0).unwrap_or_else(Utc::now);
        let oldest = (now_at - Chrono::days(KEEP_DAYS)).date_naive().to_string();
        self.claims.retain(|_, claim| now - claim.at <= CLAIM_SECS);
        self.reported.retain(|day, _| day >= &oldest);
        self.pending
            .retain(|entry| entry.day >= oldest || self.claims.contains_key(&entry.day));
    }
}

fn journal_path(scope: &Path) -> PathBuf {
    scope.with_file_name(FILE)
}

fn read(path: &Path) -> Journal {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
        Err(_) => Journal::default(),
    }
}

/// Read, change and durably replace the journal under the settings lock every window shares. An edit
/// that returns `None` leaves the journal untouched, so a write can be refused without recreating the
/// file it was meant to change.
fn locked<T>(
    path: &Path,
    edit: impl FnOnce(&mut Journal) -> Option<T>,
) -> Result<Option<(Journal, T)>, String> {
    let folder = path.parent().ok_or(tr("No settings folder was found."))?;
    std::fs::create_dir_all(folder).map_err(|error| error.to_string())?;
    let _lock = super::credential_files::lock(path)?;
    let mut journal = read(path);
    let Some(result) = edit(&mut journal) else {
        return Ok(None);
    };
    let bytes = serde_json::to_vec(&journal).map_err(|error| error.to_string())?;
    super::credential_files::replace(path, &bytes)?;
    Ok(Some((journal, result)))
}

/// Seed or read a journal for fixtures.
#[cfg(test)]
fn change<T>(path: &Path, edit: impl FnOnce(&mut Journal) -> T) -> Result<(Journal, T), String> {
    Ok(locked(path, |journal| Some(edit(journal)))?.expect("an unguarded edit always writes"))
}

/// Edit the journal one scope keeps, but only while that scope still answers Share. The answer is read
/// again inside the journal's lock, because consent and journal are separate files: a window whose
/// cached answer went stale must not write the journal the answering window deleted on withdrawal, and
/// neither must a delivery that completes after it.
fn change_shared<T>(
    scope: &Path,
    edit: impl FnOnce(&mut Journal) -> T,
) -> Result<Option<(Journal, T)>, String> {
    locked(&journal_path(scope), |journal| {
        super::usage_stats::shared(scope).then(|| edit(journal))
    })
}

/// The closed duration bucket of one frame, or `None` below the 50 ms the browser reports.
pub(super) fn bucket(ms: u64) -> Option<&'static str> {
    match ms {
        0..=49 => None,
        50..=99 => Some("50ms_to_100ms"),
        100..=249 => Some("100ms_to_250ms"),
        250..=999 => Some("250ms_to_1s"),
        1_000..=4_999 => Some("1s_to_5s"),
        _ => Some("gte_5s"),
    }
}

/// The closed visible-time bucket a day carries on every row, so a rate is computable.
pub(super) fn visible_bucket(visible_ms: u64) -> &'static str {
    match visible_ms {
        0 => "0",
        1..=299_999 => "lt_5m",
        300_000..=1_799_999 => "5m_to_30m",
        1_800_000..=7_199_999 => "30m_to_2h",
        7_200_000..=21_599_999 => "2h_to_6h",
        _ => "gte_6h",
    }
}

/// One metric row per bucket the day counted, or one `none` row for a visible day without long frames.
/// A day the window was never visible has no rows, so it is never reported at all.
fn rows(day: &Day) -> Vec<Value> {
    let visible = visible_bucket(day.visible_ms);
    let mut rows: Vec<Value> = day
        .frames
        .iter()
        .filter(|(bucket, count)| **count > 0 && BUCKETS.contains(&bucket.as_str()))
        .map(|(bucket, count)| {
            json!({
                "name": METRIC,
                "type": "counter",
                "dimensions": { "frame_bucket": bucket, "visible_minutes_bucket": visible },
                "value": count,
            })
        })
        .collect();
    if rows.is_empty() && visible != "0" {
        rows.push(json!({
            "name": METRIC,
            "type": "counter",
            "dimensions": { "frame_bucket": "none", "visible_minutes_bucket": visible },
            "value": 1,
        }));
    }
    rows
}

/// One finished day as a v4 package covering that UTC day, in the same shape as the daily activity
/// package and with the same install ID and resource block. `None` for a day with nothing to report.
pub(super) fn package(install_id: &str, day: &Day, now: DateTime<Utc>) -> Option<Value> {
    let start = NaiveDate::parse_from_str(&day.day, "%Y-%m-%d")
        .ok()?
        .and_hms_opt(0, 0, 0)?;
    let end = start + Chrono::days(1);
    let metrics = rows(day);
    if metrics.is_empty() {
        return None;
    }
    let stamp = |at: DateTime<Utc>| at.to_rfc3339_opts(SecondsFormat::Secs, true);
    Some(json!({
        "schema_version": "hermes.shared_metrics.v4",
        "package_id": day.package_id,
        "install_id": install_id,
        "period_start": stamp(Utc.from_utc_datetime(&start)),
        "period_end": stamp(Utc.from_utc_datetime(&end)),
        "generated_at": stamp(now),
        "resource": super::usage_stats::resource(),
        "metrics": metrics,
    }))
}

#[derive(Debug, Clone, Default)]
pub(super) struct State {
    /// The `usage-stats.json` this state answers to: this profile's share answer and install ID.
    scope: Option<PathBuf>,
    sharing: bool,
    /// The day still being collected.
    live: Day,
    /// The counts of `live` this window has already merged into the journal's open slot. Only what goes
    /// beyond this is its own new measurement, so a slot another window also wrote is never counted
    /// twice.
    written: Day,
    /// When the clock last credited this window as visible; `None` while it is hidden.
    since: Option<DateTime<Utc>>,
    /// The redraw that was last counted, so one frame is never counted twice.
    last_frame: Option<Instant>,
    journal: Journal,
    sending: bool,
}

impl State {
    pub fn load() -> Self {
        Self::open(super::usage_stats::path(), Utc::now())
    }

    /// Load a profile's scope: its share answer, its open day and its pending days.
    pub(super) fn open(scope: Option<PathBuf>, now: DateTime<Utc>) -> Self {
        let sharing = scope.as_deref().is_some_and(super::usage_stats::shared);
        let mut state = Self {
            scope,
            sharing,
            ..Self::default()
        };
        if sharing {
            state.resume(now);
        }
        state
    }

    #[cfg(test)]
    pub(super) fn sharing(&self) -> bool {
        self.sharing
    }

    /// Re-read the scope. Switching profiles loads the new profile's state (the old scope's journal is
    /// left untouched); revoking consent drops this one.
    pub(super) fn reload(&mut self) {
        self.reload_at(super::usage_stats::path(), Utc::now());
    }

    pub(super) fn reload_at(&mut self, scope: Option<PathBuf>, now: DateTime<Utc>) {
        if scope != self.scope {
            *self = Self::open(scope, now);
            return;
        }
        if !self.sharing
            && self
                .scope
                .as_deref()
                .is_some_and(super::usage_stats::shared)
        {
            self.sharing = true;
            self.resume(now);
        } else if self.sharing
            && !self
                .scope
                .as_deref()
                .is_some_and(super::usage_stats::shared)
        {
            self.revoke();
        }
    }

    /// Consent withdrawn: stop collecting and drop everything this scope kept.
    pub(super) fn revoke(&mut self) {
        self.sharing = false;
        if let Some(path) = self.scope.as_deref().map(journal_path) {
            // Delete under the journal's lock: a window that is mid-write either lands before this
            // delete and is dropped here, or lands after it and finds the withdrawn answer in
            // `change_shared` instead of recreating the file.
            if super::credential_files::lock(&path).is_ok() {
                let _ = std::fs::remove_file(path);
            }
        }
        self.live = Day::default();
        self.written = Day::default();
        self.journal = Journal::default();
        self.since = None;
        self.last_frame = None;
    }

    fn resume(&mut self, now: DateTime<Utc>) {
        let Some(scope) = self.scope.clone() else {
            return;
        };
        let today = now.date_naive().to_string();
        // Nothing to consume or freeze: no lock and no write, so loading an empty profile leaves no file.
        let seen = read(&journal_path(&scope));
        if seen.today.is_none() {
            self.journal = seen;
            self.since = Some(now);
            return;
        }
        let at = now.timestamp();
        // Another window may checkpoint between any unlocked read and the lock, so the slot this window
        // consumes is the one the locked journal holds now: today's is continued here, an older day the
        // app stopped collecting is frozen, and a slot already carried past this window's day is left
        // where it is.
        match change_shared(&scope, |journal| {
            journal.prune(at);
            if let Some(stale) = journal
                .today
                .take_if(|slot| slot.day.as_str() < today.as_str())
            {
                journal.freeze(stale);
            }
            // Today's slot stays in the journal: this window continues it and saves into it.
            journal.today.clone().filter(|slot| slot.day == today)
        }) {
            Ok(Some((journal, open))) => {
                self.journal = journal;
                if let Some(open) = open {
                    self.written = open.clone();
                    self.live = open;
                }
                self.since = Some(now);
            }
            Ok(None) => self.revoke(),
            Err(_) => {}
        }
    }

    /// Make `live` the day containing `now`, returning the day the clock just left.
    fn open_day(&mut self, now: DateTime<Utc>) -> Option<Day> {
        let today = now.date_naive().to_string();
        if self.live.day.is_empty() {
            self.live.day = today;
            return None;
        }
        if self.live.day == today {
            return None;
        }
        let finished = std::mem::replace(
            &mut self.live,
            Day {
                day: today,
                ..Day::default()
            },
        );
        Some(finished)
    }

    /// Credit the visible span since the last beat, then move the clock. A span longer than the tick
    /// period plus slack means no beat ran, so the machine slept and none of it was foreground time.
    fn advance(&mut self, now: DateTime<Utc>, visible: bool) -> Option<Day> {
        if let Some(since) = self.since {
            if self.live.day.is_empty() {
                self.live.day = since.date_naive().to_string();
            }
            // A span longer than the tick period plus slack means no beat ran, so the machine slept
            // with the window up: none of it was foreground time. A span of zero or less means the
            // clock did not move forward, so there is nothing to credit either. Written as one range
            // so both edges of the rule are testable.
            let span = (now - since).num_milliseconds();
            if (1..=MAX_CREDIT_MS).contains(&span) {
                self.live.visible_ms = self.live.visible_ms.saturating_add(span as u64);
            }
        }
        self.since = visible.then_some(now);
        self.open_day(now)
    }

    /// Count one foreground frame and fold it into the day it was drawn in.
    pub(super) fn observe(
        &mut self,
        now: DateTime<Utc>,
        visible: bool,
        started: Instant,
        seen: Instant,
    ) {
        if !self.sharing {
            return;
        }
        let Some(ms) = seen
            .checked_duration_since(started)
            .map(|span| span.as_millis() as u64)
        else {
            return;
        };
        if ms > MAX_FRAME_MS || self.last_frame == Some(started) {
            return;
        }
        self.last_frame = Some(started);
        if let Some(day) = self.advance(now, visible) {
            self.freeze(day);
        }
        if !visible {
            return;
        }
        self.open_day(now);
        if let Some(bucket) = bucket(ms) {
            *self.live.frames.entry(bucket.to_owned()).or_default() += 1;
        }
    }

    /// The tick: credit visible time, settle a finished day and write the open one down.
    pub(super) fn tick(&mut self, now: DateTime<Utc>, visible: bool) -> Option<Day> {
        if !self.sharing {
            return None;
        }
        let finished = self.advance(now, visible);
        if let Some(day) = finished.clone() {
            self.freeze(day);
        }
        self.save(now);
        finished
    }

    /// Freeze a finished day and clear the open slot it came from, in one durable step. The slot holds
    /// what every window saved, so the finished day is that slot plus the counts this window measured on
    /// top of what it wrote; a window that freezes second finds the slot gone and adds only its own
    /// remainder.
    fn freeze(&mut self, day: Day) {
        let written = std::mem::take(&mut self.written);
        let fresh = day.on_top_of(&written);
        let Some(scope) = self.scope.clone() else {
            return;
        };
        let stable = day.day.clone();
        match change_shared(&scope, |journal| {
            let total = journal
                .take_open(&stable)
                .unwrap_or_else(|| Day {
                    day: stable.clone(),
                    ..Day::default()
                })
                .plus(&fresh);
            if !total.is_empty() {
                journal.freeze(total);
            }
        }) {
            Ok(Some((journal, ()))) => self.journal = journal,
            Ok(None) => self.revoke(),
            Err(_) => {}
        }
    }

    /// Write the day still being collected down. The open slot is shared, so this merges the counts this
    /// window has not written yet into whatever another window already saved there instead of replacing
    /// it: one window's checkpoint never drops another window's measurements.
    fn save(&mut self, now: DateTime<Utc>) {
        let Some(scope) = self.scope.clone() else {
            return;
        };
        let day = self.live.clone();
        if day.day != now.date_naive().to_string() || day.is_empty() {
            return;
        }
        let fresh = day.on_top_of(&self.written);
        let stable = day.day.clone();
        match change_shared(&scope, |journal| {
            let kept = journal.take_open(&stable);
            if kept.is_none() && journal.today.is_some() {
                // The slot belongs to another day, which its own window is collecting: keep it. This
                // tick's counts are not written, so they stay unmarked and are frozen with the day at
                // its rollover.
                return false;
            }
            let day_open = kept.unwrap_or_else(|| Day {
                day: stable.clone(),
                ..Day::default()
            });
            journal.today = Some(day_open.plus(&fresh)).filter(|open| !open.is_empty());
            true
        }) {
            Ok(Some((journal, persisted))) => {
                self.journal = journal;
                if persisted {
                    // Only the counts this edit actually put in the journal are written off.
                    self.written = day;
                }
            }
            Ok(None) => self.revoke(),
            Err(_) => {}
        }
    }

    /// Claim the oldest finished day, so exactly one window sends it.
    pub(super) fn claim(&mut self, now: DateTime<Utc>) -> Option<(Day, String)> {
        if !self.sharing {
            return None;
        }
        let scope = self.scope.clone()?;
        let at = now.timestamp();
        let (journal, claimed) = match change_shared(&scope, |journal| {
            journal.prune(at);
            journal.claim(uuid::Uuid::new_v4().to_string(), at)
        }) {
            Ok(Some(claimed)) => claimed,
            Ok(None) => {
                self.revoke();
                return None;
            }
            Err(_) => return None,
        };
        self.journal = journal;
        claimed
    }

    /// The backend took the day: latch it so it is never sent again.
    pub(super) fn accept(
        &mut self,
        day: &str,
        attempt: &str,
        now: DateTime<Utc>,
    ) -> Result<(), String> {
        let scope = self
            .scope
            .clone()
            .ok_or(tr("No settings folder was found."))?;
        let at = now.timestamp();
        match change_shared(&scope, |journal| journal.accept(day, attempt, at)) {
            Ok(Some((journal, ()))) => {
                self.journal = journal;
                Ok(())
            }
            Ok(None) => {
                self.revoke();
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    /// The report failed: release the claim so the same frozen day retries later.
    pub(super) fn release(&mut self, day: &str, attempt: &str) -> Result<(), String> {
        let scope = self
            .scope
            .clone()
            .ok_or(tr("No settings folder was found."))?;
        match change_shared(&scope, |journal| journal.release(day, attempt)) {
            Ok(Some((journal, ()))) => {
                self.journal = journal;
                Ok(())
            }
            Ok(None) => {
                self.revoke();
                Ok(())
            }
            Err(error) => Err(error),
        }
    }
}

/// Receives the redraw iced broadcasts after it has drawn the frame; the instant is the frame's start.
fn frame_event(
    event: iced::Event,
    _status: iced::event::Status,
    window: iced::window::Id,
) -> Option<Message> {
    match event {
        iced::Event::Window(iced::window::Event::RedrawRequested(started)) => {
            Some(Message::UsageFrames(Action::Frame {
                window,
                started,
                seen: Instant::now(),
            }))
        }
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Action {
    /// A frame this window drew: the redraw started at `started` and reached this window at `seen`.
    Frame {
        window: iced::window::Id,
        started: Instant,
        seen: Instant,
    },
    /// The minute beat: visible time, the day boundary and the journal.
    Tick,
    /// The hourly beat: report finished days, apart from the daily activity package.
    Deliver,
    Sent {
        day: String,
        attempt: String,
        result: Result<(), String>,
    },
}

/// Only while this profile shares, and only for the main window: the HUD, quick entry and pet windows
/// are not the foreground desktop the histogram describes.
pub(super) fn subscription(app: &Mercury) -> iced::Subscription<Message> {
    if !app.usage_stats.sharing() {
        return iced::Subscription::none();
    }
    iced::Subscription::batch([
        iced::time::every(TICK).map(|_| Message::UsageFrames(Action::Tick)),
        iced::time::every(DELIVER).map(|_| Message::UsageFrames(Action::Deliver)),
        iced::event::listen_raw(frame_event),
    ])
}

/// One finished day's package. Consent, the claim and the install ID are read again here, so a window
/// that lost consent, or lost the claim to another window, cannot deliver for the old scope.
pub(super) async fn post(
    scope: &Path,
    day: &Day,
    attempt: &str,
    url: &str,
    now: DateTime<Utc>,
) -> Result<(), String> {
    if !super::usage_stats::shared(scope) {
        return Err(tr("Usage sharing settings changed before sending.").into());
    }
    if read(&journal_path(scope))
        .claims
        .get(&day.day)
        .map(|claim| claim.attempt.as_str())
        != Some(attempt)
    {
        return Err(tr("Another window took over this day before sending.").into());
    }
    let Some(body) = package(&super::usage_stats::install_id(scope)?, day, now) else {
        return Ok(());
    };
    super::usage_stats::send(url, &body).await
}

pub(super) fn update(app: &mut Mercury, action: Action) -> iced::Task<Message> {
    let now = Utc::now();
    match action {
        Action::Frame {
            window,
            started,
            seen,
        } => {
            let visible = !app.minimized && app.webview.window == Some(window);
            app.usage_frames.observe(now, visible, started, seen);
        }
        Action::Tick => {
            let visible = !app.minimized;
            app.usage_frames.tick(now, visible);
            // The window reports minimization where the platform supports it; re-read it on the beat so
            // a minimized interval is never credited as foreground time.
            if let Some(main) = app.webview.window {
                app.visibility_revision += 1;
                let revision = app.visibility_revision;
                return iced::window::is_minimized(main)
                    .map(move |minimized| Message::WindowMinimized(revision, minimized));
            }
        }
        Action::Deliver => {
            if app.usage_frames.sending || cfg!(test) {
                return iced::Task::none();
            }
            let Some((day, attempt)) = app.usage_frames.claim(now) else {
                return iced::Task::none();
            };
            let Some(scope) = app.usage_frames.scope.clone() else {
                return iced::Task::none();
            };
            app.usage_frames.sending = true;
            return iced::Task::perform(
                async move {
                    let result =
                        post(&scope, &day, &attempt, super::usage_stats::ENDPOINT, now).await;
                    (day.day, attempt, result)
                },
                |(day, attempt, result)| {
                    Message::UsageFrames(Action::Sent {
                        day,
                        attempt,
                        result,
                    })
                },
            );
        }
        Action::Sent {
            day,
            attempt,
            result,
        } => {
            app.usage_frames.sending = false;
            let outcome = if result.is_ok() {
                app.usage_frames.accept(&day, &attempt, now)
            } else {
                app.usage_frames.release(&day, &attempt)
            };
            if let Err(error) = outcome {
                app.error(error);
            }
        }
    }
    iced::Task::none()
}

#[cfg(test)]
mod tests;
