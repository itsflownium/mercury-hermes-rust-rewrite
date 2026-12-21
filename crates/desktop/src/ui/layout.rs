use super::*;
use iced::widget::column;

impl Mercury {
    pub(super) fn screen_body(
        &self,
        portal_page: bool,
        portal_list_page: bool,
    ) -> Element<'_, Message> {
        let body: Element<'_, _> = match self.screen {
            Screen::Cron if portal_page => page_stage(self.routine_stage(true)),
            Screen::Agents if portal_page => container(command_center::agents(self))
                .padding(Padding {
                    top: 24.0,
                    right: 28.0,
                    bottom: 16.0,
                    left: 28.0,
                })
                .height(Fill)
                .into(),
            Screen::Tools => self.capabilities(),
            Screen::Messaging | Screen::Webhooks => {
                let tabs = super::super::portal_shell::page_tabs(
                    vec![
                        (
                            tr("Messaging"),
                            None,
                            Some(Message::Navigate(Screen::Messaging)),
                            self.screen == Screen::Messaging,
                        ),
                        (
                            tr("Webhooks"),
                            None,
                            Some(Message::Navigate(Screen::Webhooks)),
                            self.screen == Screen::Webhooks,
                        ),
                    ],
                    self.dark,
                );
                let content = if self.screen == Screen::Messaging {
                    self.messaging.view(self.dark).map(Message::Messaging)
                } else {
                    super::super::webhooks::view(self)
                };
                column![
                    page_title(tr("Connections")),
                    container(tabs).padding(Padding {
                        right: 40.0,
                        bottom: 12.0,
                        left: 40.0,
                        ..Padding::ZERO
                    }),
                    content,
                ]
                .height(Fill)
                .into()
            }
            Screen::Profiles if portal_list_page => {
                page_stage(super::super::profiles::portal_stage(self))
            }
            Screen::Profiles => {
                column![page_title(tr("Agents")), super::super::profiles::view(self)]
                    .height(Fill)
                    .into()
            }
            Screen::Starmap => column![
                page_title(tr("Star map")),
                super::super::starmap::view(self)
            ]
            .height(Fill)
            .into(),
            Screen::PluginPage => self.plugin_page_view(),
            Screen::Pets => column![page_title(tr("Pets")), super::super::pets::view(self)]
                .height(Fill)
                .into(),
            Screen::Artifacts if self.artwork.is_some() => page_stage(
                self.artifacts
                    .portal_stage(self.dark)
                    .map(Message::Artifacts),
            ),
            Screen::Artifacts => self.artifacts(),
            Screen::Bots => bots::view(self),
            _ => self.chat(),
        };
        body
    }
    pub(super) fn layout_overlay<'a>(
        &'a self,
        mut layers: widget::Stack<'a, Message>,
        show_card: bool,
        p: Palette,
    ) -> widget::Stack<'a, Message> {
        if show_card {
            let card = match self.screen {
                Screen::Provider => settings::provider(self),
                Screen::Import => settings::imports(self),
                Screen::CommandCenter => command_center::view(self),
                Screen::Agents => command_center::agents(self),
                Screen::Cron => self.routine_stage(false),
                Screen::Workspaces => self.workspaces(),
                _ => self.about(),
            };
            let scrim = self.reveal.scrim(0.22);
            layers = layers
                .push(
                    container(Space::new().width(Fill).height(Fill)).style(move |_| {
                        container::Style {
                            background: Some(
                                Color {
                                    a: scrim,
                                    ..Color::BLACK
                                }
                                .into(),
                            ),
                            ..Default::default()
                        }
                    }),
                )
                .push(
                    container(self.reveal.surface(card, p.background, 8.0))
                        .id(crate::keyboard_focus::CARD)
                        .width(Fill)
                        .height(Fill)
                        .padding(Padding {
                            top: 32.0 + self.reveal.rise(),
                            right: 46.0,
                            bottom: 46.0 - self.reveal.rise(),
                            left: 46.0,
                        }),
                );
        } else if self.layout_menu {
            let menu = container(
                column![
                    text(tr("Layout")).size(12).font(medium()),
                    menu_action(
                        "layout-sidebar-left",
                        tr("Sessions"),
                        Message::ToggleSidebar,
                        p
                    ),
                    menu_action("files", tr("Files"), Message::Navigate(Screen::Files), p),
                    menu_action(
                        "git-branch",
                        tr("Review"),
                        Message::Navigate(Screen::Git),
                        p
                    ),
                    menu_action(
                        "terminal",
                        tr("Terminal"),
                        Message::Navigate(Screen::Terminal),
                        p
                    ),
                    menu_action("arrow-swap", tr("Flip panes"), Message::FlipPanes, p),
                ]
                .spacing(4),
            )
            .padding(8)
            .width(200)
            .style(move |_| panel(p.background, 6.0, Some(p.border)));
            layers = layers.push(
                container(self.reveal.surface(menu.into(), p.background, 6.0))
                    .width(Fill)
                    .height(Fill)
                    .align_right(Fill)
                    .padding(Padding {
                        top: 34.0 + self.reveal.rise(),
                        right: 14.0,
                        bottom: 0.0,
                        left: 0.0,
                    }),
            );
        }
        layers
    }
}
