//! HUD mode (the redesign's title-bar "comment-discussion" tool, ⌘⇧H): the
//! chrome-free floating chat band. As in Electron (spawnHudWindow), it is its
//! own frameless, always-on-top window pinned top-centre, and the app window
//! hides while it is up; leaving closes the band and brings the app back.
//! Like Electron's band, it fades out when idle (no typing, no running turn, the
//! cursor elsewhere) and then lets clicks fall through to the apps beneath;
//! bringing the cursor back over it, or a reply arriving, brings it back.
mod native;
pub(super) use native::FADES;
#[cfg(all(feature = "ui-test", target_os = "macos"))]
pub(super) use native::synthesize;
use iced::{Point, Size, Task, window};
use std::time::{Duration, Instant};

pub(super) const WIDTH: f32 = 680.0;
pub(super) const HEIGHT: f32 = 440.0;
/// How long the band holds after the last activity before it fades.
const HOLD: Duration = Duration::from_secs(5);
/// The faded band's opacity: still findable, never in the way.
const FADED: f32 = 0.12;
const STEP: f32 = 0.14;

#[derive(Debug, Clone)]
pub(super) enum Action {
    Toggle,
    Opened(window::Id),
    Drag,
    Presence(window::Id, Presence),
    Tick(window::Id),
    Cursor(window::Id, Option<bool>),
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Presence {
    Focus(bool),
    Hover(bool),
}

#[derive(Debug, PartialEq, Eq)]
enum Wake {
    Dormant,
    Deadline(Instant),
    Fade,
}

fn presence(
    event: iced::Event,
    _: iced::event::Status,
    id: window::Id,
) -> Option<(window::Id, Presence)> {
    use iced::{Event, mouse};
    let state = match event {
        Event::Window(window::Event::Focused) => Presence::Focus(true),
        Event::Window(window::Event::Unfocused) => Presence::Focus(false),
        Event::Mouse(mouse::Event::CursorEntered) => Presence::Hover(true),
        Event::Mouse(mouse::Event::CursorLeft) => Presence::Hover(false),
        _ => return None,
    };
    Some((id, state))
}

#[derive(Default)]
pub(super) struct State {
    pub on: bool,
    pub window: Option<window::Id>,
    active: Option<Instant>,
    alpha: f32,
    passthrough: bool,
    focused: bool,
    hovered: bool,
}

fn top_centre(window: Size, monitor: Size) -> Point {
    Point::new(((monitor.width - window.width) / 2.0).max(0.0), 48.0)
}

impl State {
    /// Typing, sending or a streamed reply keeps the band up.
    pub fn touch(&mut self) {
        self.active = Some(Instant::now());
    }
    fn wake(&self, busy: bool, now: Instant) -> Wake {
        // Click-through windows cannot receive enter events. Keep the native
        // cursor check only during a fade or until we regain interaction.
        if self.alpha < 1.0 {
            return Wake::Fade;
        }
        if busy || self.focused || self.hovered {
            return Wake::Dormant;
        }
        match self.active.map(|at| at + HOLD) {
            Some(until) if until > now => Wake::Deadline(until),
            _ => Wake::Fade,
        }
    }

    pub fn subscription(&self, busy: bool) -> iced::Subscription<Action> {
        use iced::Subscription;
        let Some(id) = self.window.filter(|_| self.on && native::FADES) else {
            return Subscription::none();
        };
        let events =
            iced::event::listen_with(presence)
                .with(id)
                .filter_map(|(hud, (window, event))| {
                    (hud == window).then_some(Action::Presence(window, event))
                });
        let timer = match self.wake(busy, Instant::now()) {
            Wake::Dormant => Subscription::none(),
            Wake::Deadline(until) => Subscription::run_with((id, until), |&(id, until)| {
                iced::futures::stream::once(async move {
                    tokio::time::sleep_until(until.into()).await;
                    Action::Tick(id)
                })
            }),
            Wake::Fade => iced::time::every(Duration::from_millis(90))
                .with(id)
                .map(|(id, _)| Action::Tick(id)),
        };
        Subscription::batch([events, timer])
    }

    fn display<M: Send + 'static>(&mut self, id: window::Id, busy: bool) -> Task<M> {
        let engaged = busy
            || self.focused
            || self.hovered
            || self.active.is_some_and(|at| at.elapsed() < HOLD);
        let (alpha, pass) = step(self.alpha, engaged);
        let mut tasks = vec![];
        if alpha != self.alpha {
            self.alpha = alpha;
            tasks.push(window::run(id, move |w| native::alpha(w, alpha)).discard());
        }
        if pass != self.passthrough {
            self.passthrough = pass;
            tasks.push(if pass {
                window::enable_mouse_passthrough(id)
            } else {
                window::disable_mouse_passthrough(id)
            });
        }
        Task::batch(tasks)
    }

