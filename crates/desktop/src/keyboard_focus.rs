//! Tab order follows the rendered dialog, including fields without widget IDs.
//! The second pass clears any focus behind the active surface.
use crate::{Mercury, Message, Screen, onboarding};
use iced::{
    Rectangle, Task,
    advanced::widget::{
        Id, Operation, operate,
        operation::{Outcome, focusable::Focusable},
    },
    event::Status,
    keyboard::{Event, Key, Modifiers, key::Named},
};

pub(super) const COMMANDS: &str = "command-palette-fields";
pub(super) const MODELS: &str = "model-picker-fields";
pub(super) const SETTINGS: &str = "settings-fields";
pub(super) const VAULT: &str = "vault-editor-fields";
pub(super) const CARD: &str = "dialog-fields";

fn surface(app: &Mercury) -> Option<&'static str> {
    if onboarding::dialog_open(app)
        || (app.screen == Screen::Artifacts && app.artifacts.portal_lightbox().is_some())
    {
        return None;
    }
    if app.models.picker {
        return Some(MODELS);
    }
    if app.commands.is_open() {
        return Some(COMMANDS);
    }
    if app.onboarding.open {
        return None;
    }
    if app.vault.has_dialog() {
        return Some(VAULT);
    }
    match app.screen {
        Screen::Provider | Screen::Import => Some(SETTINGS),
        Screen::CommandCenter | Screen::Agents | Screen::Cron | Screen::Workspaces => Some(CARD),
        _ => None,
    }
}

pub(super) fn tab(app: &Mercury, event: &Event, status: Status) -> Option<Task<Message>> {
    let Event::KeyPressed {
        key: Key::Named(Named::Tab),
        modifiers,
        ..
    } = event
    else {
        return None;
    };
    if status == Status::Captured || !(*modifiers - Modifiers::SHIFT).is_empty() {
        return None;
    }
    Some(operate(FindFields::new(surface(app)?, modifiers.shift())))
}

struct FindFields {
    root: Id,
    reverse: bool,
    entering: bool,
    fields: std::ops::Range<usize>,
    count: usize,
    focused: Option<usize>,
}

impl FindFields {
    fn new(root: &'static str, reverse: bool) -> Self {
        Self {
            root: Id::new(root),
            reverse,
            entering: false,
            fields: 0..0,
            count: 0,
            focused: None,
        }
    }

    fn destination(&self) -> Option<usize> {
        let mut fields = self.fields.clone();
        let focused = self.focused.filter(|index| fields.contains(index));
        if self.reverse {
            focused
                .filter(|i| *i > fields.start)
                .map(|i| i - 1)
                .or_else(|| fields.next_back())
        } else {
            focused
                .map(|i| i + 1)
                .filter(|i| *i < fields.end)
                .or_else(|| fields.next())
        }
    }
}

impl Operation<Message> for FindFields {
    fn container(&mut self, id: Option<&Id>, _: Rectangle) {
        self.entering = id == Some(&self.root);
    }

    fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn Operation<Message>)) {
        let entering = std::mem::take(&mut self.entering);
        let first = self.count;
        visit(self);
        if entering {
            self.fields = first..self.count;
        }
    }

    fn focusable(&mut self, _: Option<&Id>, _: Rectangle, field: &mut dyn Focusable) {
        if field.is_focused() {
            self.focused = Some(self.count);
        }
        self.count += 1;
    }

    fn finish(&self) -> Outcome<Message> {
        let Some(target) = self.destination() else {
            return Outcome::None;
        };
        Outcome::Chain(Box::new(FocusField { target, index: 0 }))
    }
}

struct FocusField {
    target: usize,
    index: usize,
}

