//! Portal billing: the optional account plugin that shows the signed-in account's balance and
//! free-tier promotions. Disabled by default — when it is off the Billing settings entry, the rail
//! Usage button and the sign-in square all disappear and no Portal billing request is ever made.
//! The panel itself stays strictly read-only: it can refresh the balance and open the portal in a
//! browser, nothing more.
use crate::tr;
use crate::{Mercury, Message};
use iced::{
    Element, Task,
    widget::{button, column, row, text},
};

/// The visible billing account scope: `None` means the currently signed-in portal account. A reply
/// tagged with another scope arrived too late — the visible account changed in the meantime.
type AccountScope = Option<String>;

/// What the settings pane shows, in classification order.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum DisplayState {
    /// The optional account plugin is off: no request, no entry point, no promotion.
    Disabled,
    /// Enabled but nobody is signed in to the portal.
    SignedOut,
    /// A balance readout succeeded.
    Balance(Vec<(String, String)>),
    /// The account is signed in but has no billing details (not eligible for the paid tier).
    Ineligible,
    /// The readout failed; carries the error text.
    Unavailable(String),
    /// Enabled and signed in but no readout has arrived yet.
    Idle,
}

#[derive(Default)]
pub struct State {
    request: u64,
    loading: bool,
    rows: Option<Result<Vec<(String, String)>, String>>,
    /// Optional-account-plugin switch. Off by default.
    enabled: bool,
    /// The account scope the visible readout belongs to.
    account: AccountScope,
}
impl State {
    /// Whether the optional account plugin is on.
    pub fn enabled(&self) -> bool { self.enabled }
    /// Drop the readout and retire the request id so a reply still in flight lands on nothing.
    pub fn clear(&mut self) {
        self.loading = false;
        self.rows = None;
        self.request = self.request.wrapping_add(1);
    }
    /// Turn the optional account plugin on or off. Disabling drops any pending or shown readout.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled { self.clear(); }
    }
    /// Point the panel at another account scope. `clear` retires the in-flight request so a late
    /// reply cannot overwrite the new account's state.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_account(&mut self, account: AccountScope) {
        if self.account == account { return; }
        self.account = account;
        self.clear();
    }
}
#[derive(Clone, Debug)]
pub enum Action { Refresh, Loaded(u64, AccountScope, Result<Vec<(String, String)>, String>) }

pub fn update(app: &mut Mercury, action: Action) -> Task<Message> {
    let state = &mut app.billing;
    match action {
        Action::Refresh if state.enabled && app.portal_connected && !state.loading => {
            state.loading = true;
            state.request = state.request.wrapping_add(1);
            let id = state.request;
            let account = state.account.clone();
            return Task::perform(
                async { mercury_engine::portal::billing_overview().await.map_err(|error| error.to_string()) },
                move |rows| Message::Billing(Action::Loaded(id, account, rows)),
            );
        }
        Action::Loaded(id, account, result) if id == state.request && account == state.account => {
            state.loading = false;
            state.rows = Some(result);
        }
        _ => {}
    }
    Task::none()
}

/// Classify the current billing pane without touching state — the view is a pure rendering of this.
pub(super) fn display_state(app: &Mercury) -> DisplayState {
    if !app.billing.enabled { return DisplayState::Disabled; }
    if !app.portal_connected { return DisplayState::SignedOut; }
    match &app.billing.rows {
        Some(Ok(rows)) if rows.is_empty() => DisplayState::Ineligible,
        Some(Ok(rows)) => DisplayState::Balance(rows.clone()),
        Some(Err(error)) => DisplayState::Unavailable(error.clone()),
        None => DisplayState::Idle,
    }
}

pub fn view(app: &Mercury) -> Element<'_, Message> {
    use iced::widget::{Space, scrollable};
    use iced::{Alignment, Length::Fill};
    let mut body = column![].spacing(10);
    let refresh = match display_state(app) {
        DisplayState::Disabled => {
            body = body.push(text(tr("The account plugin is disabled.")).size(13));
            false
        }
        DisplayState::SignedOut => {
            body = body
                .push(text(tr("Connect to Nous Portal to see billing details.")).size(13))
                .push(row![button(text(tr("Sign in with Nous Portal")).size(13)).on_press(Message::PortalStart)]);
            false
        }
        DisplayState::Balance(rows) => {
            for (label, value) in rows { body = body.push(row![text(label).size(13).width(220), text(value).size(13)].spacing(12)); }
            true
        }
        DisplayState::Ineligible => {
            body = body.push(text(tr("No billing details are available for this account.")).size(13));
            true
        }
        DisplayState::Unavailable(error) => {
            body = body.push(text(error).size(13));
            true
        }
        DisplayState::Idle => {
            body = body.push(text(tr("Loading billing details…")).size(13));
            true
        }
    };
    let body = if refresh {
        body.push(Space::new().height(12)).push(row![
            button(text(if app.billing.loading { tr("Refreshing…") } else { tr("Refresh") }).size(13))
                .on_press_maybe((!app.billing.loading).then_some(Message::Billing(Action::Refresh))),
            button(text(tr("Manage billing in Nous Portal")).size(13))
                .on_press(Message::Link("https://portal.nousresearch.com/billing".into())),
        ].spacing(8).align_y(Alignment::Center))
    } else { body };
    scrollable(body.padding(24).width(Fill)).into()
}

