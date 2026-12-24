//! Logs: everything involved in a game session, in one colour-coded list.
//!
//! Read from the journal in one call, and from the few log files that are
//! not in it ([`bigame_core::logs::Reader`]), each from where the last read
//! stopped, and only while this page is on screen.
//!
//! Only the severity label is coloured, so an error stands out without the
//! whole line shouting; the message itself stays in the normal text colour.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;

use bigame_core::logs::{Entry, LABEL_WIDTH, Level, Reader, Source};

use crate::i18n::{error_text, i18n, labelled};
use crate::widgets::layout::{self, fixed_label};

/// Entries kept in memory; older ones scroll away.
const KEEP: usize = 3000;
/// How far from the end, in pixels, the list still counts as being there:
/// about two lines.
const NEAR_END: f64 = 40.0;
/// Journal records read at a time: the last ones when the page first opens,
/// then what came after, until none is left.
const READ: u32 = 2000;

/// What the filter shows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Errors,
    Warnings,
    Success,
    Only(Source),
    KernelGpu,
}

impl Filter {
    fn all() -> Vec<(Self, String)> {
        vec![
            (Self::All, i18n("All")),
            (Self::Errors, i18n("Errors")),
            (Self::Warnings, i18n("Warnings and errors")),
            (Self::Success, i18n("Success")),
            (Self::Only(Source::Falcond), "falcond".into()),
            (Self::Only(Source::BiGame), "Big Game Mode".into()),
            (Self::Only(Source::Helper), i18n("Big Game Mode helper")),
            (Self::KernelGpu, i18n("Kernel and GPU")),
            (Self::Only(Source::Gamescope), "Gamescope".into()),
            (Self::Only(Source::Scheduler), "sched-ext".into()),
            (Self::Only(Source::PowerProfiles), i18n("Power profiles")),
            (Self::Only(Source::Polkit), "Polkit".into()),
            (Self::Only(Source::Steam), "Steam".into()),
            (Self::Only(Source::Wine), "Proton / Wine".into()),
            (Self::Only(Source::MangoHud), "MangoHud".into()),
            (Self::Only(Source::VkBasalt), "vkBasalt".into()),
            (Self::Only(Source::Lsfg), "lsfg-vk".into()),
            (Self::Only(Source::OptiScaler), "OptiScaler".into()),
        ]
    }

    fn accepts(self, entry: &Entry) -> bool {
        match self {
            // Everything worth reading: a scheduler's start-up dump, Wine's
            // notes to its developers and the like stay one source filter
            // away rather than burying the rest.
            Self::All => entry.level != Level::Debug,
            Self::Errors => entry.level == Level::Error,
            Self::Warnings => entry.level >= Level::Warning,
            Self::Success => entry.level == Level::Success,
            Self::Only(source) => entry.source == source,
            Self::KernelGpu => entry.source == Source::Kernel,
        }
    }
}

struct State {
    entries: Vec<Entry>,
    /// Where each source was last read up to.
    reader: Reader,
    filter: Filter,
    search: String,
    /// How the last read ended, once there was one: why it failed, if it did.
    last_read: Option<Result<(), String>>,
    loading: bool,
}

impl State {
    /// Whether the filter and the search let `entry` be seen.
    fn shows(&self, entry: &Entry) -> bool {
        self.filter.accepts(entry)
            && (self.search.is_empty()
                || entry.source.label().contains(&self.search)
                || entry.message.to_lowercase().contains(&self.search))
    }

    /// Keep `new`, oldest first, among the entries. Each one that is seen is
    /// given to `write` with the line of the list it starts on; the number of
    /// lines to take off the top of the list after that is returned.
    ///
    /// A log file's lines can be older than the journal's last, so an entry
    /// goes where its time puts it.
    fn merge(&mut self, new: Vec<Entry>, mut write: impl FnMut(usize, &Entry)) -> usize {
        let (mut at, mut line) = (0, 0);
        for entry in new {
            while let Some(older) = self.entries.get(at).filter(|e| e.time_us <= entry.time_us) {
                line += self.lines(older);
                at += 1;
            }
            if self.shows(&entry) {
                write(line, &entry);
            }
            self.entries.insert(at, entry);
        }
        let excess = self.entries.len().saturating_sub(KEEP);
        let gone = self.entries[..excess].iter().map(|e| self.lines(e)).sum();
        self.entries.drain(..excess);
        gone
    }

