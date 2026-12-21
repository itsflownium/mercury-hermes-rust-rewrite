//! Local gateway controls embedded in the settings page.
use super::{icon, palette};
use crate::{Mercury, Message, appearance::text, i18n::tr, local_gateway::Action};
use iced::{
    Alignment, Element, Fill, Font,
    widget::{Space, button, column, container, row},
};

pub(in super::super) fn gateway_controls(app: &Mercury) -> Element<'_, Message> {
    let p = palette(app.dark);
    let gateway = app.local_gateway.status();
    let state = if gateway.busy {
        if gateway.stopping {
            tr("Stopping")
        } else if gateway.info.is_some() {
            tr("Checking")
        } else {
            tr("Starting")
        }
    } else if gateway.info.is_some() {
        tr("Running")
    } else {
        tr("Disconnected")
    };
    let mut content = column![
        row![
            icon("home", 16, p.muted),
            column![
                text(tr("Local")).size(14),
                text(tr("This computer")).size(11).color(p.muted)
            ]
            .spacing(3)
            .width(Fill),
            text(state).size(12).color(if gateway.info.is_some() {
                p.accent
            } else {
                p.muted
            })
        ]
        .spacing(10)
        .align_y(Alignment::Center),
    ]
    .spacing(10)
    .max_width(720);
    let mut controls = row![].spacing(7);
    let managed = gateway.managed;
    if gateway.info.is_some() {
        controls = controls.push(
            button(text(tr("Enroll Google owner")).size(12))
                .on_press_maybe(
                    (!gateway.busy).then_some(Message::LocalGateway(Action::EnrollOwner)),
                )
                .padding([6, 12]),
        );
        controls = controls.push(
            button(text(tr("Stop")).size(12))
                .on_press_maybe(
                    (managed && !gateway.busy).then_some(Message::LocalGateway(Action::Stop)),
                )
                .padding([6, 12])
                .style(button::secondary),
        );
        controls = controls.push(
            button(text(tr("Restart gateway")).size(12))
                .on_press_maybe(
                    (managed && !gateway.busy).then_some(Message::LocalGateway(Action::Restart)),
                )
                .padding([6, 12])
                .style(button::secondary),
        );
        controls = controls.push(
            button(text(tr("Check connection")).size(12))
                .on_press_maybe((!gateway.busy).then_some(Message::LocalGateway(Action::Discover)))
                .padding([6, 12])
                .style(button::secondary),
        );
    } else {
        controls = controls.push(
            button(
                text(if gateway.busy {
                    tr("Connecting...")
                } else {
                    tr("Connect or start")
                })
                .size(12),
            )
            .on_press_maybe((!gateway.busy).then_some(Message::LocalGateway(Action::Start)))
            .padding([6, 12]),
        );
    }
    content = content.push(controls);
    if let Some(notice) = gateway.notice {
        content = content.push(text(notice).size(12).color(p.accent));
    }
    if let Some(error) = gateway.error {
        content = content.push(
            text(error)
                .size(12)
                .color(iced::Color::from_rgb8(207, 34, 46)),
        );
    }
    if let Some(info) = gateway.info {
        content = content
            .push(Space::new().height(12))
            .push(text(tr("Connection details")).size(13))
            .push(detail(tr("Address"), &info.http_url, app.dark))
            .push(detail("WebSocket", &info.websocket_url, app.dark))
            .push(detail(
                tr("Profile"),
                &info.profile_root.to_string_lossy(),
                app.dark,
            ))
            .push(detail(tr("Access"), tr("Only this computer"), app.dark))
            .push(
                row![
                    button(text(tr("Copy WebSocket address")).size(12))
                        .on_press(Message::LocalGateway(Action::CopyAddress))
                        .style(button::text),
                    button(text(tr("Copy authentication token")).size(12))
                        .on_press_maybe(managed.then_some(Message::LocalGateway(Action::CopyToken)))
                        .style(button::text)
                ]
                .spacing(12),
            );
    } else if let Some(library) = &app.library {
        content = content.push(detail(
            tr("Profile"),
            &library.root().to_string_lossy(),
            app.dark,
        ));
    }
    if let Some(details) = gateway.details {
        let formatted =
            serde_json::to_string_pretty(details).unwrap_or_else(|_| details.to_string());
        content = content
            .push(Space::new().height(10))
            .push(text(tr("Local gateway details")).size(13))
            .push(text(formatted).size(11).font(Font::MONOSPACE));
    }
    // Embedded in Settings › Gateways, which owns the page scroll.
    container(content).width(Fill).into()
}
fn detail<'a>(label: &'a str, value: &str, dark: bool) -> Element<'a, Message> {
    let p = palette(dark);
    row![
        text(label).size(12).color(p.muted).width(100),
        text(value.to_owned()).size(12)
    ]
    .spacing(12)
    .into()
}