#[cfg(test)]
mod tests {
    use super::{AccountScope, Action, DisplayState, State, display_state};
    use crate::interaction_tests::isolated_ui_test;
    use crate::{Mercury, Message, settings};

    fn billing_app(enabled: bool, connected: bool) -> Mercury {
        let (mut app, _) = Mercury::new();
        app.billing.set_enabled(enabled);
        app.portal_connected = connected;
        app
    }

    /// Acceptance 1: a fixture balance, an empty readout and a failed readout are three distinct
    /// states, and a delayed reply from a previous account scope is ignored.
    #[test]
    fn an_enabled_plugin_distinguishes_balance_ineligible_and_unavailable() {
        isolated_ui_test(|| {
            let mut app = billing_app(true, true);
            assert_eq!(display_state(&app), DisplayState::Idle);
            let scope: AccountScope = None;
            let balance = vec![("Plan".to_string(), "Free".to_string()), ("Balance".to_string(), "$4.20".to_string())];
            let id = app.billing.request;
            let _ = super::update(&mut app, Action::Loaded(id, scope.clone(), Ok(balance.clone())));
            assert_eq!(display_state(&app), DisplayState::Balance(balance));
            let _ = super::update(&mut app, Action::Loaded(id, scope.clone(), Ok(Vec::new())));
            assert_eq!(display_state(&app), DisplayState::Ineligible);
            let _ = super::update(&mut app, Action::Loaded(id, scope, Err("portal unavailable".to_string())));
            assert_eq!(display_state(&app), DisplayState::Unavailable("portal unavailable".to_string()));
        });
    }

    #[test]
    fn a_late_reply_for_a_previous_account_is_ignored() {
        isolated_ui_test(|| {
            let mut app = billing_app(true, true);
            app.billing.set_account(Some("alpha@portal".to_string()));
            let stale_id = app.billing.request;
            app.billing.loading = true; // the request for alpha is still in flight
            app.billing.set_account(Some("beta@portal".to_string()));
            assert!(!app.billing.loading && app.billing.rows.is_none(), "the new scope starts clean");
            let _ = super::update(&mut app, Action::Loaded(stale_id, Some("alpha@portal".to_string()), Ok(vec![("Plan".into(), "Pro".into())])));
            assert!(app.billing.rows.is_none(), "alpha's reply must not overwrite beta's empty state");
            let current = app.billing.request;
            let _ = super::update(&mut app, Action::Loaded(current, Some("beta@portal".to_string()), Ok(vec![("Plan".into(), "Free".into())])));
            assert_eq!(display_state(&app), DisplayState::Balance(vec![("Plan".to_string(), "Free".to_string())]));
        });
    }

    /// Acceptance 2+3: disabled means no request, no entry point, no promotion — and the panel
    /// still offers nothing but refresh and an external link when enabled.
    #[test]
    fn a_disabled_plugin_makes_no_request_and_shows_nothing() {
        isolated_ui_test(|| {
            let mut app = billing_app(false, true);
            let _ = super::update(&mut app, Action::Refresh);
            assert!(!app.billing.loading && app.billing.rows.is_none(), "disabled: no portal request");
            assert_eq!(display_state(&app), DisplayState::Disabled);
            // Disabling mid-readout drops it, and its late reply cannot resurrect it.
            app.billing.set_enabled(true);
            app.billing.loading = true;
            let id = app.billing.request;
            app.billing.set_enabled(false);
            let _ = super::update(&mut app, Action::Loaded(id, None, Ok(vec![("Plan".into(), "Pro".into())])));
            assert!(app.billing.rows.is_none(), "a reply for the disabled plugin is dropped");
        });
    }

    #[test]
    fn the_billing_entry_point_is_only_reachable_when_enabled() {
        isolated_ui_test(|| {
            let mut app = billing_app(false, true);
            let _ = app.update(Message::SettingsView(settings::View::Billing));
            assert_ne!(app.settings_view, settings::View::Billing, "disabled: navigation is ignored");
            app.billing.set_enabled(true);
            let _ = app.update(Message::SettingsView(settings::View::Billing));
            assert_eq!(app.settings_view, settings::View::Billing);
        });
    }

    #[test]
    fn the_promotion_square_only_shows_with_the_plugin() {
        isolated_ui_test(|| {
            let mut app = billing_app(false, false);
            let status = app.free_tier.status.clone().unwrap();
            app.free_tier.status = Some(mercury_engine::free_tier::Status { has_guest: true, available: true, ..status });
            assert!(app.free_tier.sign_in_open(), "the free tier still wants the sign-in");
            assert!(!app.promotion_open(), "disabled: the rail promotion stays hidden");
            app.billing.set_enabled(true);
            assert!(app.promotion_open());
        });
    }

    #[test]
    fn the_state_clears_without_touching_enablement() {
        let mut state = State::default();
        state.set_enabled(true);
        state.rows = Some(Ok(Vec::new()));
        state.clear();
        assert!(state.enabled && state.rows.is_none());
    }
}
