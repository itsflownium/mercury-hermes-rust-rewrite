//! The chat warning for a plugin that is off: the install check stopped it, another Python built its packages,
//! neither the host nor an installed agent loaded it, or its check of tool calls cannot run. Its tools and checks are
//! off, so an attended chat is told once in each session. A plugin whose process stops in a turn is off for that turn,
//! and the chat is told each time.
//! legacy: the chat also hears once of an old plugin that is on without some of its parts.

use std::{collections::BTreeSet, path::Path};

/// Why a plugin is off.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Fault {
    CheckFailed,
    OldPackages,
    NotLoaded,
    /// The process ended in this turn. The next message starts the plugin again.
    Stopped,
    /// Its check asked for an SDK part that Mercury does not have. It stays off until the user starts it again.
    GuardOff,
    /// legacy: the plugin is on, and a part of it does not run.
    Partial,
    /// legacy: the same, and it looked for a middleware. A check can be in there.
    Middleware,
}

pub(crate) struct RefusedPlugin {
    id: String,
    title: String,
    fault: Fault,
}

impl RefusedPlugin {
    pub(crate) fn new(plugin: &super::Installed, fault: Fault) -> Self {
        Self { id: plugin.name.clone(), title: plugin.title.clone(), fault }
    }

    /// legacy: what a session was told, before only the id. An id has no space. A plugin that is on can go off later, and
    /// the chat hears of that too.
    fn key(&self) -> String {
        match self.fault {
            Fault::Partial => format!("{} partial", self.id),
            Fault::Middleware => format!("{} middleware", self.id),
            _ => self.id.clone(),
        }
    }
}

/// Whether the install check stops the enabled plugin `id` while no operation changes the installed packages.
/// An install, an update or a removal can replace the files between the record and the check, which then fails
/// for a healthy plugin. So the chat hears only of a failure that a check under the install lock finds too.
pub(super) fn stays_stopped(root: &Path, id: &str) -> bool {
    let Ok(_lock) = super::lock_plugin_startup(root) else { return false };
    super::installed(root).is_ok_and(|entries| entries.iter().any(|plugin| {
        plugin.name == id && plugin.enabled
            && super::provenance_status(root, plugin).state != super::ProvenanceState::Trusted
    }))
}

/// What one session has told its user.
#[derive(Default)]
pub(crate) struct RefusalNotices {
    told: BTreeSet<String>,
    pending: Vec<String>,
    /// Plugins that a reply has carried the warning for, on a chat surface that receives only replies.
    replied: BTreeSet<String>,
    /// The warning for the reply of the last turn, with the plugins that it names.
    reply: Option<(Vec<String>, String)>,
    /// Nobody is chatting in this turn.
    unread: bool,
}

impl RefusalNotices {
    /// Warn about plugins this session has not been told about. `unread` marks a turn nobody is
    /// chatting in (child, scheduled, unattended or hosted): it says nothing. `send` returns whether
    /// the chat took the warning.
    pub(crate) fn warn(&mut self, refused: &[RefusedPlugin], unread: [bool; 4], send: impl FnOnce(&str) -> bool) {
        let unread = unread.contains(&true);
        self.unread = unread;
        let not_in = |seen: &BTreeSet<String>| -> Vec<&RefusedPlugin> {
            refused.iter().filter(|plugin| !unread && !seen.contains(&plugin.key())).collect() // legacy: `key`, here and below
        };
        let ids = |plugins: &[&RefusedPlugin]| -> Vec<String> { plugins.iter().map(|plugin| plugin.key()).collect() };
        let owed = not_in(&self.replied);
        self.reply = warning(&owed).map(|text| (ids(&owed), text));
        let new = not_in(&self.told);
        self.pending = ids(&new);
        if let Some(text) = warning(&new)
            && !send(&text)
        {
            self.pending.clear();
        }
    }

    /// The warning for a plugin that goes off in this turn, unless nobody reads the turn. The reply of the turn carries
    /// it too.
    pub(crate) fn stopped(&mut self, plugin: &RefusedPlugin) -> Option<String> {
        let text = fault_warning(plugin.fault, &[plugin]).filter(|_| !self.unread)?;
        let (named, reply) = self.reply.get_or_insert_default();
        if !reply.is_empty() {
            reply.push(' ');
        }
        reply.push_str(&text);
        // This one is still off in the next turn, which must not tell the same chat again.
        if plugin.fault == Fault::GuardOff {
            named.push(plugin.id.clone());
            self.pending.push(plugin.id.clone());
        }
        Some(text)
    }

