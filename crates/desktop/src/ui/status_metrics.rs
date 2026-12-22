use super::*;

impl Mercury {
    pub(super) fn status_metrics(&self, p: Palette) -> widget::Row<'_, Message> {
        let sb = &self.statusbar;
        // Right: live turn metrics, resources, approval mode, terminal, version.
        let mut right = row![].spacing(2).height(20).align_y(Alignment::Center);
        let sandbox = mercury_policy::sandbox_status();
        if sandbox.state != "off" {
            let label = if sandbox.state == "blocked" {
                crate::tr_format!("Sandbox blocked", "沙盒已阻止", "沙箱已阻止")
            } else {
                crate::tr_format!("Sandbox required", "需要沙盒", "需要沙箱")
            };
            right = right.push(bar_item(
                "shield",
                label,
                sandbox.backend,
                Message::Statusbar(statusbar::Action::Close),
                false,
                p,
            ));
        }
        if sb.shows("running-timer")
            && let Some(started) = sb.turn_started
        {
            right = right.push(bar_item(
                "loading",
                crate::tr_format!(
                    "Running {}",
                    "运行中 {}",
                    "執行中 {}",
                    statusbar::duration(started)
                ),
                tr("Turn running"),
                Message::Statusbar(statusbar::Action::Close),
                false,
                p,
            ));
        }
        if sb.shows("context-usage") {
            let used = self
                .context_parts()
                .iter()
                .map(|(_, tokens)| tokens)
                .sum::<u64>();
            let label = match self.context_window() {
                Some(window) => format!(
                    "{} / {} · {}%",
                    statusbar::tokens(used),
                    statusbar::tokens(window),
                    (used * 100 / window).min(100)
                ),
                _ if used > 0 => statusbar::tokens(used),
                _ => "—".into(),
            };
            right = right.push(bar_item(
                "layout",
                label,
                tr("Context usage"),
                Message::Statusbar(statusbar::Action::Context),
                sb.menu == Some(statusbar::Menu::Context),
                p,
            ));
        }
        if sb.shows("cache-hit-rate") {
            let cache = sb.cache;
            right = right.push(bar_item(
                "layers",
                cache.label(),
                cache.tooltip(),
                Message::Statusbar(statusbar::Action::Close),
                false,
                p,
            ));
        }
        if sb.shows("tokens-per-second") {
            let label = sb.tokens_per_second.map_or("—".into(), |tps| {
                crate::tr_format!("{tps:.0} tok/s", "{tps:.0} 词元/秒", "{tps:.0} 詞元/秒")
            });
            right = right.push(bar_item(
                "zap",
                label,
                tr("Output speed of the latest reply (estimated)"),
                Message::Statusbar(statusbar::Action::Close),
                false,
                p,
            ));
        }
        if sb.shows("session-timer")
            && let Some(opened) = sb.opened
        {
            right = right.push(bar_item(
                "watch",
                crate::tr_format!(
                    "Focused {}",
                    "已专注 {}",
                    "已專注 {}",
                    statusbar::duration(opened)
                ),
                tr("Time since this window opened"),
                Message::Statusbar(statusbar::Action::Close),
                false,
                p,
            ));
        }
        if sb.shows("system-resources") {
            let label = sb.memory.map_or("RAM —".into(), |(used, total)| {
                format!(
                    "RAM {}/{}",
                    statusbar::gigabytes(used),
                    statusbar::gigabytes(total)
                )
            });
            right = right.push(bar_item(
                "pulse",
                label,
                tr("System resources"),
                Message::Statusbar(statusbar::Action::Resources),
                sb.menu == Some(statusbar::Menu::Resources),
                p,
            ));
        }
        if sb.shows("approval-mode") {
            let label = self.approval_label();
            right = right.push(bar_item(
                "zap",
                label.into(),
                tr("Approval mode"),
                Message::Statusbar(statusbar::Action::Approval),
                self.approval_highlighted(),
                p,
            ));
        }
        if sb.shows("terminal") && self.screen == Screen::Chat {
            right = right.push(bar_item(
                "terminal",
                String::new(),
                tr("Show terminal"),
                Message::Navigate(Screen::Terminal),
                false,
                p,
            ));
        }
        if let Some((label, title)) = statusbar::build_label() {
            right = right.push(bar_item(
                "hash",
                label,
                &title,
                Message::Navigate(Screen::About),
                false,
                p,
            ));
        }
        right
    }
}
