//! Tab and Shift+Tab between the controls of a settings page: its text fields, and the buttons made
//! with `button`. Plain iced buttons take no keyboard focus, so they are not part of the order.
use iced::{
    Rectangle, Task, Vector,
    advanced::widget::{
        Id, Operation, operate,
        operation::{self, Focusable, Outcome, Scrollable, scrollable::AbsoluteOffset},
    },
    widget::TextInput,
};

/// The page whose fields Tab walks. The sidebar, the composer and other windows stay outside it.
pub(super) const PAGE: &str = "mercury-settings-page";
/// Space kept between a revealed field and the edge of its scroll area.
const MARGIN: f32 = 24.0;
/// iced offers a field without an input handler for focus like any other, and shows no cursor in it.
/// This name is how both passes below tell it apart.
const READ_ONLY: &str = "mercury-read-only-field";

/// Give `field` its input handler, or take it out of the Tab order while it cannot be edited.
pub(super) fn editable<'a, M: Clone>(field: TextInput<'a, M>, on_input: Option<impl Fn(String) -> M + 'a>) -> TextInput<'a, M> {
    match on_input {
        Some(on_input) => field.on_input(on_input),
        None => field.id(READ_ONLY),
    }
}

fn read_only(id: Option<&Id>) -> bool { id == Some(&Id::new(READ_ONLY)) }

/// Focus the next or previous field of the page and scroll it into view.
pub(super) fn step<T: Send + 'static>(forward: bool) -> Task<T> {
    let find = Find { forward, focused: None, fields: Vec::new() };
    operate(operation::scope(Id::new(PAGE), operation::then(find, |target| Move { target, index: 0 })))
}

struct Find {
    forward: bool,
    focused: Option<usize>,
    fields: Vec<Rectangle>,
}

#[derive(Clone, Copy)]
struct Target {
    index: usize,
    bounds: Rectangle,
}

impl Find {
    /// The neighbour of the focused field, wrapping at both ends. With nothing focused, Tab starts
    /// at the first field and Shift+Tab at the last.
    fn target(&self) -> Option<Target> {
        let last = self.fields.len().checked_sub(1)?;
        let index = match (self.focused, self.forward) {
            (Some(index), true) if index < last => index + 1,
            (Some(index), false) if index > 0 => index - 1,
            (_, true) => 0,
            (_, false) => last,
        };
        Some(Target { index, bounds: self.fields[index] })
    }
}

impl Operation<Target> for Find {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<Target>)) { operate(self); }

    fn focusable(&mut self, id: Option<&Id>, bounds: Rectangle, state: &mut dyn Focusable) {
        if read_only(id) { return; }
        if state.is_focused() { self.focused = Some(self.fields.len()); }
        self.fields.push(bounds);
    }

    fn finish(&self) -> Outcome<Target> { self.target().map_or(Outcome::None, Outcome::Some) }
}

struct Move {
    target: Target,
    index: usize,
}

impl<T> Operation<T> for Move {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<T>)) { operate(self); }

    fn focusable(&mut self, id: Option<&Id>, _: Rectangle, state: &mut dyn Focusable) {
        // Focused before it became read-only, so it still gives the focus up.
        if read_only(id) { state.unfocus(); return; }
        if self.index == self.target.index { state.focus(); } else { state.unfocus(); }
        self.index += 1;
    }

    fn scrollable(&mut self, _: Option<&Id>, bounds: Rectangle, content: Rectangle, offset: Vector, state: &mut dyn Scrollable) {
        if content.contains(self.target.bounds.center()) && let Some(y) = reveal(self.target.bounds, bounds, offset.y) {
            state.scroll_to(AbsoluteOffset { x: None, y: Some(y) });
        }
    }
}

/// The scroll offset that brings `field` inside `view`, or `None` when it already shows whole.
fn reveal(field: Rectangle, view: Rectangle, offset: f32) -> Option<f32> {
    let top = field.y - view.y;
    let bottom = top + field.height - view.height;
    if top < offset {
        Some((top - MARGIN).max(0.0))
    } else if bottom > offset {
        Some(bottom + MARGIN)
    } else {
        None
    }
}