    /// Only a completed turn counts: a reply that failed or was stopped may not have arrived.
    pub(crate) fn settle(&mut self, completed: bool) {
        let pending = std::mem::take(&mut self.pending);
        if completed {
            self.told.extend(pending);
        }
    }

    /// The warning for the reply of the last turn, taken once. `sent` says that this reply goes out.
    /// Without that, the next reply carries the warning.
    pub(crate) fn take(&mut self, sent: bool) -> Option<String> {
        let (plugins, text) = self.reply.take()?;
        sent.then(|| {
            self.replied.extend(plugins);
            text
        })
    }
}

/// The longest plugin name that the warning shows, in characters.
const NAME_CHARS: usize = 80;

/// A catalog title is outside text, and a channel carries it to a group: one line, without control
/// or direction characters, and not longer than `NAME_CHARS`.
fn shown_name(plugin: &RefusedPlugin) -> String {
    let plain: String = plugin.title.chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|c| !c.is_control() && !matches!(c,
            '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .collect();
    let line = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut rest = if line.is_empty() { &plugin.id } else { &line }.chars();
    let mut name: String = rest.by_ref().take(NAME_CHARS).collect();
    if rest.next().is_some() {
        name.push_str("...");
    }
    name
}

fn warning(plugins: &[&RefusedPlugin]) -> Option<String> {
    let texts: Vec<String> = [Fault::CheckFailed, Fault::OldPackages, Fault::NotLoaded, Fault::GuardOff, Fault::Middleware, Fault::Partial].into_iter() // legacy: the last two
        .filter_map(|fault| {
            let same: Vec<_> = plugins.iter().copied().filter(|plugin| plugin.fault == fault).collect();
            fault_warning(fault, &same)
        })
        .collect();
    (!texts.is_empty()).then(|| texts.join(" "))
}

fn fault_warning(fault: Fault, plugins: &[&RefusedPlugin]) -> Option<String> {
    let names: Vec<String> = plugins.iter()
        .map(|plugin| format!("\"{}\"", shown_name(plugin)))
        .collect();
    let names = names.join(", ");
    match (plugins.len(), fault) {
        (0, _) => None,
        (1, Fault::CheckFailed) => Some(format!(
            "The plugin {names} is off: it did not pass Mercury's install check. Its tools and its checks are off, \
             and Mercury's own tools run without those checks. The Plugins page shows the reason."
        )),
        (_, Fault::CheckFailed) => Some(format!(
            "These plugins are off: {names}. They did not pass Mercury's install check. Their tools and their \
             checks are off, and Mercury's own tools run without those checks. The Plugins page shows the reasons."
        )),
        (1, Fault::NotLoaded) => Some(format!(
            "The plugin {names} is off: it did not load. Its tools and its checks are off, and Mercury's own \
             tools run without those checks. The Plugins page shows the reason."
        )),
        (_, Fault::NotLoaded) => Some(format!(
            "These plugins are off: {names}. They did not load. Their tools and their checks are off, and \
             Mercury's own tools run without those checks. The Plugins page shows the reasons."
        )),
        (1, Fault::GuardOff) => Some(format!(
            "The plugin {names} is off: its check of tool calls cannot run. Its tools and its checks are off, and \
             Mercury's own tools run without those checks. The Plugins page shows the reason."
        )),
        (_, Fault::GuardOff) => Some(format!(
            "These plugins are off: {names}. Their checks of tool calls cannot run. Their tools and their checks are \
             off, and Mercury's own tools run without those checks. The Plugins page shows the reasons."
        )),
        (1, Fault::OldPackages) => Some(format!(
            "The plugin {names} is off: its Python packages were built for another Python. Its tools and \
             its checks are off, and Mercury's own tools run without those checks. To install it again, \
             remove it on the Plugins page, then install it again."
        )),
        (_, Fault::OldPackages) => Some(format!(
            "These plugins are off: {names}. Their Python packages were built for another Python. Their \
             tools and their checks are off, and Mercury's own tools run without those checks. To install \
             each one again, remove it on the Plugins page, then install it again."
        )),
        (_, Fault::Stopped) => Some(format!(
            "The process of the plugin {names} stopped. The call that it had to check did not run. Its tools and its \
             checks are off for this turn, and Mercury's own tools run without those checks. The plugin starts again \
             with your next message."
        )),
        // legacy: from here to the end of the match
        (1, Fault::Middleware) => Some(format!(
            "The plugin {names} is on, but its middleware does not run, because Mercury runs no plugin middleware. If \
             that middleware checks tool calls, this check does not run either. The Plugins page shows each part that \
             does not work."
        )),
        (_, Fault::Middleware) => Some(format!(
            "These plugins are on, but their middleware does not run, because Mercury runs no plugin middleware: \
             {names}. If that middleware checks tool calls, this check does not run either. The Plugins page shows each \
             part that does not work."
        )),
        (1, Fault::Partial) => Some(format!(
            "The plugin {names} is on, but some of its parts do not work in Mercury. The Plugins page shows which \
             parts, and why."
        )),
        (_, Fault::Partial) => Some(format!(
            "These plugins are on, but some of their parts do not work in Mercury: {names}. The Plugins page shows \
             which parts, and why."
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHAT: [bool; 4] = [false; 4];

    fn refused(id: &str, title: &str) -> RefusedPlugin {
        RefusedPlugin { id: id.into(), title: title.into(), fault: Fault::OldPackages }
    }

    fn told(notices: &mut RefusalNotices, plugins: &[RefusedPlugin], unread: [bool; 4]) -> Option<String> {
        let mut sent = None;
        notices.warn(plugins, unread, |text| {
            sent = Some(text.to_owned());
            true
        });
        sent
    }

    #[test]
    fn a_session_is_told_again_until_a_turn_completes() {
        let mut notices = RefusalNotices::default();
        let plugins = [refused("old", "Old")];
        let first = told(&mut notices, &plugins, CHAT);
        assert!(first.is_some());
        assert_eq!(notices.take(true), first);
        assert_eq!(notices.take(true), None, "a warning is taken once");
        notices.settle(false);
        assert_eq!(told(&mut notices, &plugins, CHAT), first, "the turn failed or was stopped");
        notices.settle(true);
        assert_eq!(told(&mut notices, &plugins, CHAT), None);
        assert_eq!(notices.take(true), None);
    }

    #[test]
    fn a_reply_that_does_not_go_out_leaves_the_warning_for_the_next_one() {
        let mut notices = RefusalNotices::default();
        let plugins = [refused("old", "Old")];
        let first = told(&mut notices, &plugins, CHAT);
        assert_eq!(notices.take(false), None);
        assert_eq!(notices.take(true), None, "the last turn is settled");
        notices.settle(true);
        // Two more turns: the chat has its event, and the first reply that goes out has the text.
        assert_eq!(told(&mut notices, &plugins, CHAT), None, "one event in a session");
        assert_eq!(notices.take(false), None);
        assert_eq!(told(&mut notices, &plugins, CHAT), None);
        assert_eq!(notices.take(true), first);
        told(&mut notices, &plugins, CHAT);
        assert_eq!(notices.take(true), None, "one reply in a session");
    }

    #[test]
    fn a_plugin_that_loads_again_leaves_no_warning_behind() {
        let mut notices = RefusalNotices::default();
        told(&mut notices, &[refused("old", "Old")], CHAT);
        assert_eq!(notices.take(false), None);
        notices.settle(true);
        told(&mut notices, &[], CHAT);
        assert_eq!(notices.take(true), None);
    }

    #[test]
    fn a_plugin_that_stops_is_told_in_each_turn_that_somebody_reads() {
        let kit = RefusedPlugin { fault: Fault::Stopped, ..refused("kit", "Kit") };
        let mut notices = RefusalNotices::default();
        for _ in 0..2 {
            assert_eq!(told(&mut notices, &[], CHAT), None);
            let text = notices.stopped(&kit).unwrap();
            assert!(text.starts_with("The process of the plugin \"Kit\" stopped."), "{text}");
            assert_eq!(notices.take(true), Some(text));
            notices.settle(true);
        }
        // The reply has the other warning too, and only the refused plugin counts as told by it.
        let old = told(&mut notices, &[refused("old", "Old")], CHAT).unwrap();
        let text = notices.stopped(&kit).unwrap();
        assert_eq!(notices.take(true), Some(format!("{old} {text}")));
        assert_eq!(notices.replied, ["old".to_owned()].into());
        for flag in 0..4 {
            let mut unread = CHAT;
            unread[flag] = true;
            told(&mut notices, &[], unread);
            assert_eq!((notices.stopped(&kit), notices.take(true)), (None, None), "{unread:?}");
        }
    }

    #[test]
    fn a_plugin_that_goes_off_during_a_turn_and_stays_off_is_told_once() {
        let off = |id: &str| RefusedPlugin { fault: Fault::GuardOff, ..refused(id, id) };
        let late = "The plugin \"kit\" is off: its check of tool calls cannot run. Its tools and its checks are off, and \
            Mercury's own tools run without those checks. The Plugins page shows the reason.";
        let mut notices = RefusalNotices::default();
        let first = told(&mut notices, &[refused("old", "Old")], CHAT).unwrap();
        assert_eq!(notices.stopped(&off("kit")).as_deref(), Some(late));
        assert_eq!(notices.take(true), Some(format!("{first} {late}")));
        notices.settle(true);
        assert_eq!(told(&mut notices, &[refused("old", "Old"), off("kit")], CHAT), None, "both are told");
        assert_eq!(notices.take(true), None);

        assert_eq!(told(&mut notices, &[], CHAT), None, "the user started it again");
        assert_eq!(notices.stopped(&off("kit")).as_deref(), Some(late), "and it went off again");
        assert_eq!(notices.take(false), None);
        notices.settle(false);

        let mut stopped = RefusalNotices::default();
        assert_eq!(told(&mut stopped, &[], CHAT), None);
        assert!(stopped.stopped(&off("kit")).is_some());
        stopped.settle(false);
        let both = told(&mut stopped, &[off("kit"), off("two")], CHAT).unwrap();
        assert_eq!(both, "These plugins are off: \"kit\", \"two\". Their checks of tool calls cannot run. Their tools and \
            their checks are off, and Mercury's own tools run without those checks. The Plugins page shows the reasons.",
            "the turn failed or was stopped, so the chat is told again");
        told(&mut stopped, &[], [true, false, false, false]);
        assert_eq!((stopped.stopped(&off("new")), stopped.take(true)), (None, None), "nobody reads this turn");
    }

    #[test]
    fn a_later_refusal_names_only_the_new_plugins() {
        let mut notices = RefusalNotices::default();
        told(&mut notices, &[refused("old", "Old")], CHAT);
        notices.settle(true);
        let both = [refused("old", "Old"), refused("other", "")];
        let next = told(&mut notices, &both, CHAT).unwrap();
        assert!(next.starts_with("The plugin \"other\" is off"), "{next}");
        let two = told(&mut RefusalNotices::default(), &both, CHAT).unwrap();
        assert!(two.starts_with("These plugins are off: \"Old\", \"other\"."), "{two}");
    }

    #[test]
    fn a_warning_gives_each_plugin_its_own_fault() {
        let broken = |id: &str| RefusedPlugin { fault: Fault::NotLoaded, ..refused(id, id) };
        let one = told(&mut RefusalNotices::default(), &[broken("kit")], CHAT).unwrap();
        assert_eq!(one, "The plugin \"kit\" is off: it did not load. Its tools and its checks are off, and Mercury's \
            own tools run without those checks. The Plugins page shows the reason.");
        let mixed = [broken("kit"), refused("old", "Old"), broken("two")];
        let all = told(&mut RefusalNotices::default(), &mixed, CHAT).unwrap();
        let (old, rest) = all.split_once(" These plugins").unwrap();
        assert_eq!(Some(old.to_owned()), told(&mut RefusalNotices::default(), &mixed[1..2], CHAT));
        assert_eq!(rest, " are off: \"kit\", \"two\". They did not load. Their tools and their checks are off, and \
            Mercury's own tools run without those checks. The Plugins page shows the reasons.");
    }

    // legacy
    #[test]
    fn a_plugin_that_is_on_in_part_is_named_once_for_each_reason_and_again_when_it_goes_off() {
        let with = |id: &str, fault| RefusedPlugin { fault, ..refused(id, id) };
        let mut notices = RefusalNotices::default();
        for (fault, expected) in [
            (Fault::Partial, "The plugin \"kit\" is on, but some of its parts do not work in Mercury. The Plugins page shows \
                which parts, and why."),
            (Fault::Middleware, "The plugin \"kit\" is on, but its middleware does not run, because Mercury runs no plugin \
                middleware. If that middleware checks tool calls, this check does not run either. The Plugins page shows \
                each part that does not work."),
            (Fault::GuardOff, "The plugin \"kit\" is off: its check of tool calls cannot run. Its tools and its checks are off, \
                and Mercury's own tools run without those checks. The Plugins page shows the reason."),
        ] {
            let plugins = [with("kit", fault)];
            assert_eq!(told(&mut notices, &plugins, CHAT).as_deref(), Some(expected));
            assert_eq!(notices.take(true).as_deref(), Some(expected));
            notices.settle(true);
            assert_eq!((told(&mut notices, &plugins, CHAT), notices.take(true)), (None, None), "{expected}");
        }
        let many = [with("a", Fault::Partial), with("b", Fault::Middleware), with("c", Fault::Partial), with("d", Fault::Middleware)];
        assert_eq!(told(&mut notices, &many, CHAT).unwrap(), "These plugins are on, but their middleware does not run, \
            because Mercury runs no plugin middleware: \"b\", \"d\". If that middleware checks tool calls, this check does not run \
            either. The Plugins page shows each part that does not work. These plugins are on, but some of their parts do \
            not work in Mercury: \"a\", \"c\". The Plugins page shows which parts, and why.");
    }

    #[test]
    fn a_turn_nobody_reads_says_nothing_and_counts_for_nothing() {
        let plugins = [refused("old", "Old")];
        for flag in 0..4 {
            let mut unread = CHAT;
            unread[flag] = true;
            let mut notices = RefusalNotices::default();
            assert_eq!(told(&mut notices, &plugins, unread), None, "{unread:?}");
            assert_eq!(notices.take(true), None, "{unread:?}");
            notices.settle(true);
            assert!(told(&mut notices, &plugins, CHAT).is_some());
        }
    }

    /// The name in the warning for a plugin with this catalog title.
    fn named(title: &str) -> String {
        let text = told(&mut RefusalNotices::default(), &[refused("old", title)], CHAT).unwrap();
        let (name, _) = text.strip_prefix("The plugin \"").unwrap().split_once("\" is off:").unwrap();
        name.to_owned()
    }

    #[test]
    fn a_hostile_title_is_one_line_without_control_or_direction_characters() {
        let breaks = "Old\r\n\tfixture\u{b}\u{c}\u{85}\u{2028}\u{2029}one";
        assert_eq!(named(breaks), "Old fixture one");
        assert_eq!(named("Old\u{0}\u{7}\u{1b}[2J\u{7f}\u{9b} fixture"), "Old[2J fixture");
        let directions = "\u{61c}\u{200e}\u{200f}\u{202a}\u{202b}\u{202c}\u{202d}\u{202e}\u{2066}\u{2067}\u{2068}\u{2069}";
        assert_eq!(named(&format!("Old{directions} fixture")), "Old fixture");
        assert_eq!(named(&format!(" {directions}\n\u{1b} ")), "old", "nothing left: the id");
    }

    #[test]
    fn a_long_title_is_cut_after_eighty_characters() {
        let full = "é".repeat(80);
        assert_eq!(named(&full), full);
        assert_eq!(named(&"é".repeat(5000)), format!("{full}..."));
    }

    #[test]
    fn a_warning_that_cannot_be_sent_is_not_counted_as_told() {
        let mut notices = RefusalNotices::default();
        notices.warn(&[refused("old", "Old")], CHAT, |_| false);
        notices.settle(true);
        assert!(told(&mut notices, &[refused("old", "Old")], CHAT).is_some());
    }
}