    /// The lines `entry` takes in the list.
    fn lines(&self, entry: &Entry) -> usize {
        if self.shows(entry) {
            1 + entry.message.matches('\n').count()
        } else {
            0
        }
    }
}

/// Build the Logs page.
#[must_use]
#[expect(clippy::too_many_lines, reason = "one view, built top to bottom")]
pub fn build() -> gtk4::Widget {
    let page = layout::Page::new();
    page.intro(&i18n(
        "falcond, Big Game Mode and its helper, the kernel's graphics drivers, sched-ext, power profiles and Polkit — and, from each game, Steam, Proton, Gamescope, MangoHud, vkBasalt, lsfg-vk and OptiScaler. From the system journal and their own log files.",
    ));

    // ── At a glance ─────────────────────────────────────────────────────
    let summary = Rc::new(Summary {
        shown: count_card(&i18n("Shown"), "view-list-bullet-symbolic"),
        errors: count_card(&i18n("Errors"), "dialog-error-symbolic"),
        warnings: count_card(&i18n("Warnings"), "dialog-warning-symbolic"),
        problem: adw::Banner::builder().use_markup(false).build(),
        empty: adw::StatusPage::builder()
            .css_classes(["compact"])
            .visible(false)
            .build(),
        take: gtk4::Box::builder().spacing(6).sensitive(false).build(),
    });
    let glance = layout::row_box();
    for (card, _) in [&summary.shown, &summary.errors, &summary.warnings] {
        glance.append(card);
    }
    page.stack_when_tiny(&glance);
    page.add(&glance);
    let group = layout::card(
        &i18n("Journal and log files"),
        "utilities-terminal-symbolic",
    );
    group.set_spacing(8);

    // ── Controls ────────────────────────────────────────────────────────
    let filters = Filter::all();
    let names: Vec<&str> = filters.iter().map(|(_, n)| n.as_str()).collect();
    let dropdown = gtk4::DropDown::from_strings(&names);
    dropdown.set_tooltip_text(Some(&i18n("Show")));
    let search = gtk4::SearchEntry::builder()
        .placeholder_text(i18n("Search"))
        .hexpand(true)
        .build();
    let live = gtk4::ToggleButton::builder()
        .icon_name("media-playback-start-symbolic")
        .active(true)
        .tooltip_text(i18n("Follow new entries"))
        .css_classes(["flat"])
        .build();
    let refresh = gtk4::Button::builder()
        .icon_name("view-refresh-symbolic")
        .tooltip_text(i18n("Refresh"))
        .css_classes(["flat"])
        .build();
    let copy = gtk4::Button::builder()
        .icon_name("edit-copy-symbolic")
        .tooltip_text(i18n("Copy what is shown"))
        .css_classes(["flat"])
        .build();
    let export = gtk4::Button::builder()
        .icon_name("document-save-symbolic")
        .tooltip_text(i18n("Export, with personal data masked"))
        .css_classes(["flat"])
        .build();
    for (button, label) in [
        (
            live.upcast_ref::<gtk4::Widget>(),
            i18n("Follow new entries"),
        ),
        (refresh.upcast_ref(), i18n("Refresh")),
        (copy.upcast_ref(), i18n("Copy what is shown")),
        (
            export.upcast_ref(),
            i18n("Export, with personal data masked"),
        ),
    ] {
        button.update_property(&[gtk4::accessible::Property::Label(&label)]);
    }
    let bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    bar.append(&dropdown);
    bar.append(&search);
    bar.append(&live);
    bar.append(&refresh);
    summary.take.append(&copy);
    summary.take.append(&export);
    bar.append(&summary.take);
    bar.set_margin_top(6);
    group.append(&bar);

    // ── The list ────────────────────────────────────────────────────────
    let view = gtk4::TextView::builder()
        .editable(false)
        .cursor_visible(false)
        .monospace(true)
        .wrap_mode(gtk4::WrapMode::WordChar)
        .top_margin(8)
        .bottom_margin(8)
        .left_margin(12)
        .right_margin(12)
        .build();
    view.add_css_class("log-view");
    view.update_property(&[gtk4::accessible::Property::Label(&i18n(
        "Journal and log files",
    ))]);
    install_tags(&view.buffer());
    let scroll = gtk4::ScrolledWindow::builder()
        .min_content_height(460)
        .vexpand(true)
        .child(&view)
        .build();
    scroll.add_css_class("telemetry-tile");
    scroll.set_overflow(gtk4::Overflow::Hidden);
    let list = gtk4::Overlay::builder().child(&scroll).build();
    list.add_overlay(&summary.empty);
    group.append(&summary.problem);
    group.append(&list);
    page.add(&group);

    let state = Rc::new(RefCell::new(State {
        entries: Vec::new(),
        reader: Reader::default(),
        filter: Filter::All,
        search: String::new(),
        last_read: None,
        loading: false,
    }));

    let render = {
        let state = Rc::clone(&state);
        let view = view.clone();
        let summary = Rc::clone(&summary);
        Rc::new(move || {
            let state = state.borrow();
            render(&state, &view.buffer());
            summary.show(&state);
            scroll_to_end(&view);
        })
    };

    let load = {
        let state = Rc::clone(&state);
        let place = scroll.vadjustment();
        let view = view.clone();
        Rc::new(move || {
            if std::mem::replace(&mut state.borrow_mut().loading, true) {
                return;
            }
            let state = Rc::clone(&state);
            let summary = Rc::clone(&summary);
            let place = place.clone();
            let view = view.clone();
            glib::spawn_future_local(async move {
                let mut new = Vec::new();
                let read = loop {
                    let mut sources = state.borrow().reader.clone();
                    let result = gio::spawn_blocking(move || {
                        let found = sources.read(READ);
                        (sources, found)
                    })
                    .await;
                    // The next read starts where this one did.
                    let Ok((sources, (found, read))) = result else {
                        break Err(i18n("Big Game Mode failed while reading it"));
                    };
                    let behind = sources.behind();
                    state.borrow_mut().reader = sources;
                    new.extend(found);
                    new.sort_by_key(|e: &Entry| e.time_us);
                    new.drain(..new.len().saturating_sub(KEEP));
                    if !behind || !crate::views::details::showing(&view) {
                        break read.map_err(|e| error_text(&e));
                    }
                };
                let mut s = state.borrow_mut();
                s.loading = false;
                if new.is_empty() && s.last_read.as_ref() == Some(&read) {
                    return;
                }
                s.last_read = Some(read);
                // The reader may have scrolled while the journal was read.
                let follow = at_end(&place);
                let buffer = view.buffer();
                let gone = s.merge(new, |line, entry| {
                    write_entry(&buffer, &mut line_start(&buffer, line), entry);
                });
                buffer.delete(&mut buffer.start_iter(), &mut line_start(&buffer, gone));
                summary.show(&s);
                drop(s);
                if follow {
                    scroll_to_end(&view);
                }
            });
        })
    };

    {
        let state = Rc::clone(&state);
        let render = Rc::clone(&render);
        dropdown.connect_selected_notify(move |d| {
            let index = usize::try_from(d.selected()).unwrap_or(0);
            state.borrow_mut().filter = filters.get(index).map_or(Filter::All, |(f, _)| *f);
            render();
        });
    }
    {
        let state = Rc::clone(&state);
        let render = Rc::clone(&render);
        search.connect_search_changed(move |e| {
            state.borrow_mut().search = e.text().to_lowercase();
            render();
        });
    }
    {
        let load = Rc::clone(&load);
        refresh.connect_clicked(move |_| load());
    }
    let buffer = view.buffer();
    copy.connect_clicked(move |b| {
        let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
        b.clipboard().set_text(&text);
        crate::widgets::toast::show(b, &i18n("Copied"));
    });
    {
        let state = Rc::clone(&state);
        export.connect_clicked(move |b| export_to_file(b, &state.borrow()));
    }

    // Load when first shown, then follow while shown. Nothing runs while the
    // page is not on screen.
    {
        let load = Rc::clone(&load);
        let first = std::cell::Cell::new(true);
        scroll.connect_map(move |_| {
            if first.replace(false) {
                load();
            }
        });
    }
    {
        let load = Rc::clone(&load);
        glib::spawn_future_local(async move {
            loop {
                crate::views::details::in_view(&scroll).await;
                glib::timeout_future(Duration::from_secs(5)).await;
                if crate::views::details::showing(&scroll) && live.is_active() {
                    load();
                }
            }
        });
    }

    page.widget().clone().upcast()
}