    pub fn update<M: Send + 'static>(
        &mut self,
        main: Option<window::Id>,
        busy: bool,
        action: Action,
        wrap: fn(Action) -> M,
    ) -> Task<M> {
        match action {
            Action::Toggle if self.on => {
                self.on = false;
                let mut tasks = vec![];
                if let Some(hud) = self.window.take() {
                    tasks.push(window::close(hud));
                }
                if let Some(main) = main {
                    tasks.push(window::set_mode(main, window::Mode::Windowed));
                    tasks.push(window::gain_focus(main));
                }
                Task::batch(tasks)
            }
            Action::Toggle => {
                self.on = true;
                let (_, open) = window::open(window::Settings {
                    size: Size::new(WIDTH, HEIGHT),
                    min_size: Some(Size::new(380.0, 160.0)),
                    position: window::Position::SpecificWith(top_centre),
                    level: window::Level::AlwaysOnTop,
                    decorations: false,
                    resizable: true,
                    exit_on_close_request: false,
                    transparent: true,
                    ..Default::default()
                });
                let mut tasks = vec![open.map(move |id| wrap(Action::Opened(id)))];
                if let Some(main) = main {
                    tasks.push(window::set_mode(main, window::Mode::Hidden));
                }
                Task::batch(tasks)
            }
            Action::Opened(id) => {
                self.window = Some(id);
                self.focused = false;
                self.hovered = false;
                self.alpha = 1.0;
                self.passthrough = false;
                self.touch();
                Task::batch([
                    window::run(id, native::frost).discard(),
                    window::gain_focus(id),
                    iced::widget::operation::focus(super::COMPOSER_ID),
                ])
            }
            Action::Drag => {
                self.touch();
                self.window.map_or_else(Task::none, window::drag)
            }
            Action::Presence(id, event) if self.window == Some(id) => {
                match event {
                    Presence::Focus(focused) => self.focused = focused,
                    Presence::Hover(hovered) => self.hovered = hovered,
                }
                self.touch();
                self.display(id, busy)
            }
            Action::Tick(id) if self.window == Some(id) => {
                window::run(id, native::cursor_inside)
                    .map(move |inside| wrap(Action::Cursor(id, inside)))
            }
            Action::Cursor(id, inside) if self.window == Some(id) => {
                if inside == Some(true) {
                    self.touch();
                }
                self.display(id, busy)
            }
            Action::Presence(..) | Action::Tick(_) | Action::Cursor(..) => Task::none(),
        }
    }
}

/// One tick of the band: coming back is immediate, going away is a short fade, and only a
/// fully faded band lets clicks through. Returns (opacity, passes clicks through).
fn step(alpha: f32, engaged: bool) -> (f32, bool) {
    if engaged {
        return (1.0, false);
    }
    let alpha = (alpha - STEP).max(FADED);
    (alpha, alpha <= FADED)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn an_engaged_hud_uses_events_and_only_a_fading_hud_polls() {
        let id = window::Id::unique();
        let mut state = State {
            on: true,
            window: Some(id),
            alpha: 1.0,
            ..Default::default()
        };
        let _ = state.update(
            None,
            false,
            Action::Presence(id, Presence::Focus(true)),
            |a| a,
        );
        assert_eq!(state.wake(false, Instant::now()), Wake::Dormant);
        let _ = state.update(
            None,
            false,
            Action::Presence(id, Presence::Hover(true)),
            |a| a,
        );
        let _ = state.update(
            None,
            false,
            Action::Presence(id, Presence::Focus(false)),
            |a| a,
        );
        assert_eq!(state.wake(false, Instant::now()), Wake::Dormant);
        let _ = state.update(
            None,
            false,
            Action::Presence(id, Presence::Hover(false)),
            |a| a,
        );
        let left = state.active.unwrap();
        assert_eq!(state.wake(false, left), Wake::Deadline(left + HOLD));
        assert_eq!(state.wake(true, left + HOLD), Wake::Dormant);
        assert_eq!(state.wake(false, left + HOLD), Wake::Fade);
        state.alpha = FADED;
        state.passthrough = true;
        let _ = state.update(
            None,
            false,
            Action::Cursor(window::Id::unique(), Some(true)),
            |a| a,
        );
        assert_eq!(state.alpha, FADED, "an old window cannot wake this band");
        let _ = state.update(None, false, Action::Cursor(id, Some(true)), |a| a);
        assert_eq!(state.alpha, 1.0);
        assert!(!state.passthrough);
    }

    #[test]
    fn the_band_fades_then_passes_clicks_and_comes_straight_back() {
        let (mut alpha, mut pass) = (1.0, false);
        let mut ticks = 0;
        while !pass {
            (alpha, pass) = step(alpha, false);
            ticks += 1;
            assert!(ticks < 20);
            assert!(alpha >= FADED);
        }
        assert!(ticks > 3, "a fade, not a jump");
        assert_eq!(alpha, FADED);
        assert_eq!(
            step(alpha, true),
            (1.0, false),
            "the cursor or a reply brings it back at once"
        );
        assert!(
            !step(1.0, false).1,
            "a band still visible never passes clicks through"
        );
    }
}
