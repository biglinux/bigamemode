//! Logs: everything involved in a game session, in one colour-coded list.
//!
//! Read from the journal in one call, and from the few log files that are
//! not in it ([`bigame_core::logs::Reader`]), each from where the last read
//! stopped, and only while this page is on screen.
//!
//! Only the severity label is coloured, so an error stands out without the
//! whole line shouting; the message itself stays in the normal text colour.

use std::cell::RefCell;
use std::fmt::Write as _;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;

use bigame_core::logs::{Entry, LABEL_WIDTH, Level, Reader, Source};

use crate::i18n::i18n;
use crate::widgets::layout::{self, fixed_label};

/// Entries kept in memory; older ones scroll away.
const KEEP: usize = 3000;
/// Journal records read when the page first opens, and on each refresh
/// after. The first read fills the page; later ones only catch up.
const FIRST_READ: u32 = 2000;
const LATER_READ: u32 = 600;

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
    /// Where each source was last read up to; away on a worker while a read
    /// runs.
    reader: Option<Reader>,
    filter: Filter,
    search: String,
    loading: bool,
}

/// Build the Logs page.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn build() -> gtk4::Widget {
    let page = layout::Page::new();
    page.intro(&i18n(
        "falcond, Big Game Mode and its helper, the kernel's graphics drivers, sched-ext, power profiles and Polkit — and, from each game, Steam, Proton, Gamescope, MangoHud, vkBasalt, lsfg-vk and OptiScaler. From the system journal and their own log files.",
    ));

    // ── At a glance ─────────────────────────────────────────────────────
    let counts = Counts {
        shown: count_card(&i18n("Shown"), "view-list-bullet-symbolic"),
        errors: count_card(&i18n("Errors"), "dialog-error-symbolic"),
        warnings: count_card(&i18n("Warnings"), "dialog-warning-symbolic"),
    };
    let glance = layout::row_box();
    for (card, _) in [&counts.shown, &counts.errors, &counts.warnings] {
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
    bar.append(&copy);
    bar.append(&export);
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
    group.append(&scroll);
    page.add(&group);

    let state = Rc::new(RefCell::new(State {
        entries: Vec::new(),
        reader: Some(Reader::default()),
        filter: Filter::All,
        search: String::new(),
        loading: false,
    }));

    let render = {
        let state = Rc::clone(&state);
        let view = view.clone();
        Rc::new(move || render(&state.borrow(), &view, &counts))
    };

    let load = {
        let state = Rc::clone(&state);
        let render = Rc::clone(&render);
        let view = view.clone();
        Rc::new(move || {
            if state.borrow().loading {
                return;
            }
            let Some(mut sources) = state.borrow_mut().reader.take() else {
                return;
            };
            state.borrow_mut().loading = true;
            let lines = if state.borrow().entries.is_empty() {
                FIRST_READ
            } else {
                LATER_READ
            };
            let state = Rc::clone(&state);
            let render = Rc::clone(&render);
            let view = view.clone();
            glib::spawn_future_local(async move {
                let result = gio::spawn_blocking(move || {
                    let new = sources.read(lines);
                    (sources, new)
                })
                .await;
                let mut s = state.borrow_mut();
                s.loading = false;
                let Ok((sources, new)) = result else {
                    // The worker panicked; start over rather than never read again.
                    s.reader = Some(Reader::default());
                    return;
                };
                s.reader = Some(sources);
                let Ok(new) = new else {
                    return;
                };
                if new.is_empty() && !s.entries.is_empty() {
                    return;
                }
                s.entries.extend(new);
                // A log file's lines can be older than the journal's last.
                s.entries.sort_by_key(|e| e.time_us);
                let excess = s.entries.len().saturating_sub(KEEP);
                s.entries.drain(..excess);
                drop(s);
                render();
                // Keep the newest line in view -- once GTK has laid the text
                // out; scrolling before that is silently a no-op and the page
                // would open on the oldest entry.
                let view = view.clone();
                glib::idle_add_local_once(move || {
                    let buffer = view.buffer();
                    let mark = buffer.create_mark(None, &buffer.end_iter(), false);
                    view.scroll_mark_onscreen(&mark);
                    buffer.delete_mark(&mark);
                });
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
    {
        let view = view.clone();
        copy.connect_clicked(move |b| {
            let buffer = view.buffer();
            let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
            b.clipboard().set_text(&text);
            crate::widgets::toast::show(b, &i18n("Copied"));
        });
    }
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
        let scroll = scroll.clone();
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

/// The three numbers over the list: a card each, as on Telemetry.
struct Counts {
    shown: (gtk4::Box, gtk4::Label),
    errors: (gtk4::Box, gtk4::Label),
    warnings: (gtk4::Box, gtk4::Label),
}

fn count_card(title: &str, icon: &str) -> (gtk4::Box, gtk4::Label) {
    let card = layout::card(title, icon);
    let value = fixed_label("—", &["title-2", "telemetry-value"]);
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

fn time_label(us: u64) -> String {
    let secs = i64::try_from(us / 1_000_000).unwrap_or(0);
    glib::DateTime::from_unix_local(secs)
        .and_then(|t| t.format("%H:%M:%S"))
        .map(|s| s.to_string())
        .unwrap_or_default()
}

fn visible(state: &State) -> impl Iterator<Item = &Entry> {
    state.entries.iter().filter(move |e| {
        state.filter.accepts(e)
            && (state.search.is_empty() || e.message.to_lowercase().contains(&state.search))
    })
}

fn render(state: &State, view: &gtk4::TextView, counts: &Counts) {
    let buffer = view.buffer();
    buffer.set_text("");
    let mut shown = 0usize;
    let mut end = buffer.end_iter();
    for entry in visible(state) {
        shown += 1;
        buffer.insert_with_tags_by_name(&mut end, &time_label(entry.time_us), &["dim"]);
        buffer.insert(&mut end, "  ");
        match level_tag(entry.level) {
            Some(tag) => buffer.insert_with_tags_by_name(&mut end, entry.level.label(), &[tag]),
            None => buffer.insert(&mut end, entry.level.label()),
        }
        buffer.insert_with_tags_by_name(
            &mut end,
            &format!(
                "  {:<width$}",
                entry.source.label(),
                width = LABEL_WIDTH + 1
            ),
            &["dim"],
        );
        buffer.insert(&mut end, &entry.message);
        buffer.insert(&mut end, "\n");
    }
    if shown == 0 {
        buffer.set_text(&i18n("Nothing matches."));
    }
    let errors = state
        .entries
        .iter()
        .filter(|e| e.level == Level::Error)
        .count();
    let warnings = state
        .entries
        .iter()
        .filter(|e| e.level == Level::Warning)
        .count();
    counts.shown.1.set_label(&shown.to_string());
    counts.errors.1.set_label(&errors.to_string());
    counts.warnings.1.set_label(&warnings.to_string());
    for (label, n, class) in [
        (&counts.errors.1, errors, "error"),
        (&counts.warnings.1, warnings, "warning"),
    ] {
        if n > 0 {
            label.add_css_class(class);
        } else {
            label.remove_css_class(class);
        }
    }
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
        let _ = writeln!(
            text,
            "{}  {}  {:<width$}{}",
            time_label(e.time_us),
            e.level.label(),
            e.source.label(),
            e.message,
            width = LABEL_WIDTH + 1,
        );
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