/// What the page says about the list: the three numbers over it, a card each
/// as on Telemetry, and why it is empty or no longer follows the journal.
struct Summary {
    shown: (gtk4::Box, gtk4::Label),
    errors: (gtk4::Box, gtk4::Label),
    warnings: (gtk4::Box, gtk4::Label),
    /// Over the list, which keeps what was read before.
    problem: adw::Banner,
    /// In place of the list.
    empty: adw::StatusPage,
    /// The buttons that take what the list shows.
    take: gtk4::Box,
}

impl Summary {
    fn show(&self, state: &State) {
        let Some(read) = &state.last_read else {
            return;
        };
        let reason = read.as_ref().err();
        let nothing_read = reason.is_some() && state.entries.is_empty();
        let of_level = |level| state.entries.iter().filter(|e| e.level == level).count();
        let shown = visible(state).count();
        for (label, n, class) in [
            (&self.shown.1, shown, None),
            (&self.errors.1, of_level(Level::Error), Some("error")),
            (&self.warnings.1, of_level(Level::Warning), Some("warning")),
        ] {
            label.set_label(&if nothing_read {
                String::new()
            } else {
                n.to_string()
            });
            if let Some(class) = class {
                if n > 0 {
                    label.add_css_class(class);
                } else {
                    label.remove_css_class(class);
                }
            }
        }
        let failure = i18n("Could not read the journal");
        if let Some(reason) = reason {
            self.problem.set_title(&labelled(&failure, reason));
        }
        let (icon, title) = if !state.entries.is_empty() {
            ("system-search-symbolic", i18n("Nothing matches."))
        } else if reason.is_some() {
            ("dialog-error-symbolic", failure)
        } else {
            (
                "utilities-terminal-symbolic",
                i18n("Nothing was logged in the last 12 hours"),
            )
        };
        self.empty.set_icon_name(Some(icon));
        self.empty.set_title(&title);
        self.empty.set_description(
            reason
                .filter(|_| nothing_read)
                .map(|r| glib::markup_escape_text(r))
                .as_deref(),
        );
        self.problem.set_revealed(reason.is_some() && !nothing_read);
        self.empty.set_visible(shown == 0);
        self.take.set_sensitive(shown > 0);
    }
}