impl Operation<Message> for FocusField {
    fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn Operation<Message>)) {
        visit(self);
    }

    fn focusable(&mut self, _: Option<&Id>, _: Rectangle, field: &mut dyn Focusable) {
        if self.index == self.target {
            field.focus();
        } else if field.is_focused() {
            field.unfocus();
        }
        self.index += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::{
        Element, Size,
        advanced::{renderer::Headless, widget::operation::focusable},
        futures::StreamExt,
        keyboard::{
            Location,
            key::{NativeCode, Physical},
        },
        widget::{column, container, text_input},
    };
    use iced_runtime::{Action, UserInterface, task::into_stream};

    fn press(key: Named, modifiers: Modifiers) -> Event {
        Event::KeyPressed {
            key: Key::Named(key),
            modified_key: Key::Named(key),
            physical_key: Physical::Unidentified(NativeCode::Unidentified),
            location: Location::Standard,
            modifiers,
            text: None,
            repeat: false,
        }
    }

    fn apply(
        ui: &mut UserInterface<'_, Message, iced::Theme, iced::Renderer>,
        renderer: &iced::Renderer,
        task: Task<Message>,
    ) {
        let mut stream = into_stream(task).expect("a keyboard operation");
        let Some(Action::Widget(mut operation)) = iced::futures::executor::block_on(stream.next())
        else {
            panic!("expected a widget operation")
        };
        loop {
            ui.operate(renderer, operation.as_mut());
            match operation.finish() {
                Outcome::Chain(next) => operation = next,
                _ => break,
            }
        }
    }

    fn renderer() -> iced::Renderer {
        iced::futures::executor::block_on(iced::Renderer::new(
            crate::appearance::UI_FONT,
            14.into(),
            Some("tiny-skia"),
        ))
        .unwrap()
    }

    fn check_focus(
        ui: &mut UserInterface<'_, Message, iced::Theme, iced::Renderer>,
        renderer: &iced::Renderer,
        id: &'static str,
    ) {
        let mut find = focusable::find_focused();
        ui.operate(
            renderer,
            &mut iced::advanced::widget::operation::black_box(&mut find),
        );
        assert!(
            matches!(find.finish(), Outcome::Some(actual) if actual == Id::new(id)),
            "missing focus on {id}"
        );
    }

    #[test]
    fn settings_tab_wraps_in_both_directions_and_skips_the_covered_page() {
        crate::interaction_tests::isolated_ui_test(|| {
            let (mut app, _) = Mercury::new();
            app.screen = Screen::Provider;
            app.onboarding.open = false;
            let mut renderer = renderer();
            let field = |id| {
                text_input("", "")
                    .id(id)
                    .on_input(|_| Message::OpenCommands)
            };
            let page: Element<'_, Message> = column![
                field("behind"),
                container(column![field("first"), field("middle"), field("last")]).id(SETTINGS),
                field("outside")
            ]
            .into();
            let mut ui = UserInterface::build(
                page,
                Size::new(850.0, 640.0),
                Default::default(),
                &mut renderer,
            );
            ui.operate(&renderer, &mut focusable::focus(Id::new("behind")));
            for (back, name) in [
                (false, "first"),
                (true, "last"),
                (true, "middle"),
                (false, "last"),
                (false, "first"),
            ] {
                let modifiers = if back {
                    Modifiers::SHIFT
                } else {
                    Modifiers::empty()
                };
                apply(
                    &mut ui,
                    &renderer,
                    app.dispatch_keyboard(press(Named::Tab, modifiers), Status::Ignored),
                );
                check_focus(&mut ui, &renderer, name);
            }
            assert!(tab(&app, &press(Named::Tab, Modifiers::CTRL), Status::Ignored).is_none());
            assert!(
                tab(
                    &app,
                    &press(Named::Tab, Modifiers::empty()),
                    Status::Captured
                )
                .is_none()
            );
        });
    }

    #[test]
    fn nested_picker_stays_above_commands_and_escape_restores_the_previous_field() {
        crate::interaction_tests::isolated_ui_test(|| {
            let (mut app, _) = Mercury::new();
            app.onboarding.open = false;
            let _ = app.update(Message::OpenCommands);
            let mut renderer = renderer();
            let mut cache = Default::default();
            for (picker, id) in [
                (false, crate::commands::INPUT_ID),
                (true, crate::models::SEARCH_INPUT),
            ] {
                app.models.picker = picker;
                for modifiers in [Modifiers::empty(), Modifiers::SHIFT] {
                    let task = app.dispatch_keyboard(press(Named::Tab, modifiers), Status::Ignored);
                    let mut ui = UserInterface::build(
                        app.view(),
                        Size::new(1220.0, 800.0),
                        cache,
                        &mut renderer,
                    );
                    apply(&mut ui, &renderer, task);
                    check_focus(&mut ui, &renderer, id);
                    cache = ui.into_cache();
                }
            }
            app.models.return_focus = Some(crate::commands::INPUT_ID);
            let task =
                app.dispatch_keyboard(press(Named::Escape, Modifiers::empty()), Status::Ignored);
            assert!(!app.models.picker && app.commands.is_open());
            let mut ui =
                UserInterface::build(app.view(), Size::new(1220.0, 800.0), cache, &mut renderer);
            apply(&mut ui, &renderer, task);
            check_focus(&mut ui, &renderer, crate::commands::INPUT_ID);
        });
    }
}