/// A button that Tab can reach. iced's own button takes no keyboard focus, so this one adds it: a ring
/// while focused, and a press with Enter or Space.
pub(super) mod button {
    use super::READ_ONLY;
    use iced::{
        Color, Element, Event, Length, Rectangle, Renderer, Size, Theme,
        advanced::{
            Clipboard, Layout, Renderer as _, Shell, Widget, layout, mouse, renderer,
            widget::{Id, Operation, Tree, operation::Focusable, tree},
        },
        border, touch,
        keyboard::{self, Key, key::Named},
        widget::button,
    };

    /// Tells a screen reader that the next focusable is a button, and its name.
    pub(crate) struct Label(pub(crate) String);

    pub(crate) struct Pressable<'a, M> {
        label: &'a str,
        message: Option<M>,
        face: Element<'a, M>,
    }

    /// A button for `message`, disabled without one.
    pub(crate) fn pressable<'a, M: Clone + 'a>(label: &'a str, message: Option<M>) -> Pressable<'a, M> {
        styled(label, message, button::primary)
    }

    pub(crate) fn styled<'a, M: Clone + 'a>(label: &'a str, message: Option<M>, style: fn(&Theme, button::Status) -> button::Style) -> Pressable<'a, M> {
        Pressable { label, face: button(label).style(style).on_press_maybe(message.clone()).into(), message }
    }

    #[derive(Default)]
    struct State {
        focused: bool,
        /// The key held down. The press counts on release, so a repeating Enter cannot reach what the
        /// button opens.
        held: Option<Named>,
    }

    impl Focusable for State {
        fn is_focused(&self) -> bool { self.focused }
        fn focus(&mut self) { self.focused = true; }
        fn unfocus(&mut self) { *self = Self::default(); }
    }

    fn press_key(key: &Key) -> Option<Named> {
        match key {
            Key::Named(named @ (Named::Enter | Named::Space)) => Some(*named),
            _ => None,
        }
    }

    impl<M: Clone> Widget<M, Theme, Renderer> for Pressable<'_, M> {
        fn tag(&self) -> tree::Tag { tree::Tag::of::<State>() }
        fn state(&self) -> tree::State { tree::State::new(State::default()) }
        fn children(&self) -> Vec<Tree> { vec![Tree::new(&self.face)] }
        fn size(&self) -> Size<Length> { self.face.as_widget().size() }
        fn layout(&mut self, tree: &mut Tree, renderer: &Renderer, limits: &layout::Limits) -> layout::Node {
            self.face.as_widget_mut().layout(&mut tree.children[0], renderer, limits)
        }
        fn operate(&mut self, tree: &mut Tree, layout: Layout<'_>, renderer: &Renderer, operation: &mut dyn Operation) {
            let disabled = self.message.is_none().then(|| Id::new(READ_ONLY));
            operation.custom(None, layout.bounds(), &mut Label(self.label.to_owned()));
            operation.focusable(disabled.as_ref(), layout.bounds(), tree.state.downcast_mut::<State>());
            self.face.as_widget_mut().operate(&mut tree.children[0], layout, renderer, operation);
        }
        fn update(&mut self, tree: &mut Tree, event: &Event, layout: Layout<'_>, cursor: mouse::Cursor, renderer: &Renderer,
            clipboard: &mut dyn Clipboard, shell: &mut Shell<'_, M>, viewport: &Rectangle) {
            let state = tree.state.downcast_mut::<State>();
            match event {
                Event::Mouse(mouse::Event::ButtonPressed(_)) | Event::Touch(touch::Event::FingerPressed { .. }) => {
                    state.unfocus();
                    shell.request_redraw();
                }
                Event::Window(iced::window::Event::Unfocused) => state.held = None,
                Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, repeat, .. })
                    if state.focused && modifiers.is_empty() && let Some(key) = press_key(key) =>
                {
                    shell.capture_event();
                    if !repeat { state.held = Some(key); }
                    return;
                }
                Event::Keyboard(keyboard::Event::KeyReleased { key, .. }) if state.held.is_some() && state.held == press_key(key) => {
                    state.held = None;
                    shell.capture_event();
                    if let Some(message) = &self.message { shell.publish(message.clone()); }
                    return;
                }
                _ => {}
            }
            self.face.as_widget_mut().update(&mut tree.children[0], event, layout, cursor, renderer, clipboard, shell, viewport);
        }
        fn mouse_interaction(&self, tree: &Tree, layout: Layout<'_>, cursor: mouse::Cursor, viewport: &Rectangle, renderer: &Renderer) -> mouse::Interaction {
            self.face.as_widget().mouse_interaction(&tree.children[0], layout, cursor, viewport, renderer)
        }
        fn draw(&self, tree: &Tree, renderer: &mut Renderer, theme: &Theme, style: &renderer::Style, layout: Layout<'_>, cursor: mouse::Cursor, viewport: &Rectangle) {
            self.face.as_widget().draw(&tree.children[0], renderer, theme, style, layout, cursor, viewport);
            if tree.state.downcast_ref::<State>().focused {
                let ring = border::rounded(4).width(2).color(theme.palette().text);
                renderer.fill_quad(renderer::Quad { bounds: layout.bounds().expand(2), border: ring, ..Default::default() }, Color::TRANSPARENT);
            }
        }
    }

    impl<'a, M: Clone + 'a> From<Pressable<'a, M>> for Element<'a, M> {
        fn from(button: Pressable<'a, M>) -> Self { Element::new(button) }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use iced::{Point, advanced::{clipboard, renderer::Headless, widget::operation::{Outcome, focusable}}, futures::executor::block_on,
            keyboard::{Location, Modifiers, key::{Code, Physical}}, widget::column};
        use iced_runtime::{UserInterface, user_interface::Cache};

        fn down(key: Named, modifiers: Modifiers, repeat: bool) -> Event {
            let key = Key::Named(key);
            Event::Keyboard(keyboard::Event::KeyPressed { key: key.clone(), modified_key: key, physical_key: Physical::Code(Code::Enter),
                location: Location::Standard, modifiers, text: None, repeat })
        }
        fn up(key: Named) -> Event {
            let key = Key::Named(key);
            Event::Keyboard(keyboard::Event::KeyReleased { key: key.clone(), modified_key: key, physical_key: Physical::Code(Code::Enter),
                location: Location::Standard, modifiers: Modifiers::empty() })
        }

        #[test]
        fn a_focused_button_is_pressed_by_enter_or_space_and_only_once() {
            let mut renderer = block_on(iced::Renderer::new(iced::Font::DEFAULT, 14.into(), Some("tiny-skia"))).unwrap();
            let view: Element<'_, u8> = column![pressable("One", Some(1)), pressable("Off", None), styled("Two", Some(2), button::text)].into();
            let mut ui = UserInterface::build(view, Size::new(300.0, 200.0), Cache::new(), &mut renderer);
            let focus = |ui: &mut UserInterface<'_, u8, Theme, Renderer>, renderer: &Renderer, count: usize| {
                ui.operate(renderer, &mut focusable::unfocus::<()>());
                for _ in 0..count {
                    let mut operation: Box<dyn Operation> = Box::new(focusable::focus_next::<()>());
                    loop {
                        ui.operate(renderer, operation.as_mut());
                        match operation.finish() { Outcome::Chain(next) => operation = next, _ => break }
                    }
                }
            };
            let mut send = |ui: &mut UserInterface<'_, u8, Theme, Renderer>, renderer: &mut Renderer, events: &[Event]| {
                let mut messages = vec![];
                let (_, statuses) = ui.update(events, mouse::Cursor::Available(Point::new(290.0, 190.0)), renderer, &mut clipboard::Null, &mut messages);
                (messages, statuses.iter().filter(|status| **status == iced::event::Status::Captured).count())
            };
            let plain = Modifiers::empty();
            let enter = [down(Named::Enter, plain, false), up(Named::Enter)];
            assert_eq!(send(&mut ui, &mut renderer, &enter), (vec![], 0), "nothing is focused");

            focus(&mut ui, &renderer, 1);
            assert_eq!(send(&mut ui, &mut renderer, &enter), (vec![1], 2));
            assert_eq!(send(&mut ui, &mut renderer, &[down(Named::Space, plain, false), down(Named::Space, plain, true), up(Named::Space)]), (vec![1], 3));
            assert_eq!(send(&mut ui, &mut renderer, &[down(Named::Enter, plain, true), up(Named::Enter)]).0, Vec::<u8>::new(), "held before it had focus");
            assert_eq!(send(&mut ui, &mut renderer, &[down(Named::Enter, Modifiers::CTRL, false), up(Named::Enter)]), (vec![], 0));
            assert_eq!(send(&mut ui, &mut renderer, &[down(Named::Escape, plain, false), up(Named::Escape)]), (vec![], 0));
            assert_eq!(send(&mut ui, &mut renderer, &[down(Named::Enter, plain, false), up(Named::Space)]).0, Vec::<u8>::new());
            let left = Event::Window(iced::window::Event::Unfocused);
            assert_eq!(send(&mut ui, &mut renderer, &[down(Named::Enter, plain, false), left, up(Named::Enter)]).0, Vec::<u8>::new());

            // A disabled button keeps a focus it already had, and does nothing.
            focus(&mut ui, &renderer, 2);
            assert_eq!(send(&mut ui, &mut renderer, &enter).0, Vec::<u8>::new());
            focus(&mut ui, &renderer, 3);
            assert_eq!(send(&mut ui, &mut renderer, &enter).0, [2]);
            let click = Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left));
            assert_eq!(send(&mut ui, &mut renderer, &[click, enter[0].clone(), enter[1].clone()]).0, Vec::<u8>::new(), "a click elsewhere takes the focus");
        }

        #[test]
        fn the_pointer_shows_which_buttons_can_be_clicked() {
            let over = |message: Option<u8>| {
                let mut renderer = block_on(iced::Renderer::new(iced::Font::DEFAULT, 14.into(), Some("tiny-skia"))).unwrap();
                let view: Element<'_, u8> = pressable("One", message).into();
                let mut ui = UserInterface::build(view, Size::new(300.0, 200.0), Cache::new(), &mut renderer);
                let cursor = mouse::Cursor::Available(Point::new(10.0, 10.0));
                let event = Event::Mouse(mouse::Event::CursorMoved { position: Point::new(10.0, 10.0) });
                match ui.update(&[event], cursor, &mut renderer, &mut clipboard::Null, &mut vec![]).0 {
                    iced_runtime::user_interface::State::Updated { mouse_interaction, .. } => mouse_interaction,
                    _ => panic!("the view did not change"),
                }
            };
            assert_eq!(over(Some(1)), mouse::Interaction::Pointer);
            assert_ne!(over(None), mouse::Interaction::Pointer);
        }

        #[test]
        fn only_a_focused_button_draws_a_ring() {
            let shot = |focused: bool| {
                let mut renderer = block_on(iced::Renderer::new(iced::Font::DEFAULT, 14.into(), Some("tiny-skia"))).unwrap();
                let view: Element<'_, u8> = iced::widget::container(pressable("One", Some(1))).padding(10).into();
                let size = Size::new(100.0, 60.0);
                let mut ui = UserInterface::build(view, size, Cache::new(), &mut renderer);
                if focused { ui.operate(&renderer, &mut FocusAll); }
                let theme = Theme::Light;
                ui.draw(&mut renderer, &theme, &renderer::Style { text_color: Color::BLACK }, mouse::Cursor::Unavailable);
                renderer.screenshot(Size::new(100, 60), 1.0, Color::WHITE)
            };
            struct FocusAll;
            impl Operation for FocusAll {
                fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) { operate(self); }
                fn focusable(&mut self, _: Option<&Id>, _: Rectangle, state: &mut dyn Focusable) { state.focus(); }
            }
            assert_eq!(shot(false), shot(false));
            assert_ne!(shot(true), shot(false));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reveal_scrolls_only_as_far_as_a_hidden_field_needs() {
        let view = Rectangle { x: 0.0, y: 100.0, width: 400.0, height: 200.0 };
        let field = |y: f32| Rectangle { x: 0.0, y, width: 400.0, height: 30.0 };
        for (y, offset, expected) in [
            (100.0, 0.0, None),
            (270.0, 0.0, None),
            (271.0, 0.0, Some(25.0)),
            (400.0, 0.0, Some(154.0)),
            (400.0, 154.0, None),
            (199.0, 100.0, Some(75.0)),
            (200.0, 100.0, None),
            (110.0, 100.0, Some(0.0)),
        ] {
            assert_eq!(reveal(field(y), view, offset), expected, "field at {y}, scrolled {offset}");
        }
    }
}