fn count_card(title: &str, icon: &str) -> (gtk4::Box, gtk4::Label) {
    let card = layout::card(title, icon);
    // Empty until the first read: GTK leaves a part of a waiting dash behind
    // the narrower number that replaces it.
    let value = fixed_label("", &["title-2", "telemetry-value"]);
    value.set_margin_top(6);
    card.append(&value);
    (card, value)
}

/// Severity colours, readable on light and dark backgrounds alike, and
/// following the scheme when it changes while the window is open.
fn install_tags(buffer: &gtk4::TextBuffer) {
    let table = buffer.tag_table();
    for name in ["error", "warning", "success"] {
        let tag = gtk4::TextTag::builder().name(name).weight(700).build();
        table.add(&tag);
    }
    let dim = gtk4::TextTag::builder()
        .name("dim")
        .foreground_rgba(&gtk4::gdk::RGBA::new(0.5, 0.5, 0.5, 1.0))
        .build();
    table.add(&dim);
    let style = adw::StyleManager::default();
    colour_tags(&table, style.is_dark());
    let table = table.downgrade();
    style.connect_dark_notify(move |style| {
        if let Some(table) = table.upgrade() {
            colour_tags(&table, style.is_dark());
        }
    });
}

/// The severity colours for a dark or a light background.
const fn severity_colours(dark: bool) -> [(&'static str, &'static str); 3] {
    if dark {
        [
            ("error", "#ff7b63"),
            ("warning", "#ffc057"),
            ("success", "#8ff0a4"),
        ]
    } else {
        [
            ("error", "#c01c28"),
            ("warning", "#9c6e03"),
            ("success", "#1b7a3f"),
        ]
    }
}

