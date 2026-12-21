use super::*;

#[test]
fn status_timers_follow_visibility_and_running_state() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = Mercury::new();
        app.statusbar.preferences = statusbar::Preferences::default();
        app.minimized = false;
        app.running = false;
        assert_eq!(app.status_subscriptions().units(), 0);
        app.statusbar.preferences.hidden.remove("running-timer");
        assert_eq!(app.status_subscriptions().units(), 0);
        app.running = true;
        assert_eq!(app.status_subscriptions().units(), 1);
        app.statusbar.preferences.hidden.remove("system-resources");
        app.statusbar.preferences.hidden.remove("session-timer");
        app.running = false;
        assert_eq!(app.status_subscriptions().units(), 2);
        app.minimized = true;
        assert_eq!(app.status_subscriptions().units(), 0);
        app.minimized = false;
        app.hud.on = true;
        assert_eq!(app.status_subscriptions().units(), 0);
        app.hud.on = false;
        app.statusbar.preferences.visible = false;
        assert_eq!(app.status_subscriptions().units(), 0);
    });
}