fn colour_tags(table: &gtk4::TextTagTable, dark: bool) {
    for (name, colour) in severity_colours(dark) {
        if let Some(tag) = table.lookup(name) {
            tag.set_foreground(Some(colour));
        }
    }
}

fn level_tag(level: Level) -> Option<&'static str> {
    match level {
        Level::Error => Some("error"),
        Level::Warning => Some("warning"),
        Level::Success => Some("success"),
        Level::Debug => Some("dim"),
        Level::Info => None,
    }
}

fn time_label(us: u64, format: &str) -> String {
    let secs = i64::try_from(us / 1_000_000).unwrap_or(0);
    glib::DateTime::from_unix_local(secs)
        .and_then(|t| t.format(format))
        .map(|s| s.to_string())
        .unwrap_or_default()
}

fn visible(state: &State) -> impl Iterator<Item = &Entry> {
    state.entries.iter().filter(|e| state.shows(e))
}

/// Write the whole list again.
fn render(state: &State, buffer: &gtk4::TextBuffer) {
    buffer.set_text("");
    let mut end = buffer.end_iter();
    for entry in visible(state) {
        write_entry(buffer, &mut end, entry);
    }
}

/// One entry of the list or of its export, with the line's end.
fn entry_text(time: &str, entry: &Entry) -> String {
    format!(
        "{time}  {}  {:<width$}{}\n",
        entry.level.label(),
        entry.source.label(),
        entry.message,
        width = LABEL_WIDTH + 1,
    )
}

/// Write `entry` at `at`, the start of a line.
fn write_entry(buffer: &gtk4::TextBuffer, at: &mut gtk4::TextIter, entry: &Entry) {
    // As journalctl writes it: twelve hours can hold two days.
    let time = time_label(entry.time_us, "%b %d %H:%M:%S");
    let mut start = at.offset();
    // GTK would start a line at the first two, which `State::lines` does not
    // count, and refuses a text with the third.
    let text = entry_text(&time, entry).replace(['\r', '\u{2029}', '\0'], " ");
    buffer.insert(at, &text);
    for (column, tag) in [
        (time.as_str(), Some("dim")),
        (entry.level.label(), level_tag(entry.level)),
        (entry.source.label(), Some("dim")),
    ] {
        let mut end = buffer.iter_at_offset(start);
        end.forward_chars(i32::try_from(column.chars().count()).unwrap_or(0));
        if let Some(tag) = tag {
            buffer.apply_tag_by_name(tag, &buffer.iter_at_offset(start), &end);
        }
        start = end.offset() + 2;
    }
}

fn line_start(buffer: &gtk4::TextBuffer, line: usize) -> gtk4::TextIter {
    i32::try_from(line)
        .ok()
        .and_then(|line| buffer.iter_at_line(line))
        .unwrap_or_else(|| buffer.end_iter())
}

/// Whether the newest line is in view.
fn at_end(place: &gtk4::Adjustment) -> bool {
    place.value() + place.page_size() >= place.upper() - NEAR_END
}

/// Bring the newest line into view, once GTK has laid the text out: before
/// that, scrolling does nothing.
fn scroll_to_end(view: &gtk4::TextView) {
    let view = view.clone();
    glib::idle_add_local_once(move || {
        let buffer = view.buffer();
        let mark = buffer.create_mark(None, &buffer.end_iter(), false);
        view.scroll_mark_onscreen(&mark);
        buffer.delete_mark(&mark);
    });
}

fn export_to_file(anchor: &gtk4::Button, state: &State) {
    let home = std::env::var("HOME").unwrap_or_default();
    let user = std::env::var("USER").unwrap_or_default();
    let host = std::fs::read_to_string("/etc/hostname")
        .unwrap_or_default()
        .trim()
        .to_owned();
    let mut text = String::new();
    for e in visible(state) {
        text += &entry_text(&time_label(e.time_us, "%F %T"), e);
    }
    let text = bigame_core::logs::redact(&text, &home, &user, &host);
    let dialog = gtk4::FileDialog::builder()
        .title(i18n("Export log"))
        .initial_name("bigamemode-log.txt")
        .build();
    let window = anchor.root().and_downcast::<gtk4::Window>();
    let anchor = anchor.clone();
    dialog.save(window.as_ref(), gio::Cancellable::NONE, move |result| {
        let Ok(file) = result else { return };
        let Some(path) = file.path() else { return };
        match std::fs::write(&path, text) {
            Ok(()) => crate::widgets::toast::show(&anchor, &i18n("Log exported")),
            Err(e) => {
                crate::widgets::toast::show(&anchor, &format!("{}: {e}", i18n("Could not export")));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(source: Source, level: Level, message: &str) -> Entry {
        Entry {
            time_us: 0,
            source,
            level,
            message: message.into(),
        }
    }

    fn state(entries: Vec<Entry>) -> State {
        State {
            entries,
            reader: Reader::default(),
            filter: Filter::All,
            search: String::new(),
            last_read: Some(Ok(())),
            loading: false,
        }
    }

    #[test]
    fn all_leaves_debug_out_and_a_source_filter_keeps_it() {
        let dump = entry(Source::Scheduler, Level::Debug, "    verbose: 0,");
        let switch = entry(
            Source::Scheduler,
            Level::Info,
            "switching Lavd with mode Gaming..",
        );
        assert!(!Filter::All.accepts(&dump));
        assert!(Filter::All.accepts(&switch));
        assert!(Filter::Only(Source::Scheduler).accepts(&dump));
    }

    #[test]
    fn new_entries_leave_the_list_as_writing_it_whole_would() {
        let at = |time_us, level, message: &str| Entry {
            time_us,
            ..entry(Source::Steam, level, message)
        };
        let mut state = state(Vec::new());
        let mut list: Vec<String> = Vec::new();
        for (batch, shown) in [
            (
                vec![
                    at(10, Level::Info, "a"),
                    at(20, Level::Debug, "hidden\nof two lines"),
                    at(30, Level::Error, "b\nof two lines"),
                ],
                vec!["a", "b", "of two lines"],
            ),
            // Older than the last, beside one that is newer.
            (
                vec![at(25, Level::Info, "c"), at(40, Level::Info, "d")],
                vec!["a", "c", "b", "of two lines", "d"],
            ),
            (
                vec![
                    at(5, Level::Info, "e\nof two lines"),
                    at(30, Level::Info, "f"),
                ],
                vec!["e", "of two lines", "a", "c", "b", "of two lines", "f", "d"],
            ),
        ] {
            let gone = state.merge(batch, |line, entry| {
                list.splice(line..line, entry.message.lines().map(str::to_owned));
            });
            assert_eq!(
                (gone, &list),
                (0, &shown.iter().map(|&l| l.to_owned()).collect())
            );
        }
        // Past what is kept, the oldest go: one of two lines and one unseen.
        let many = (0..KEEP - 3).map(|_| at(50, Level::Info, "x")).collect();
        assert_eq!(state.merge(many, |_, _| ()), 4);
        assert_eq!(state.entries.len(), KEEP);
    }

    #[test]
    fn a_search_finds_the_source_and_the_message() {
        let mut state = state(vec![
            entry(Source::Steam, Level::Info, "Game process added"),
            entry(Source::Falcond, Level::Info, "Steam found"),
            entry(Source::Kernel, Level::Info, "amdgpu"),
        ]);
        state.search = "steam".into();
        let found: Vec<Source> = visible(&state).map(|e| e.source).collect();
        assert_eq!(found, [Source::Steam, Source::Falcond]);
    }

    #[test]
    fn filters_select_by_severity_and_source() {
        let e = entry(
            Source::Falcond,
            Level::Error,
            "failed to switch scx scheduler",
        );
        let w = entry(Source::Kernel, Level::Warning, "amdgpu ring timeout");
        let i = entry(Source::BiGame, Level::Info, "game detected");
        assert!(Filter::Errors.accepts(&e) && !Filter::Errors.accepts(&w));
        assert!(
            Filter::Warnings.accepts(&e)
                && Filter::Warnings.accepts(&w)
                && !Filter::Warnings.accepts(&i)
        );
        assert!(Filter::KernelGpu.accepts(&w) && !Filter::KernelGpu.accepts(&e));
        assert!(Filter::Only(Source::BiGame).accepts(&i));
    }

    #[test]
    fn only_notable_levels_are_coloured() {
        assert_eq!(level_tag(Level::Info), None);
        assert_eq!(level_tag(Level::Error), Some("error"));
    }
}
