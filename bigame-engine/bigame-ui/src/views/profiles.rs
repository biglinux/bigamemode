//! Profiles view: the game library, with navigation to a profile editor.
//!
//! The grid shows installed games — what `bigame_core::library` found on
//! disk — and, on each, whether a profile exists. Profiles are never turned
//! into cards: falcond ships profiles for titles that may not be installed,
//! and a card for one would be a game the machine does not have. The user's
//! own profiles that match no installed game are listed apart, collapsed,
//! so they stay reachable and are never deleted by the scan.
//!
//! The scan runs off the main thread. The grid that is on screen stays until
//! the new library is ready, and is rebuilt only when something changed, so
//! coming back from the editor neither freezes the window nor flickers.
//!
//! Uses `bigame_core::profiles` for CRUD operations. Saves go through the
//! privileged helper (D-Bus, Polkit) into falcond's user profile directory.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use adw::prelude::*;
use anyhow::Context as _;
use gtk4::{gio, glib};
use libadwaita as adw;

use bigame_core::optimization::GameOptimization;

use crate::i18n::{error_text, i18n, ni18n};
use crate::widgets::game_card;
use crate::widgets::game_fields::GameFields;
use crate::widgets::optimization as ui;
use crate::widgets::toast;

thread_local! {
    /// The library on screen, for [`open`].
    static LIBRARY: RefCell<std::rc::Weak<LibraryView>> = const { RefCell::new(std::rc::Weak::new()) };
    /// The editors made, some of them gone by now.
    static EDITORS: RefCell<Vec<std::rc::Weak<Editor>>> = const { RefCell::new(Vec::new()) };
}

/// Show the profile in file `stem` in Games, from anywhere in the window: in
/// its editor when it has one open, or in a new one.
pub fn open(stem: &str) {
    let Some(view) = LIBRARY.with_borrow(std::rc::Weak::upgrade) else {
        return;
    };
    let is_its = |editor: &Rc<Editor>| editor.saved.borrow().stem() == Some(stem);
    if let Some(editor) = open_editors().into_iter().find(is_its) {
        editor.bring_to_front();
        return;
    }
    let card = view
        .entries
        .borrow()
        .iter()
        .find(|e| e.profile_stem.as_deref() == Some(stem))
        .cloned();
    view.nav.push(&build_detail_page(stem, card));
    go_to_games(&view.nav);
}

fn go_to_games(nav: &adw::NavigationView) {
    if let Err(e) = nav.activate_action("win.go", Some(&"games".to_variant())) {
        tracing::warn!(error = %e, "could not open Games");
    }
}

/// The editors whose page is still in Games.
fn open_editors() -> Vec<Rc<Editor>> {
    EDITORS.with_borrow_mut(|editors| {
        editors.retain(|e| e.upgrade().is_some_and(|e| e.nav().is_some()));
        editors.iter().filter_map(std::rc::Weak::upgrade).collect()
    })
}

/// Leave every editor with changes that are not saved, asking about each.
/// Returns whether the person let all of them go; one that is saving now is
/// passed over.
pub async fn leave_editors(app: &adw::Application) -> bool {
    for editor in open_editors() {
        if editor.is_saving() || !editor.unsaved() {
            continue;
        }
        crate::profile_offer::show_window(app);
        editor.bring_to_front();
        if !editor.leave().await {
            return false;
        }
    }
    true
}

/// [`open`], for the profile that applies to `process`.
pub async fn open_for(process: String) {
    let found = gio::spawn_blocking(move || {
        bigame_core::profiles::index()
            .into_iter()
            .find(|r| r.matches(&process))
    })
    .await;
    if let Ok(Some(profile)) = found {
        open(&profile.stem);
    }
}

/// Build the Profiles view with navigation stack.
#[must_use]
pub fn build() -> adw::NavigationView {
    let nav_view = adw::NavigationView::new();
    let list_page = build_list_page(&nav_view);
    nav_view.add(&list_page);
    nav_view
}

/// The library page's widgets and the last library shown in them.
struct LibraryView {
    nav: adw::NavigationView,
    /// `grid`, `empty` (no games at all) or `none` (none matches).
    stack: gtk4::Stack,
    grid: gtk4::FlowBox,
    /// The cards' entries, in the order they were added: each card's
    /// widget name is its index here, which the filter and the sort read
    /// (a sorted grid's positions are not the entries' order).
    entries: RefCell<Vec<game_card::Entry>>,
    /// The cards, in the same order.
    cards: RefCell<Vec<game_card::Card>>,
    /// The search and the filters.
    search: gtk4::SearchEntry,
    status_filter: adw::ToggleGroup,
    source_filter: gtk4::DropDown,
    /// How well a game runs on Linux, and its anti-cheat
    /// ([`linux_filter_labels`], [`anticheat_filter_labels`]); and the
    /// order of the cards ([`sort_labels`]).
    linux_filter: gtk4::DropDown,
    anticheat_filter: gtk4::DropDown,
    sort: gtk4::DropDown,
    /// The launcher names in `source_filter`, after "All launchers".
    sources: RefCell<Vec<String>>,
    /// The page shown when nothing matches.
    no_match: adw::StatusPage,
    refresh_btn: gtk4::Button,
    /// Shown when falcond has more profiles than it loads.
    limit_note: gtk4::Label,
    /// The user's profiles with no installed game, collapsed under the grid.
    others_group: adw::PreferencesGroup,
    others: adw::ExpanderRow,
    /// Rows added to `others`, removed before the next fill.
    other_rows: RefCell<Vec<adw::ActionRow>>,
    /// What is on screen; a scan whose result equals it changes nothing.
    shown: RefCell<Option<Shown>>,
    /// Whether a scan is running, and whether one was asked for meanwhile.
    scanning: RefCell<(bool, bool)>,
}

/// What the cards are built from.
#[derive(Clone, PartialEq, Default)]
struct Shown {
    library: bigame_core::library::Library,
    /// The games that have AI Graphics files.
    ai_installed: HashSet<String>,
    /// Advanced mode: a card's button edits the game's profile. In simple
    /// mode it plays the game.
    advanced: bool,
}

impl LibraryView {
    /// The entry of a grid cell, by the index its card is named with.
    fn entry_of(&self, child: &gtk4::FlowBoxChild) -> Option<game_card::Entry> {
        let i: usize = child.widget_name().parse().ok()?;
        self.entries.borrow().get(i).cloned()
    }

    /// Show what is known of every card's game, as the settings allow, and
    /// filter and sort again by it.
    fn show_game_info(&self) {
        let snap = crate::game_info::snapshot();
        let settings = crate::settings::load();
        let now = bigame_core::unix_now();
        for card in self.cards.borrow().iter() {
            card.badges.show(&snap, &settings, now);
        }
        if self.sort.selected() > 0 {
            self.grid.invalidate_sort();
        }
        self.apply_filters();
    }

    /// Say on its card which game is open.
    fn show_running(&self, running: Option<&bigame_core::running::GameIdentity>) {
        for (entry, card) in self.entries.borrow().iter().zip(self.cards.borrow().iter()) {
            card.show_running(running.is_some_and(|r| entry.is(r)));
        }
    }

    /// Ask the sources about the library's games, when a pass may run.
    fn request_game_info(&self) {
        let games: Vec<bigame_core::game_info::GameRef> = self
            .entries
            .borrow()
            .iter()
            .map(|e| e.game.clone())
            .collect();
        crate::game_info::set_library(games.clone());
        crate::game_info::request(games, false);
    }

    /// Say that `beyond` profiles are past what falcond loads, or nothing.
    fn show_limit(&self, beyond: usize) {
        self.limit_note.set_visible(beyond > 0);
        if beyond > 0 {
            self.limit_note.set_label(
                &ni18n(
                    "falcond loads at most 64 profiles, and there is %n more: one of yours is not applied.",
                    "falcond loads at most 64 profiles, and there are %n more: %n of yours are not applied.",
                    beyond,
                ),
            );
        }
    }

    /// Whether `e` passes the search and both filters: the query is found
    /// in the title or the launcher, ignoring case.
    fn matches(&self, e: &game_card::Entry) -> bool {
        let query = self.search.text().trim().to_lowercase();
        let status_ok = match self.status_filter.active_name().as_deref() {
            Some("with") => e.has_profile,
            Some("without") => !e.has_profile,
            _ => true,
        };
        let source_ok = match self.source_filter.selected() {
            0 | gtk4::INVALID_LIST_POSITION => true,
            i => self
                .sources
                .borrow()
                .get(i as usize - 1)
                .is_some_and(|s| *s == e.source),
        };
        let info_ok = {
            let (linux, ac) = (
                self.linux_filter.selected(),
                self.anticheat_filter.selected(),
            );
            if (linux == 0 || linux == gtk4::INVALID_LIST_POSITION)
                && (ac == 0 || ac == gtk4::INVALID_LIST_POSITION)
            {
                true
            } else {
                let info = crate::game_info::snapshot().info(&e.game, bigame_core::unix_now());
                linux_matches(linux, &info) && anticheat_matches(ac, &info)
            }
        };
        status_ok
            && source_ok
            && info_ok
            && (query.is_empty()
                || e.title.to_lowercase().contains(&query)
                || e.source.to_lowercase().contains(&query))
    }

    /// Filter the grid again and show the right page for the result.
    fn apply_filters(&self) {
        self.grid.invalidate_filter();
        let entries = self.entries.borrow();
        if entries.is_empty() {
            // Until the first scan is back, an empty list is not an answer.
            if self.shown.borrow().is_some() {
                self.stack.set_visible_child_name("empty");
            }
            return;
        }
        if entries.iter().any(|e| self.matches(e)) {
            self.stack.set_visible_child_name("grid");
            return;
        }
        let searching = !self.search.text().trim().is_empty()
            || self.source_filter.selected() > 0
            || self.linux_filter.selected() > 0
            || self.anticheat_filter.selected() > 0;
        let (title, text) = match (self.status_filter.active_name().as_deref(), searching) {
            (Some("without"), false) => (
                i18n("No game without a profile"),
                i18n("Every game found already has a profile."),
            ),
            (Some("with"), false) => (
                i18n("No game with a profile yet"),
                i18n("Optimize a game from its card to create one."),
            ),
            _ => (
                i18n("No games found"),
                i18n("Try another name or remove the filters."),
            ),
        };
        self.no_match.set_title(&title);
        self.no_match.set_description(Some(&text));
        self.stack.set_visible_child_name("none");
    }

    /// Back to every game.
    fn clear_filters(&self) {
        self.search.set_text("");
        self.status_filter.set_active_name(Some("all"));
        self.source_filter.set_selected(0);
        self.linux_filter.set_selected(0);
        self.anticheat_filter.set_selected(0);
        self.apply_filters();
        self.search.grab_focus();
    }

    /// Offer exactly the launchers the library has.
    fn set_sources(&self, entries: &[game_card::Entry]) {
        let mut sources: Vec<String> = entries.iter().map(|e| e.source.clone()).collect();
        sources.sort();
        sources.dedup();
        if *self.sources.borrow() == sources {
            return;
        }
        let keep = match self.source_filter.selected() {
            0 | gtk4::INVALID_LIST_POSITION => None,
            i => self.sources.borrow().get(i as usize - 1).cloned(),
        };
        let mut labels = vec![i18n("All launchers")];
        labels.extend(sources.iter().cloned());
        let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        self.source_filter
            .set_model(Some(&gtk4::StringList::new(&refs)));
        let selected = keep
            .and_then(|k| sources.iter().position(|s| *s == k))
            .and_then(|i| u32::try_from(i + 1).ok())
            .unwrap_or(0);
        *self.sources.borrow_mut() = sources;
        self.source_filter.set_selected(selected);
    }

    /// Show the launcher filter in `advanced` mode, when there is more than
    /// one to choose from.
    fn show_source_filter(&self, advanced: bool) {
        self.source_filter
            .set_visible(advanced && self.sources.borrow().len() > 1);
    }
}

/// Build the profile list page.
#[expect(clippy::too_many_lines, reason = "one view, built top to bottom")]
fn build_list_page(nav_view: &adw::NavigationView) -> adw::NavigationPage {
    let page = crate::widgets::layout::Page::new();

    // The posters are cards of their own: the group is the section around
    // them, not a card.
    let group = adw::PreferencesGroup::new();
    group.add_css_class("plain-group");
    group.set_title(&i18n("Game Library"));
    group.set_description(Some(&i18n(
        "Games installed on this computer, and the profiles that tune them.",
    )));

    // A poster grid rather than a list: a library reads far faster as cover
    // art than as rows of text, especially when most entries are titles the
    // user recognises by their box art. Cards are a fixed size (see
    // `game_card`), so the grid only ever changes its number of columns; the
    // cells share the row's spare width, and each card sits centred in its
    // cell.
    let grid = gtk4::FlowBox::builder()
        .selection_mode(gtk4::SelectionMode::None)
        .homogeneous(true)
        .column_spacing(12)
        .row_spacing(18)
        .min_children_per_line(2)
        .max_children_per_line(8)
        .valign(gtk4::Align::Start)
        .build();

    grid.add_css_class("game-library");

    let empty = adw::StatusPage::builder()
        .icon_name("applications-games-symbolic")
        .title(i18n("No games found"))
        .description(i18n(
            "Install a game through Steam, Lutris, Heroic or the application menu, then rescan.",
        ))
        .build();
    empty.add_css_class("compact");

    // Nothing matches the search and filters: say so, with the way back.
    let clear_btn = gtk4::Button::builder()
        .label(i18n("Clear filters"))
        .halign(gtk4::Align::Center)
        .css_classes(["pill"])
        .build();
    let no_match = adw::StatusPage::builder()
        .icon_name("system-search-symbolic")
        .title(i18n("No games found"))
        .description(i18n("Try another name or remove the filters."))
        .child(&clear_btn)
        .build();
    no_match.add_css_class("compact");

    let stack = gtk4::Stack::new();
    stack.add_named(&grid, Some("grid"));
    stack.add_named(&empty, Some("empty"));
    stack.add_named(&no_match, Some("none"));
    stack.set_vhomogeneous(false);
    stack.set_hhomogeneous(false);

    // Search and filters: instant, over what is on screen — typing filters
    // the cards already built, it never rescans the library.
    let search = gtk4::SearchEntry::builder()
        .placeholder_text(i18n("Search games…"))
        .hexpand(true)
        .build();
    search.update_property(&[gtk4::accessible::Property::Label(&i18n("Search games"))]);
    let source_filter = gtk4::DropDown::from_strings(&[&i18n("All launchers")]);
    source_filter.set_valign(gtk4::Align::Center);
    source_filter.set_tooltip_text(Some(&i18n("Launcher")));
    source_filter.update_property(&[gtk4::accessible::Property::Label(&i18n("Launcher"))]);
    let status_filter = adw::ToggleGroup::new();
    for (name, label) in [
        ("all", i18n("All")),
        ("with", i18n("With a profile")),
        ("without", i18n("Without a profile")),
    ] {
        let t = adw::Toggle::new();
        t.set_name(Some(name));
        t.set_label(Some(&label));
        status_filter.add(t);
    }
    status_filter.set_active_name(Some("all"));
    status_filter.set_halign(gtk4::Align::Start);
    let top = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    top.append(&search);
    top.append(&source_filter);
    // What the information sources say, and the order: beside the profile
    // filter, wrapping under it on a narrow window.
    let dropdown = |items: Vec<String>, name: String| {
        let refs: Vec<&str> = items.iter().map(String::as_str).collect();
        let d = gtk4::DropDown::from_strings(&refs);
        d.set_valign(gtk4::Align::Center);
        d.set_tooltip_text(Some(&name));
        d.update_property(&[gtk4::accessible::Property::Label(&name)]);
        d
    };
    let linux_filter = dropdown(linux_filter_labels(), i18n("Linux Compatibility"));
    let anticheat_filter = dropdown(anticheat_filter_labels(), i18n("Anti-Cheat Status"));
    let sort = dropdown(sort_labels(), i18n("Sort by"));
    let second = adw::WrapBox::builder()
        .child_spacing(8)
        .line_spacing(8)
        .build();
    second.append(&status_filter);
    second.append(&linux_filter);
    second.append(&anticheat_filter);
    second.append(&sort);
    let filters = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    filters.add_css_class("library-filters");
    filters.set_margin_bottom(12);
    filters.append(&top);
    filters.append(&second);

    // Creating a profile: the wizard is the way to recommend — every option
    // explained, one step at a time — so it is the main button, with a
    // second line that says so; a blank profile is the alternative beside it.
    let wizard_btn = wizard_button();
    let add_btn = gtk4::Button::builder()
        .child(
            &adw::ButtonContent::builder()
                .icon_name("list-add-symbolic")
                .label(i18n("New Profile"))
                .build(),
        )
        .tooltip_text(i18n("A blank profile, every option set by hand"))
        .css_classes(["flat", "pill"])
        .valign(gtk4::Align::Center)
        .build();
    let create = adw::WrapBox::builder()
        .child_spacing(8)
        .line_spacing(8)
        .margin_bottom(12)
        .build();
    create.append(&wizard_btn);
    create.append(&add_btn);
    let limit_note = gtk4::Label::builder()
        .wrap(true)
        .xalign(0.0)
        .visible(false)
        .margin_bottom(12)
        .css_classes(["warning"])
        .build();
    group.add(&limit_note);
    group.add(&create);
    group.add(&filters);
    group.add(&stack);

    let import_btn = gtk4::Button::builder()
        .icon_name("document-open-symbolic")
        .tooltip_text(i18n("Import Profile"))
        .css_classes(["circular", "flat"])
        .build();
    import_btn.update_property(&[gtk4::accessible::Property::Label(&i18n("Import Profile"))]);
    let refresh_btn = gtk4::Button::builder()
        .icon_name("view-refresh-symbolic")
        .tooltip_text(i18n("Rescan game library"))
        .css_classes(["circular", "flat"])
        .build();
    refresh_btn.update_property(&[gtk4::accessible::Property::Label(&i18n(
        "Rescan game library",
    ))]);
    let hdr = gtk4::Box::builder().spacing(4).build();
    hdr.append(&refresh_btn);
    hdr.append(&import_btn);
    group.set_header_suffix(Some(&hdr));
    page.add(&group);

    // Profiles of the user's that match no installed game: written by hand
    // for a game no launcher lists, imported, or left from a game since
    // removed. They are not games, so they are not cards, but they are the
    // user's and stay editable here. Hidden when there are none.
    let others_group = adw::PreferencesGroup::new();
    others_group.set_visible(false);
    let others = adw::ExpanderRow::builder()
        .subtitle(i18n(
            "Profiles of yours that match no installed game. They stay until you delete them.",
        ))
        .build();
    others_group.add(&others);
    page.add(&others_group);

    let view = Rc::new(LibraryView {
        nav: nav_view.clone(),
        stack,
        grid,
        entries: RefCell::new(Vec::new()),
        cards: RefCell::new(Vec::new()),
        search: search.clone(),
        status_filter: status_filter.clone(),
        source_filter: source_filter.clone(),
        linux_filter: linux_filter.clone(),
        anticheat_filter: anticheat_filter.clone(),
        sort: sort.clone(),
        sources: RefCell::new(Vec::new()),
        no_match,
        refresh_btn: refresh_btn.clone(),
        limit_note,
        others_group,
        others,
        other_rows: RefCell::new(Vec::new()),
        shown: RefCell::new(None),
        scanning: RefCell::new((false, false)),
    });
    LIBRARY.set(Rc::downgrade(&view));

    // Simple mode: no blank profile, import or filters a beginner does not
    // need, and the cards' button plays. Switched live.
    {
        let weak = Rc::downgrade(&view);
        let (add_btn, import_btn, source_filter, status_filter) = (
            add_btn.clone(),
            import_btn.clone(),
            source_filter.clone(),
            status_filter.clone(),
        );
        let (linux_filter, anticheat_filter, sort, second) = (
            linux_filter.clone(),
            anticheat_filter.clone(),
            sort.clone(),
            second,
        );
        let first = std::cell::Cell::new(true);
        crate::settings::follow_advanced(move |on| {
            add_btn.set_visible(on);
            import_btn.set_visible(on);
            if let Some(view) = weak.upgrade() {
                view.show_source_filter(on);
            }
            status_filter.set_visible(on);
            second.set_visible(on);
            if !on {
                // A filter nobody can see must not hide games, nor an
                // order nobody chose reorder them.
                source_filter.set_selected(0);
                status_filter.set_active_name(Some("all"));
                linux_filter.set_selected(0);
                anticheat_filter.set_selected(0);
                sort.set_selected(0);
            }
            if !first.replace(false)
                && let Some(view) = weak.upgrade()
            {
                refresh_library(&view);
            }
        });
    }

    // The filter and the sort read each card's entry by the index it is
    // named with.
    {
        let weak = Rc::downgrade(&view);
        view.grid.set_filter_func(move |child| {
            weak.upgrade()
                .is_none_or(|v| v.entry_of(child).is_none_or(|e| v.matches(&e)))
        });
    }
    {
        let weak = Rc::downgrade(&view);
        view.grid.set_sort_func(move |a, b| {
            let Some(v) = weak.upgrade() else {
                return gtk4::Ordering::Equal;
            };
            let (Some(a), Some(b)) = (v.entry_of(a), v.entry_of(b)) else {
                return gtk4::Ordering::Equal;
            };
            compare(v.sort.selected(), &a, &b).into()
        });
    }
    {
        let v = Rc::downgrade(&view);
        linux_filter.connect_selected_notify(move |_| {
            if let Some(v) = v.upgrade() {
                v.apply_filters();
            }
        });
        let v = Rc::downgrade(&view);
        anticheat_filter.connect_selected_notify(move |_| {
            if let Some(v) = v.upgrade() {
                v.apply_filters();
            }
        });
        let v = Rc::downgrade(&view);
        sort.connect_selected_notify(move |_| {
            if let Some(v) = v.upgrade() {
                v.grid.invalidate_sort();
            }
        });
    }
    // What the sources say reaches the cards in place: no card is rebuilt.
    {
        let weak = Rc::downgrade(&view);
        crate::game_info::subscribe(move |_, changes| {
            let Some(v) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            v.show_game_info();
            if let Some(change) = changes.first() {
                toast::show(
                    &v.grid,
                    &i18n("%t: anti-cheat status changed from %b to %a")
                        .replace("%t", &change.title)
                        .replace("%b", change.before.name())
                        .replace("%a", change.after.name()),
                );
            }
            glib::ControlFlow::Continue
        });
        let weak = Rc::downgrade(&view);
        crate::settings::follow_game_info(move |_| {
            if let Some(v) = weak.upgrade() {
                v.show_game_info();
                if v.grid.is_mapped() {
                    v.request_game_info();
                }
            }
        });
        crate::game_info::load();
    }
    {
        let weak = Rc::downgrade(&view);
        crate::game_watch::subscribe(move |running| {
            let Some(v) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            v.show_running(running);
            glib::ControlFlow::Continue
        });
    }
    // While the library is on screen in the window in front, ask again now
    // and then: each source is asked only once what it said has aged
    // (Steam's counts after 15 minutes), so most looks ask nothing.
    {
        let weak = Rc::downgrade(&view);
        let timer = Rc::new(Cell::new(None::<glib::SourceId>));
        let stop = Rc::clone(&timer);
        view.grid.connect_map(move |_| {
            let weak = weak.clone();
            timer.set(Some(glib::timeout_add_seconds_local(300, move || {
                let active = |v: &Rc<LibraryView>| {
                    v.grid
                        .root()
                        .and_downcast::<gtk4::Window>()
                        .is_some_and(|w| w.is_active())
                };
                if let Some(v) = weak.upgrade().filter(active) {
                    v.request_game_info();
                }
                glib::ControlFlow::Continue
            })));
        });
        view.grid.connect_unmap(move |_| {
            if let Some(timer) = stop.take() {
                timer.remove();
            }
        });
    }
    {
        let v = Rc::clone(&view);
        search.connect_search_changed(move |_| v.apply_filters());
    }
    {
        let v = Rc::clone(&view);
        search.connect_stop_search(move |s| {
            s.set_text("");
            v.apply_filters();
        });
    }
    // Typing anywhere on the page goes to the search.
    search.set_key_capture_widget(Some(page.widget()));
    {
        let v = Rc::clone(&view);
        status_filter.connect_active_name_notify(move |_| v.apply_filters());
    }
    {
        let v = Rc::clone(&view);
        source_filter.connect_selected_notify(move |_| v.apply_filters());
    }
    {
        let v = Rc::clone(&view);
        clear_btn.connect_clicked(move |_| v.clear_filters());
    }

    // Rescanned whenever the list comes on screen: the first time the page is
    // shown, on return from a detail or create page, and after a profile was
    // made elsewhere (from Home or the notification offer). The grid already
    // on screen stays until the scan is done. On the stack, not the grid: the
    // grid is not on screen while the library is empty.
    {
        let on_map = Rc::clone(&view);
        view.stack.connect_map(move |_| refresh_library(&on_map));
    }

    // Refreshing is driven by navigation and by the explicit button above,
    // not by a timer: with cover art, a poll would re-read the whole library
    // in a window the user may not even be looking at.
    {
        let view = Rc::clone(&view);
        refresh_btn.connect_clicked(move |_| refresh_library(&view));
    }

    // "Create with Wizard" → the guided profile, then a rescan.
    {
        let view = Rc::clone(&view);
        wizard_btn.connect_clicked(move |btn| {
            let view = Rc::clone(&view);
            crate::views::profile_wizard::open(btn, move || refresh_library(&view));
        });
    }

    // "New Profile" → empty detail page
    {
        let nav = nav_view.clone();
        add_btn.connect_clicked(move |_| {
            nav.push(&build_new_page("", None));
        });
    }

    {
        let view = Rc::clone(&view);
        import_btn.connect_clicked(move |btn| {
            let dialog = gtk4::FileDialog::builder()
                .title(i18n("Import Profile"))
                .build();
            let filter = gtk4::FileFilter::new();
            filter.add_pattern("*.conf");
            filter.add_pattern("*.toml");
            filter.set_name(Some(&format!("{} (*.conf, *.toml)", i18n("Profile files"))));
            let filters = gio::ListStore::new::<gtk4::FileFilter>();
            filters.append(&filter);
            dialog.set_filters(Some(&filters));

            let view = Rc::clone(&view);
            let win = btn.root().and_downcast::<gtk4::Window>();
            dialog.open(win.as_ref(), gio::Cancellable::NONE, move |result| {
                if let Ok(file) = result
                    && let Some(path) = file.path()
                {
                    import_profile(&view, path);
                }
            });
        });
    }

    // Drag-and-drop import
    {
        let view = Rc::clone(&view);
        let drop_target =
            gtk4::DropTarget::new(gio::File::static_type(), gtk4::gdk::DragAction::COPY);
        drop_target.connect_drop(move |_, value, _x, _y| {
            let Some(file) = value.get::<gio::File>().ok() else {
                return false;
            };
            let Some(path) = file.path() else {
                return false;
            };
            import_profile(&view, path);
            true
        });
        page.widget().add_controller(drop_target);
    }

    adw::NavigationPage::builder()
        .title(i18n("Game Library"))
        .child(page.widget())
        .build()
}

/// Import the profile in `path` and open it.
fn import_profile(view: &Rc<LibraryView>, path: std::path::PathBuf) {
    let view = Rc::clone(view);
    glib::spawn_future_local(async move {
        let saved = ui::save_or_ask(&view.nav, move |agreed| {
            bigame_core::profiles::import(&path, agreed)
        })
        .await;
        match saved {
            ui::Saved::Done(report) => {
                ui::report_save(&view.nav, &report, &i18n("Profile imported"));
                refresh_library(&view);
                if !report.falcond_missing {
                    view.nav.push(&build_detail_page(&report.process, None));
                }
            }
            ui::Saved::Open(stem) => open(&stem),
            ui::Saved::Cancelled => {}
            ui::Saved::Failed(why) => {
                toast::show(&view.nav, &i18n("Import failed: %s").replace("%s", &why));
            }
        }
    });
}

/// The wizard's button: the recommended way to make a profile, said on it.
fn wizard_button() -> gtk4::Button {
    let icon = gtk4::Image::from_icon_name("bigame-wizard-symbolic");
    icon.set_pixel_size(20);
    icon.set_accessible_role(gtk4::AccessibleRole::Presentation);
    let title = gtk4::Label::builder()
        .label(i18n("Create with Wizard"))
        .xalign(0.0)
        .css_classes(["heading"])
        .build();
    let subtitle = gtk4::Label::builder()
        .label(i18n("Recommended · every option explained"))
        .xalign(0.0)
        .wrap(true)
        .css_classes(["caption"])
        .build();
    let lines = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    lines.set_valign(gtk4::Align::Center);
    lines.append(&title);
    lines.append(&subtitle);
    let content = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
    content.append(&icon);
    content.append(&lines);
    let button = gtk4::Button::builder()
        .child(&content)
        .tooltip_text(i18n(
            "A guided profile: every option explained, for a game you pick",
        ))
        .css_classes(["suggested-action", "wizard-button"])
        .build();
    button.update_property(&[
        gtk4::accessible::Property::Label(&i18n("Create with Wizard")),
        gtk4::accessible::Property::Description(&i18n("Recommended · every option explained")),
    ]);
    button
}

/// The profile an editor shows.
enum Source {
    /// The one in the file of this stem, each part read from its owner.
    File(String),
    /// A new one for this process.
    New(String),
    /// One just saved, whose parts are not all where they belong yet.
    Saved(Box<GameOptimization>),
}

impl Source {
    fn read(&self) -> anyhow::Result<GameOptimization> {
        match self {
            Self::File(stem) => GameOptimization::open(stem),
            Self::New(process) => Ok(GameOptimization::new(process)),
            Self::Saved(g) => Ok((**g).clone()),
        }
    }
}

/// The editor for the profile in file `stem`. `card` is the game's card, when
/// the editor was opened from one: its title and install folder.
fn build_detail_page(stem: &str, card: Option<game_card::Entry>) -> adw::NavigationPage {
    editor_page(stem, card, Source::File(stem.to_owned()))
}

/// The editor for a new profile keyed on `process`.
fn build_new_page(process: &str, card: Option<game_card::Entry>) -> adw::NavigationPage {
    editor_page(&i18n("New Profile"), card, Source::New(process.to_owned()))
}

/// A page for a game's profile: the same sections as Tuning, for this game
/// only. It shows a spinner until [`fill_editor`] has read them.
fn editor_page(title: &str, card: Option<game_card::Entry>, source: Source) -> adw::NavigationPage {
    let spinner = adw::Spinner::builder()
        .width_request(32)
        .height_request(32)
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .build();
    let page = adw::NavigationPage::builder()
        .title(title)
        .child(&spinner)
        .build();
    fill_editor(&page, card, source);
    page
}

/// Put in `page` the editor for `source`, named for its game; what the page
/// holds stays until then.
///
/// The profile and what the editor needs to know about the machine and the
/// game (sched-ext over the system bus, `/usr/bin`, `OptiScaler` in the game's
/// folder) are read off the main thread.
fn fill_editor(page: &adw::NavigationPage, card: Option<game_card::Entry>, source: Source) {
    let title = card
        .as_ref()
        .map(|c| c.title.clone())
        .filter(|t| !t.is_empty());
    let target = card.as_ref().and_then(|c| c.target.clone());
    let is_new = matches!(source, Source::New(_));
    let file = match &source {
        Source::File(stem) => Some(stem.clone()),
        Source::New(_) | Source::Saved(_) => None,
    };
    let page = page.clone();
    glib::spawn_future_local(async move {
        let read = gio::spawn_blocking(move || {
            let g = source.read()?;
            let title = title.unwrap_or_else(|| g.profile.name.clone());
            let game = ui::Game::detect(&g.profile.name, &title, target);
            anyhow::Ok((g, ui::Machine::detect(), game))
        })
        .await;
        let content = match read {
            Ok(Ok((g, m, game))) => {
                if !is_new {
                    page.set_title(&game.title);
                }
                editor(&page, g, card.as_ref(), is_new, &m, game)
            }
            Ok(Err(e)) => unreadable(&page, file.as_deref(), &error_text(&e)),
            Err(_) => unreadable(&page, None, &i18n("the worker thread stopped")),
        };
        page.set_child(Some(&content));
        // What had the focus, if the page was filled before, is gone.
        let in_front = nav_of(&page)
            .and_then(|nav| nav.visible_page())
            .is_some_and(|visible| visible == page);
        if page.is_mapped() && in_front {
            content.child_focus(gtk4::DirectionType::TabForward);
        }
    });
}

/// The view `page` is in.
fn nav_of(page: &adw::NavigationPage) -> Option<adw::NavigationView> {
    page.ancestor(adw::NavigationView::static_type())
        .and_downcast()
}

/// What `page` holds in place of the editor when its profile cannot be shown:
/// why, and a way to delete it when it is the user's, in `file`.
fn unreadable(page: &adw::NavigationPage, file: Option<&str>, why: &str) -> adw::ToolbarView {
    let status = adw::StatusPage::builder()
        .icon_name("dialog-error-symbolic")
        .title(i18n("This profile cannot be opened"))
        .description(glib::markup_escape_text(why))
        .build();
    let header = adw::HeaderBar::new();
    header.set_show_end_title_buttons(false);
    header.set_show_start_title_buttons(false);
    if let Some(stem) = file.filter(|stem| bigame_core::profiles::is_users(stem)) {
        header.pack_end(&delete_button(page, stem, stem, stem));
    }
    let content = adw::ToolbarView::new();
    content.add_top_bar(&header);
    content.set_content(Some(&status));
    page.set_can_pop(true);
    content
}

/// [`fill_editor`]'s content once the machine `m` and the `game` are read.
///
/// The rows are `widgets::game_fields`', the same the wizard shows one per
/// step, over the same `GameOptimization`; Save writes each part to its
/// owner and says which part did not take.
#[expect(clippy::too_many_lines, reason = "one view, built top to bottom")]
fn editor(
    nav_page: &adw::NavigationPage,
    g: GameOptimization,
    card: Option<&game_card::Entry>,
    is_new: bool,
    m: &ui::Machine,
    mut game: ui::Game,
) -> adw::ToolbarView {
    let page = crate::widgets::layout::Page::new();
    // What reaches the game: its Steam launch options, Big Game Mode's own
    // launch, its settings in Heroic, or — started through another
    // launcher (Lutris, Flatpak) — nothing of the game's own.
    let steam = source_label(bigame_core::games::Source::Steam);
    game.reach = match card {
        Some(c) if c.source == steam => ui::Reach::Steam,
        Some(c) if matches!(c.launch, Some(game_card::Launch::Direct(..))) => ui::Reach::Launch,
        Some(game_card::Entry {
            heroic: Some(flatpak),
            ..
        }) => ui::Reach::Heroic { flatpak: *flatpak },
        Some(_) => ui::Reach::Nothing,
        None => ui::Reach::Unknown,
    };
    game.native = card.is_some_and(|c| c.game.linux_build);

    if !game.title.is_empty() {
        page.add(&ui::scope_banner(ui::Scope::Game(&game.title)));
    }
    // What the world knows of the game, beside what its profile does.
    if let Some(c) = card {
        crate::widgets::game_info_panel::add(&page, &c.game);
    }

    // The process name: first for a new profile, which needs one; in
    // Advanced for one that exists, where it is rarely changed and should
    // not take the focus (typing would replace it).
    let name_row = adw::EntryRow::builder()
        .title(i18n("Process Name"))
        .text(&g.profile.name)
        .build();
    name_row.add_prefix(&gtk4::Image::from_icon_name(
        "application-x-executable-symbolic",
    ));
    name_row.add_suffix(&crate::widgets::info::button(
        &i18n("Process Name"),
        &i18n("falcond recognizes the game by the name of its process (as the system monitor shows it), not by its title. A profile under another name never applies."),
    ));
    if is_new {
        let identity = adw::PreferencesGroup::new();
        identity.add(&name_row);
        page.add(&identity);
    }

    let fields = Rc::new(GameFields::build(&g, m, &game, true));
    let (left, right) = page.columns();
    left.append(&fields.performance.group);
    right.append(&fields.gamescope.group);
    left.append(&fields.image_quality.group);
    right.append(&fields.frame_generation.group);
    right.append(&fields.mangohud.group);
    left.append(&advanced_group(
        &g,
        (!is_new).then_some(&name_row),
        game.reach,
    ));

    // Save sits in a bar that stays on screen, not at the end of the page.
    let save_btn = gtk4::Button::builder()
        .label(i18n("Save Profile"))
        .css_classes(["suggested-action", "pill"])
        .build();
    let save_hint = gtk4::Label::builder()
        .label(i18n("Changes apply when you save"))
        .css_classes(["dim-label", "caption"])
        .wrap(true)
        .xalign(0.0)
        .hexpand(true)
        .build();
    let bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
    bar.add_css_class("editor-save-bar");
    bar.set_margin_top(8);
    bar.set_margin_bottom(8);
    bar.set_margin_start(16);
    bar.set_margin_end(16);
    bar.append(&save_hint);
    bar.append(&save_btn);

    let saved = Rc::new(RefCell::new(g));
    let shown: Rc<dyn Fn() -> GameOptimization> = {
        let (saved, fields) = (Rc::clone(&saved), Rc::clone(&fields));
        Rc::new(move || {
            let mut g = saved.borrow().clone();
            name_row.text().trim().clone_into(&mut g.profile.name);
            fields.apply(&mut g);
            g
        })
    };
    // As the rows give it back, so that only what is changed in them differs.
    let opened = shown();
    saved.replace(opened);
    let editor = Rc::new(Editor {
        page: nav_page.downgrade(),
        saved,
        shown,
        card: card.cloned(),
        is_new,
        save_btn: save_btn.downgrade(),
        refused: glib::WeakRef::new(),
    });
    EDITORS.with_borrow_mut(|editors| editors.push(Rc::downgrade(&editor)));
    {
        let editor = Rc::clone(&editor);
        save_btn.connect_clicked(move |_| {
            let editor = Rc::clone(&editor);
            glib::spawn_future_local(async move { editor.save_shown().await });
        });
    }

    let toolbar = adw::ToolbarView::new();
    let detail_header = adw::HeaderBar::new();
    detail_header.set_show_end_title_buttons(false);
    detail_header.set_show_start_title_buttons(false);
    // Start the game from here, with Turbo and this profile: the same launch
    // as the card's "Launch (Turbo)".
    if let Some(entry) = card.filter(|c| c.launch.is_some()) {
        detail_header.pack_end(&launch_button(entry.clone(), &editor));
    }
    if let Some(stem) = editor.saved.borrow().stem() {
        detail_header.pack_end(&export_button(stem));
    }
    {
        let saved = editor.saved.borrow();
        if let Some(stem) = saved.stem().filter(|_| saved.is_users()) {
            let process = &saved.profile.name;
            detail_header.pack_end(&delete_button(nav_page, stem, process, &game.title));
        }
    }
    toolbar.add_top_bar(&detail_header);
    toolbar.set_content(Some(page.widget()));
    toolbar.add_bottom_bar(&bar);
    let leave = gio::SimpleAction::new("leave", None);
    // The view's own ways back do not ask: each one is given again here.
    nav_page.set_can_pop(false);
    detail_header.pack_start(
        &gtk4::Button::builder()
            .icon_name("go-previous-symbolic")
            .tooltip_text(i18n("Back"))
            .action_name("editor.leave")
            .build(),
    );
    add_ways_back(&toolbar, &leave);
    leave.connect_activate(move |_, _| {
        let editor = Rc::clone(&editor);
        glib::spawn_future_local(async move { editor.leave().await });
    });
    toolbar
}

/// Run `leave` as `editor.leave` in `content`, by the keys and the mouse
/// button that go back in a navigation view too.
fn add_ways_back(content: &adw::ToolbarView, leave: &gio::SimpleAction) {
    let actions = gio::SimpleActionGroup::new();
    actions.add_action(leave);
    content.insert_action_group("editor", Some(&actions));
    let keys = gtk4::ShortcutController::new();
    keys.add_shortcut(gtk4::Shortcut::new(
        gtk4::ShortcutTrigger::parse_string("Escape|<Alt>Left|Back"),
        Some(gtk4::NamedAction::new("editor.leave")),
    ));
    content.add_controller(keys);
    let mouse = gtk4::GestureClick::builder().button(8).build();
    let leave = leave.clone();
    mouse.connect_pressed(move |_, _, _, _| leave.activate(None));
    content.add_controller(mouse);
}

/// A profile's open editor. Its page's widgets own it.
struct Editor {
    page: glib::WeakRef<adw::NavigationPage>,
    /// The profile as opened or last saved.
    saved: Rc<RefCell<GameOptimization>>,
    /// The profile as the page shows it now.
    shown: Rc<dyn Fn() -> GameOptimization>,
    /// The game's card, when the editor was opened from one.
    card: Option<game_card::Entry>,
    /// Never saved yet.
    is_new: bool,
    save_btn: glib::WeakRef<gtk4::Button>,
    /// What the last save was refused with, on screen until the next one.
    refused: glib::WeakRef<adw::Toast>,
}

impl Editor {
    /// The view the page is in: what outlives the page's widgets, which a
    /// save replaces, and the page itself, which can be left meanwhile.
    fn nav(&self) -> Option<adw::NavigationView> {
        nav_of(&self.page.upgrade()?)
    }

    /// Show its page over any other in the view, which stay open under it.
    fn bring_to_front(&self) {
        let (Some(nav), Some(page)) = (self.nav(), self.page.upgrade()) else {
            return;
        };
        let open = nav.navigation_stack();
        let mut pages: Vec<adw::NavigationPage> =
            open.iter().filter_map(std::result::Result::ok).collect();
        if pages.last() != Some(&page) {
            pages.retain(|p| *p != page);
            pages.push(page);
            nav.replace(&pages);
        }
        go_to_games(&nav);
    }

    fn unsaved(&self) -> bool {
        let saved = self.saved.borrow();
        saved.is_partly_saved() || (self.shown)().differs_from(&saved)
    }

    fn is_saving(&self) -> bool {
        self.save_btn.upgrade().is_some_and(|b| !b.is_sensitive())
    }

    /// The profile as the page shows it, or why it cannot be saved.
    fn edited(&self) -> Result<GameOptimization, String> {
        let g = (self.shown)();
        let (errors, _) = g.problems();
        if errors.is_empty() {
            return Ok(g);
        }
        let errors: Vec<String> = errors.iter().map(|e| i18n(e)).collect();
        Err(errors.join("\n"))
    }

    /// Go back, asking first what becomes of changes that are not saved.
    /// Returns whether the person let the page go. Does nothing while a save
    /// runs: it may yet be refused. A save that leaves a part unwritten keeps
    /// the page, which says what to do for it.
    async fn leave(&self) -> bool {
        let Some(nav) = self.nav().filter(|_| !self.is_saving()) else {
            return false;
        };
        if self.unsaved() {
            match ui::ask_unsaved(&nav).await.as_str() {
                "save" => {
                    if !self.save_shown().await || self.saved.borrow().is_partly_saved() {
                        return false;
                    }
                }
                "discard" => {}
                _ => return false,
            }
        }
        if nav.visible_page() == self.page.upgrade() {
            nav.pop();
        }
        true
    }

    /// [`Self::save`] what the page shows, or say why it cannot be saved.
    async fn save_shown(&self) -> bool {
        let Some(nav) = self.nav() else {
            return false;
        };
        if let Some(refused) = self.refused.upgrade() {
            refused.dismiss();
        }
        let g = match self.edited() {
            Ok(g) => g,
            Err(errors) => {
                let refused = toast::refused(&nav, &i18n("The profile was not saved"), &errors);
                self.refused.set(refused.as_ref());
                return false;
            }
        };
        let (_, warnings) = g.problems();
        if !warnings.is_empty() {
            let soft: Vec<String> = warnings.iter().map(|w| i18n(w)).collect();
            toast::show(&nav, &format!("⚠ {}", soft.join("; ")));
        }
        self.save(g).await
    }

    fn set_saving(&self, saving: bool) {
        if let Some(btn) = self.save_btn.upgrade() {
            btn.set_sensitive(!saving);
            btn.set_label(&if saving {
                i18n("Saving…")
            } else {
                i18n("Save Profile")
            });
            if !saving && let Some(page) = self.page.upgrade() {
                ui::refocus(&btn, &page);
            }
        }
    }

    /// Save `g`, the page's profile as edited, asking first what only the
    /// person can decide, and say what took. Returns whether it was saved.
    async fn save(&self, mut g: GameOptimization) -> bool {
        let (Some(page), Some(nav)) = (self.page.upgrade(), self.nav()) else {
            return false;
        };
        if let Some(old) = g.renamed_from() {
            match ask_rename(&page, old, &g.profile.name).await.as_str() {
                "rename" => {}
                "keep" => g.keep_original(),
                _ => return false,
            }
        }
        self.set_saving(true);
        // Quitting waits for it: the helper may already have the profile.
        let busy = crate::app::Busy::hold();
        let asked_name = g.profile.name.clone();
        let saved = ui::save_or_ask(&page, move |agreed| {
            let mut g = g.clone();
            g.save(agreed).map(|report| (g, report))
        })
        .await;
        drop(busy);
        self.set_saving(false);
        let (g, report) = match saved {
            ui::Saved::Done(done) => done,
            ui::Saved::Open(stem) => {
                if self.saved.borrow().stem() == Some(&stem) {
                    fill_editor(&page, self.card.clone(), Source::File(stem));
                } else {
                    open(&stem);
                }
                return false;
            }
            ui::Saved::Cancelled => return false,
            ui::Saved::Failed(why) => {
                let refused = toast::refused(&nav, &i18n("The profile was not saved"), &why);
                self.refused.set(refused.as_ref());
                return false;
            }
        };
        ui::report_save(&nav, &report, &i18n("Profile saved"));
        let name = g.profile.name.clone();
        let before = self.saved.replace(g.clone());
        let renamed = !before.profile.name.eq_ignore_ascii_case(&name);
        // Under another file or name, everything the page says of it changes.
        if self.is_new
            || before.profile.name != name
            || asked_name != name
            || before.stem() != g.stem()
        {
            // A profile for another process is not this card's game's.
            let card = self.card.clone().filter(|_| !renamed);
            // Read again: the game may have parts this save left alone.
            let file = g.stem().filter(|_| !g.is_partly_saved()).map(str::to_owned);
            let source = file.map_or_else(|| Source::Saved(Box::new(g)), Source::File);
            fill_editor(&page, card, source);
        }
        true
    }
}

/// Ask whether the profile for the process `old` becomes `new`'s (`rename`)
/// or stays beside a new one (`keep`).
async fn ask_rename(parent: &impl IsA<gtk4::Widget>, old: &str, new: &str) -> glib::GString {
    let dialog = adw::AlertDialog::builder()
        .heading(i18n("Rename this profile?"))
        .body(
            i18n("This is the profile for %a. Rename it, and it is for %b only; keep both, and %a keeps the profile it has.")
                .replace("%a", old)
                .replace("%b", new),
        )
        .build();
    dialog.add_response("cancel", &i18n("Cancel"));
    dialog.add_response("keep", &i18n("Keep both"));
    dialog.add_response("rename", &i18n("Rename"));
    dialog.set_response_appearance("rename", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("rename"));
    dialog.set_close_response("cancel");
    dialog.choose_future(parent).await
}

/// "Launch (Turbo)" at the head of a game's profile.
///
/// It checks the profile, offers to save what is not saved yet (a profile
/// that is not saved does not apply), switches Turbo on through Home's
/// `app.turbo` when it is off, and starts the game as its card does.
fn launch_button(entry: game_card::Entry, editor: &Rc<Editor>) -> gtk4::Button {
    let button = gtk4::Button::builder()
        .child(
            &adw::ButtonContent::builder()
                .icon_name("media-playback-start-symbolic")
                .label(i18n("Launch (Turbo)"))
                .build(),
        )
        .tooltip_text(i18n("Start this game with Turbo on and this profile"))
        .css_classes(["suggested-action"])
        .build();
    let editor = Rc::clone(editor);
    button.connect_clicked(move |btn| {
        let g = match editor.edited() {
            Ok(g) => g,
            Err(errors) => {
                crate::widgets::toast::error(
                    btn,
                    &i18n("The game was not started: the profile has errors"),
                    &errors,
                );
                return;
            }
        };
        let anchor: gtk4::Widget = btn.clone().upcast();
        let entry = entry.clone();
        if !editor.is_new && !editor.unsaved() {
            with_turbo(&anchor, entry);
            return;
        }
        // Unsaved changes: saved first, or left behind on purpose.
        let dialog = adw::AlertDialog::builder()
            .heading(i18n("Save the profile first?"))
            .body(i18n(
                "The game gets this profile only once it is saved. Without saving, it starts with the profile as it was.",
            ))
            .build();
        dialog.add_response("cancel", &i18n("Cancel"));
        dialog.add_response("launch", &i18n("Launch without saving"));
        dialog.add_response("save", &i18n("Save and launch"));
        dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("save"));
        dialog.set_close_response("cancel");
        let editor = Rc::clone(&editor);
        dialog.connect_response(None, move |_, response| match response {
            "launch" => with_turbo(&anchor, entry.clone()),
            "save" => {
                let Some(nav) = editor.nav() else {
                    return;
                };
                let (editor, g) = (Rc::clone(&editor), g.clone());
                // Started with the settings of the process it was saved for.
                let entry = game_card::Entry {
                    key: g.profile.name.clone(),
                    ..entry.clone()
                };
                glib::spawn_future_local(async move {
                    if editor.save(g).await {
                        with_turbo(nav.upcast_ref(), entry);
                    }
                });
            }
            _ => {}
        });
        dialog.present(Some(btn));
    });
    button
}

/// Switch Turbo on when it is off — through Home's `app.turbo`, the one
/// switch — and start `entry`'s game once it has settled. A Turbo that
/// could not be switched on is said, and the game starts all the same.
fn with_turbo(anchor: &gtk4::Widget, entry: game_card::Entry) {
    let Some(app) = gio::Application::default() else {
        launch_game(&entry, anchor);
        return;
    };
    let turbo_on = || {
        app.action_state("turbo")
            .and_then(|v| v.get::<bool>())
            .unwrap_or(false)
    };
    if turbo_on() {
        launch_game(&entry, anchor);
        return;
    }
    // Settled: the action takes requests again. Then on or not, the game
    // starts, once.
    let pending = Rc::new(RefCell::new(Some((entry, anchor.clone()))));
    let handlers: Rc<RefCell<Vec<glib::SignalHandlerId>>> = Rc::new(RefCell::new(Vec::new()));
    let settle = {
        let (pending, handlers) = (Rc::clone(&pending), Rc::clone(&handlers));
        Rc::new(move |app: &gio::Application| {
            if !app.is_action_enabled("turbo") {
                return;
            }
            let Some((entry, anchor)) = pending.borrow_mut().take() else {
                return;
            };
            for id in handlers.borrow_mut().drain(..) {
                app.disconnect(id);
            }
            let on = app
                .action_state("turbo")
                .and_then(|v| v.get::<bool>())
                .unwrap_or(false);
            if !on {
                toast::show(
                    &anchor,
                    &i18n(
                        "Turbo could not be switched on; the game starts without its profile. See Home.",
                    ),
                );
            }
            launch_game(&entry, &anchor);
        })
    };
    {
        let settle = Rc::clone(&settle);
        handlers
            .borrow_mut()
            .push(
                app.connect_action_enabled_changed(Some("turbo"), move |group, _, _| {
                    if let Some(app) = group.downcast_ref::<gio::Application>() {
                        settle(app);
                    }
                }),
            );
    }
    toast::show(anchor, &i18n("Switching Turbo on…"));
    app.change_action_state("turbo", &true.to_variant());
    // Asked while Turbo was already switching: it settles on its own.
    if !app.is_action_enabled("turbo") {
        return;
    }
    // The request did not start a switch (it was refused): start anyway.
    glib::idle_add_local_once(move || {
        if let Some(app) = gio::Application::default()
            && app.is_action_enabled("turbo")
            && pending.borrow().is_some()
        {
            settle(&app);
        }
    });
}

/// Advanced, last as in Tuning: the process name (for a profile that
/// exists) and where this game's settings are kept, each with its ⓘ.
fn advanced_group(
    g: &GameOptimization,
    name_row: Option<&adw::EntryRow>,
    reach: ui::Reach,
) -> adw::PreferencesGroup {
    use crate::widgets::launch::icon;
    let group = ui::section(crate::i18n::N_("Advanced"));
    group.set_description(Some(&i18n(
        "Where this game's settings are kept. Nothing here needs changing to play.",
    )));
    if let Some(row) = name_row {
        group.add(row);
    }
    let file = |title: &str, path: String, icon_name: &str, about: &str| {
        let row = adw::ActionRow::builder()
            .title(title)
            .subtitle(path)
            .subtitle_lines(2)
            .use_markup(false)
            .build();
        row.set_subtitle_selectable(true);
        icon(&row, icon_name);
        row.add_suffix(&crate::widgets::info::button(title, about));
        row
    };
    let process = g.profile.name.as_str();
    let named = if process.is_empty() { "…" } else { process };
    group.add(&file(
        &i18n("Profile file"),
        g.stem()
            .map_or_else(
                || bigame_core::profiles::user_dir().join(format!("{named}.conf")),
                bigame_core::profiles::resolve_path,
            )
            .display()
            .to_string(),
        "text-x-generic-symbolic",
        &i18n(
            "falcond's profile for this game: performance mode, the scheduler, 3D V-Cache and whether Gamescope wraps it. It is root's file, so Big Game Mode writes it through its privileged helper, which may ask for your password, and falcond reloads it.",
        ),
    ));
    group.add(&file(
        &i18n("This game's settings"),
        bigame_core::game_settings::dir()
            .join(format!("{named}.toml"))
            .to_string_lossy()
            .into_owned(),
        "folder-symbolic",
        &i18n(
            "Big Game Mode's own choices for this game — its launch settings, MangoHud and AI Graphics — kept in your configuration, with no password. What Big Game Mode wrote into Steam's launch options or Heroic's settings is recorded there, so it changes or removes exactly that.",
        ),
    ));
    if reach == ui::Reach::Steam && !process.is_empty() {
        let row = file(
            &i18n("Steam launch options"),
            i18n("Reading…"),
            "utilities-terminal-symbolic",
            &i18n(
                "What Steam gives this game when it starts it. When you save, Big Game Mode puts its Gamescope wrapper and its variables here (with Steam closed) and takes out only what it put there; the rest is yours.",
            ),
        );
        group.add(&row);
        let process = process.to_owned();
        glib::spawn_future_local(async move {
            let options = gio::spawn_blocking(move || {
                bigame_core::steam_gamescope::current_options(&process)
            })
            .await
            .ok()
            .flatten();
            row.set_subtitle(&options.unwrap_or_else(|| i18n("none")));
        });
    }
    if matches!(reach, ui::Reach::Heroic { .. }) && !process.is_empty() {
        let row = file(
            &i18n("Heroic's settings for this game"),
            i18n("Reading…"),
            "text-x-generic-symbolic",
            &i18n(
                "The file Heroic keeps this game's settings in. When you save, Big Game Mode writes the game's own Gamescope, Wine FSR and vkBasalt there (with Heroic closed, after keeping a copy of your file) and later takes out only what it wrote; the rest is yours.",
            ),
        );
        group.add(&row);
        let process = process.to_owned();
        glib::spawn_future_local(async move {
            let files = gio::spawn_blocking(move || {
                bigame_core::heroic_launch::targets(&process)
                    .iter()
                    .map(|t| t.file().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .await
            .unwrap_or_default();
            row.set_subtitle(&if files.is_empty() {
                i18n("none")
            } else {
                files
            });
        });
    }
    group
}

/// Export, for the profile in file `stem`.
fn export_button(stem: &str) -> gtk4::Button {
    let export_btn = gtk4::Button::builder()
        .icon_name("document-save-as-symbolic")
        .tooltip_text(i18n("Export Profile"))
        .build();
    export_btn.update_property(&[gtk4::accessible::Property::Label(&i18n("Export Profile"))]);
    let export_name = stem.to_owned();
    export_btn.connect_clicked(move |btn| {
        let dialog = gtk4::FileDialog::builder()
            .title(i18n("Export Profile"))
            .initial_name(format!("{export_name}.conf"))
            .build();
        let btn_ref = btn.clone();
        let name = export_name.clone();
        let win = btn.root().and_downcast::<gtk4::Window>();
        dialog.save(win.as_ref(), gio::Cancellable::NONE, move |result| {
            if let Some(path) = result.ok().and_then(|f| f.path()) {
                match bigame_core::profiles::export(&name, &path) {
                    Ok(()) => toast::show(&btn_ref, &i18n("Profile exported")),
                    Err(e) => toast::show(
                        &btn_ref,
                        &i18n("Export failed: %s").replace("%s", &error_text(&e)),
                    ),
                }
            }
        });
    });
    export_btn
}

/// Delete, for the user's profile in file `stem`, for `process`, that `page`
/// shows. No "activate" beside it: falcond applies a game's profile by itself
/// when the game's process starts.
fn delete_button(
    page: &adw::NavigationPage,
    stem: &str,
    process: &str,
    title: &str,
) -> gtk4::Button {
    let delete_btn = gtk4::Button::builder()
        .icon_name("user-trash-symbolic")
        .tooltip_text(i18n("Delete Profile"))
        .css_classes(["destructive-action"])
        .build();
    delete_btn.update_property(&[gtk4::accessible::Property::Label(&i18n("Delete Profile"))]);
    let page = page.downgrade();
    let (stem, process, title) = (stem.to_owned(), process.to_owned(), title.to_owned());
    delete_btn.connect_clicked(move |btn| {
        let Some(nav) = page.upgrade().and_then(|page| nav_of(&page)) else {
            return;
        };
        let (page, btn) = (page.clone(), btn.clone());
        let (stem, process, title) = (stem.clone(), process.clone(), title.clone());
        btn.set_sensitive(false);
        glib::spawn_future_local(async move {
            if delete_profile(&nav, stem, process, &title).await {
                if nav.visible_page() == page.upgrade() {
                    nav.pop();
                }
            } else {
                btn.set_sensitive(true);
            }
        });
    });
    delete_btn
}

/// Delete the user's profile in file `stem`, for `process`, once the person
/// agrees, and say what happened over `nav`. Returns whether it is gone.
async fn delete_profile(
    nav: &adw::NavigationView,
    stem: String,
    process: String,
    title: &str,
) -> bool {
    let shipped = gio::spawn_blocking(move || bigame_core::profiles::shipped(&process))
        .await
        .unwrap_or(false);
    let mut body =
        i18n("The profile for %s will be removed. This cannot be undone.").replace("%s", title);
    if shipped {
        body.push(' ');
        body.push_str(&i18n(
            "falcond's own profile for this game applies in its place.",
        ));
    }
    let dialog = adw::AlertDialog::new(Some(&i18n("Delete this profile?")), Some(&body));
    dialog.add_response("cancel", &i18n("Cancel"));
    dialog.add_response("delete", &i18n("Delete"));
    dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    if dialog.choose_future(nav).await != "delete" {
        return false;
    }
    // The helper's D-Bus call waits for Polkit's password: off the main
    // thread, or the window freezes until it is typed.
    match gio::spawn_blocking(move || bigame_core::profiles::delete(&stem)).await {
        Ok(Ok(deleted)) => {
            report_deleted(nav, &deleted);
            true
        }
        Ok(Err(e)) => {
            toast::show(
                nav,
                &i18n("Could not delete profile: %s").replace("%s", &error_text(&e)),
            );
            false
        }
        Err(_) => {
            toast::show(nav, &i18n("Could not delete profile"));
            false
        }
    }
}

/// A deleted profile, as far as it went: the launchers that were open keep
/// the launch options they read at start-up and would write them back, so the
/// person is told to close them rather than told it is all done.
fn report_deleted(anchor: &impl IsA<gtk4::Widget>, deleted: &bigame_core::profiles::Deleted) {
    if deleted.complete() {
        toast::show(anchor, &i18n("Profile deleted"));
        return;
    }
    let details = ui::left_in_launchers(deleted);
    toast::error(anchor, &i18n("Profile deleted"), &details.join("\n\n"));
}

/// Scan the machine off the main thread and show the result.
///
/// One scan at a time: a request made while one runs is honoured once it
/// finishes, so a burst of requests (import, then map) costs two scans, not
/// a pile-up. What is on screen is replaced only when the library changed.
fn refresh_library(view: &Rc<LibraryView>) {
    {
        let mut scanning = view.scanning.borrow_mut();
        if scanning.0 {
            scanning.1 = true;
            return;
        }
        scanning.0 = true;
    }
    // A discreet sign of work in the button that asks for it.
    view.refresh_btn.set_child(Some(&adw::Spinner::new()));
    view.refresh_btn.set_sensitive(false);

    let view = Rc::clone(view);
    glib::spawn_future_local(async move {
        let (scanned, beyond) = gio::spawn_blocking(|| {
            (
                Shown {
                    library: bigame_core::library::scan(),
                    ai_installed: bigame_core::graphics::installed_processes(
                        &bigame_core::graphics::state_dir(),
                    ),
                    advanced: crate::settings::load().advanced_mode,
                },
                bigame_core::profiles::beyond_falcond_limit(&bigame_core::profiles::index()),
            )
        })
        .await
        .unwrap_or_default();
        view.show_limit(beyond);
        if view.shown.borrow().as_ref() != Some(&scanned) {
            *view.shown.borrow_mut() = Some(scanned.clone());
            show_library(&view, &scanned);
        }
        view.refresh_btn.set_icon_name("view-refresh-symbolic");
        view.refresh_btn.set_sensitive(true);
        let again = {
            let mut scanning = view.scanning.borrow_mut();
            scanning.0 = false;
            std::mem::take(&mut scanning.1)
        };
        if again {
            refresh_library(&view);
        }
    });
}

/// Put what was scanned on screen, in one pass, so the change is one frame.
fn show_library(view: &Rc<LibraryView>, scanned: &Shown) {
    let library = &scanned.library;
    while let Some(child) = view.grid.first_child() {
        view.grid.remove(&child);
    }
    let entries: Vec<game_card::Entry> = library
        .games
        .iter()
        .map(|e| card_entry(e, &scanned.ai_installed))
        .collect();
    view.entries.borrow_mut().clone_from(&entries);
    view.set_sources(&entries);
    view.show_source_filter(scanned.advanced);
    let mut cards = Vec::with_capacity(entries.len());
    for (index, entry) in entries.into_iter().enumerate() {
        let nav_activate = view.nav.clone();
        let nav_menu = view.nav.clone();
        // Weak: the cards belong to the view, and the view must not be kept
        // alive by its own cards.
        let library = Rc::downgrade(view);
        let play: Option<game_card::Play> =
            (!scanned.advanced && entry.launch.is_some()).then(|| {
                let anchor = view.grid.clone().upcast::<gtk4::Widget>();
                Rc::new(move |entry: &game_card::Entry| launch_game(entry, &anchor))
                    as game_card::Play
            });
        let card = game_card::build(
            &entry,
            play,
            move |entry| open_profile(entry, &nav_activate),
            move |entry, anchor| show_card_menu(entry, anchor, &nav_menu, &library),
        );
        card.cell.set_widget_name(&index.to_string());
        view.grid.insert(&card.cell, -1);
        cards.push(card);
    }
    *view.cards.borrow_mut() = cards;
    view.show_running(crate::game_watch::current().as_ref());
    view.show_game_info();
    view.request_game_info();

    for row in view.other_rows.borrow_mut().drain(..) {
        view.others.remove(&row);
    }
    let others = &library.unmatched_profiles;
    view.others_group.set_visible(!others.is_empty());
    view.others.set_title(&ni18n(
        "%n profile without an installed game",
        "%n profiles without an installed game",
        others.len(),
    ));
    for profile in others {
        let row = adw::ActionRow::builder()
            .title(&profile.name)
            .subtitle(i18n("Custom profile"))
            .use_markup(false)
            .activatable(true)
            .build();
        row.add_suffix(&gtk4::Image::from_icon_name("go-next-symbolic"));
        let nav = view.nav.clone();
        let stem = profile.stem.clone();
        row.connect_activated(move |_| nav.push(&build_detail_page(&stem, None)));
        view.others.add_row(&row);
        view.other_rows.borrow_mut().push(row);
    }
}

/// The Linux filter's choices, in [`linux_matches`]'s order.
fn linux_filter_labels() -> Vec<String> {
    use bigame_core::game_info::protondb::Tier;
    let mut v = vec![i18n("Any compatibility")];
    v.extend(
        [
            Tier::Native,
            Tier::Platinum,
            Tier::Gold,
            Tier::Silver,
            Tier::Bronze,
            Tier::Borked,
        ]
        .map(|t| t.name().to_owned()),
    );
    v.push(i18n("Compatibility unknown"));
    v
}

/// Whether `info` passes the Linux filter's choice `selected`.
fn linux_matches(selected: u32, info: &bigame_core::game_info::Info) -> bool {
    use bigame_core::game_info::protondb::Tier;
    const TIERS: [Tier; 6] = [
        Tier::Native,
        Tier::Platinum,
        Tier::Gold,
        Tier::Silver,
        Tier::Bronze,
        Tier::Borked,
    ];
    let tier = crate::widgets::game_info_tags::shown_tier(info);
    match selected {
        0 | gtk4::INVALID_LIST_POSITION => true,
        7 => tier.is_none(),
        i => TIERS.get(i as usize - 1).is_some_and(|t| Some(*t) == tier),
    }
}

/// The anti-cheat filter's choices, in [`anticheat_matches`]'s order.
fn anticheat_filter_labels() -> Vec<String> {
    use bigame_core::game_info::anticheat::Status;
    let mut v = vec![i18n("Any anti-cheat status")];
    v.extend(
        [
            Status::Supported,
            Status::Running,
            Status::Planned,
            Status::Broken,
            Status::Denied,
        ]
        .map(|s| s.name().to_owned()),
    );
    v.push(i18n("Not listed"));
    v
}

/// Whether `info` passes the anti-cheat filter's choice `selected`.
fn anticheat_matches(selected: u32, info: &bigame_core::game_info::Info) -> bool {
    use bigame_core::game_info::AntiCheat;
    use bigame_core::game_info::anticheat::Status;
    const STATUSES: [Status; 5] = [
        Status::Supported,
        Status::Running,
        Status::Planned,
        Status::Broken,
        Status::Denied,
    ];
    let status = match &info.anticheat {
        AntiCheat::Listed { game, .. } => Some(game.status),
        _ => None,
    };
    match selected {
        0 | gtk4::INVALID_LIST_POSITION => true,
        6 => status.is_none(),
        i => STATUSES
            .get(i as usize - 1)
            .is_some_and(|s| Some(*s) == status),
    }
}

/// The orders the library can be shown in, in [`compare`]'s order.
fn sort_labels() -> Vec<String> {
    vec![
        i18n("Sort by name"),
        i18n("Sort by compatibility"),
        i18n("Sort by players now"),
    ]
}

/// The order of two cards under the sort `selected`: by name, or by what
/// the sources say (best first, what is not known last), then by name.
fn compare(selected: u32, a: &game_card::Entry, b: &game_card::Entry) -> std::cmp::Ordering {
    let by_name = || a.title.to_lowercase().cmp(&b.title.to_lowercase());
    let snap = crate::game_info::snapshot();
    let now = bigame_core::unix_now();
    let (ia, ib) = (snap.info(&a.game, now), snap.info(&b.game, now));
    let key = match selected {
        1 => {
            let tier =
                |i: &bigame_core::game_info::Info| crate::widgets::game_info_tags::shown_tier(i);
            tier(&ib).cmp(&tier(&ia))
        }
        2 => {
            let count = |i: &bigame_core::game_info::Info| {
                i.players.as_ref().and_then(|p| p.now).map(|n| n.0)
            };
            count(&ib).cmp(&count(&ia))
        }
        _ => std::cmp::Ordering::Equal,
    };
    key.then_with(by_name)
}

/// A library entry as its card shows it.
fn card_entry(
    entry: &bigame_core::library::Entry,
    ai_installed: &HashSet<String>,
) -> game_card::Entry {
    let game = &entry.game;
    let key = entry.key().to_owned();
    game_card::Entry {
        title: game.name.clone(),
        source: source_label(game.source),
        cover: game.cover.clone(),
        icon: game.icon.clone(),
        has_profile: entry.profile.is_some(),
        system_profile: entry.profile.as_ref().is_some_and(|p| p.system),
        profile_stem: entry.profile.as_ref().map(|p| p.stem.clone()),
        launch_command: game.launch_command.clone(),
        key_is_verified: game.has_real_executable(),
        target: game
            .install_path
            .clone()
            .map(|root| bigame_core::graphics::Target {
                name: game.name.clone(),
                process: key.clone(),
                app_id: game.app_id.clone(),
                install_root: root,
            }),
        launch: launch_command(game),
        heroic: match &game.launcher {
            Some(r @ bigame_core::games::LauncherRef::Heroic { .. }) => {
                Some(r.flatpak_id().is_some())
            }
            _ => None,
        },
        ai_installed: ai_installed.contains(&key.to_lowercase()),
        game: bigame_core::game_info::GameRef::of(game),
        key,
    }
}

/// How a game is started from here: one with a native executable by
/// Big Game Mode itself, with its launch settings; a Steam title, and any other
/// game its launcher records, by that launcher (`steam -applaunch <id>`,
/// Heroic's `heroic://launch` link, `lutris:rungame/<slug>`, `flatpak run
/// <id>`). `None` when there is neither, rather than guessing a program name
/// and running whatever the PATH resolves it to.
fn launch_command(game: &bigame_core::games::DetectedGame) -> Option<game_card::Launch> {
    if game.source != bigame_core::games::Source::Steam
        && let Some((program, args)) = game.launch_command.as_ref().and_then(|c| c.split_first())
    {
        return Some(game_card::Launch::Direct(program.clone(), args.to_vec()));
    }
    bigame_core::launchers::Start::for_game(game).map(game_card::Launch::Through)
}

/// Start `entry`'s game: with Big Game Mode's launch settings (Gamescope, Wine
/// FSR, vkBasalt, frame generation) on top of its profile when Big Game Mode
/// starts it, or through its launcher.
///
/// A game whose anti-cheat refuses Wine and Proton is said to stop before
/// it starts, first (Battlefield 6's EA Javelin opened only an error window
/// on the reference desktop): its folder is read off the main thread, and
/// the game starts anyway only when asked.
fn launch_game(entry: &game_card::Entry, anchor: &gtk4::Widget) {
    let (entry, anchor) = (entry.clone(), anchor.clone());
    glib::spawn_future_local(async move {
        let refused = match entry.target.clone() {
            Some(target) => gio::spawn_blocking(move || {
                bigame_core::graphics::scan::refuses_linux(
                    &target.install_root,
                    Some(&target.process),
                )
            })
            .await
            .ok()
            .flatten(),
            None => None,
        };
        // Or the community list says its maker denies Linux: a list says
        // so for games whose folder shows no marker.
        let refused = refused.or_else(|| {
            let info = crate::game_info::snapshot().info(&entry.game, bigame_core::unix_now());
            match info.anticheat {
                bigame_core::game_info::AntiCheat::Listed { game, .. }
                    if game.status == bigame_core::game_info::anticheat::Status::Denied =>
                {
                    Some(if game.anticheats.is_empty() {
                        i18n("Anti-cheat")
                    } else {
                        game.anticheats.join(", ")
                    })
                }
                _ => None,
            }
        });
        let Some(anti_cheat) = refused else {
            start_game(&entry, &anchor);
            return;
        };
        tracing::info!(game = %entry.title, %anti_cheat, "the game's anti-cheat refuses Linux");
        let dialog = adw::AlertDialog::builder()
            .heading(i18n("%s does not run on Linux").replace("%s", &entry.title))
            .body(
                i18n(
                    "Its anti-cheat, %s, refuses Wine and Proton on purpose: it stops the game before it starts. No setting in Big Game Mode, Proton or Steam changes that, and getting around it can get the account banned.",
                )
                .replace("%s", &anti_cheat),
            )
            .build();
        dialog.add_response("cancel", &i18n("Cancel"));
        dialog.add_response("start", &i18n("Start anyway"));
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        let (entry, anchor2) = (entry.clone(), anchor.clone());
        dialog.connect_response(None, move |_, response| {
            if response == "start" {
                start_game(&entry, &anchor2);
            }
        });
        dialog.present(Some(&anchor));
    });
}

fn start_game(entry: &game_card::Entry, anchor: &gtk4::Widget) {
    match entry.launch.clone() {
        Some(game_card::Launch::Direct(program, args)) => {
            let command = std::iter::once(program).chain(args).collect();
            launch_directly(entry, command, anchor);
        }
        Some(game_card::Launch::Through(start)) => launch_through(entry, start, anchor),
        None => {}
    }
}

/// Start a game Big Game Mode runs itself, its launch settings around it.
fn launch_directly(entry: &game_card::Entry, command: Vec<String>, anchor: &gtk4::Widget) {
    let exe = entry.key.clone();
    let title = entry.title.clone();
    let anchor = anchor.clone();
    glib::spawn_future_local(async move {
        let exe_for_launch = exe.clone();
        let title_for_log = title.clone();
        let result = gio::spawn_blocking(move || {
            tracing::info!(
                game = %title_for_log,
                profile = %exe_for_launch,
                launch_command = ?command,
                "launch requested from Games"
            );
            bigame_core::launcher::LaunchPlan::for_process(&command, &exe_for_launch)
                .context("empty launch command")?
                .spawn()
                .map(|mut child| {
                    // Reaped off the UI thread: a dropped handle would leave an
                    // exited Gamescope a zombie for the life of the UI, and a
                    // zombie still matches "is it running".
                    std::thread::spawn(move || {
                        let _ = child.wait();
                    });
                })
        })
        .await;
        match result {
            Ok(Ok(())) => {
                tracing::info!(game = %title, "launch succeeded");
                toast::show(
                    &anchor,
                    &i18n("%s started with Big Game Mode's launch settings").replace("%s", &title),
                );
            }
            Ok(Err(e)) => launch_failed(&anchor, &title, &error_text(&e)),
            Err(_) => launch_failed(&anchor, &title, ""),
        }
    });
}

/// Ask a game's launcher to start it. The launcher starts the game in its
/// own process tree: falcond's profile reaches the game — while Turbo is on
/// — but nothing Big Game Mode wraps a game with does, and the toast says both
/// rather than promising the launch settings.
fn launch_through(
    entry: &game_card::Entry,
    start: bigame_core::launchers::Start,
    anchor: &gtk4::Widget,
) {
    let title = entry.title.clone();
    let anchor = anchor.clone();
    glib::spawn_future_local(async move {
        let by = start.by;
        tracing::info!(game = %title, launcher = by, argv = ?start.argv, "launch through the launcher requested from Games");
        let result = gio::spawn_blocking(move || {
            let unit = bigame_core::turbo::read_backend();
            let falcond = unit
                .as_ref()
                .is_some_and(bigame_core::turbo::backend_governs);
            let turbo_on = unit.as_ref().is_some_and(bigame_core::turbo::is_on);
            start.spawn().map(|()| (falcond, turbo_on))
        })
        .await;
        match result {
            Ok(Ok((falcond, turbo_on))) => {
                tracing::info!(game = %title, launcher = by, falcond, turbo_on, "launcher asked to start the game");
                let text = if !falcond {
                    i18n(
                        "Asked %l to start %s. Per-game profiles are unavailable on this computer.",
                    )
                } else if !turbo_on {
                    i18n(
                        "Asked %l to start %s. Turbo is off, so its profile does not apply until Turbo is switched on in Home.",
                    )
                } else if by == "Steam" {
                    i18n(
                        "Asked Steam to start %s. Its profile applies; the launch settings reach a Steam game only through Steam's launch options.",
                    )
                } else if by == "Heroic" {
                    i18n(
                        "Asked Heroic to start %s. Its profile applies; the game's own launch settings reach it only through its settings in Heroic, written when its profile is saved.",
                    )
                } else {
                    i18n(
                        "Asked %l to start %s. Its profile applies; Big Game Mode's launch settings do not reach a game its launcher starts.",
                    )
                };
                toast::show(&anchor, &text.replace("%l", by).replace("%s", &title));
            }
            Ok(Err(e)) => launch_failed(&anchor, &title, &error_text(&e)),
            Err(_) => launch_failed(&anchor, &title, ""),
        }
    });
}

/// Say a launch failed, and why.
fn launch_failed(anchor: &gtk4::Widget, title: &str, why: &str) {
    tracing::error!(game = %title, error = %why, "launch failed");
    toast::show(
        anchor,
        &i18n("Could not start %t: %e")
            .replace("%t", title)
            .replace("%e", why),
    );
}

/// Open a card's profile: the existing file for editing, or a new profile
/// keyed on the game's real process name, so falcond can match it.
fn open_profile(entry: &game_card::Entry, nav: &adw::NavigationView) {
    match &entry.profile_stem {
        Some(stem) => nav.push(&build_detail_page(stem, Some(entry.clone()))),
        None => nav.push(&build_new_page(&entry.key, Some(entry.clone()))),
    }
}

/// Where a game came from, for display: launchers by their names, a game from
/// the application menu in the user's language.
pub(crate) fn source_label(source: bigame_core::games::Source) -> String {
    match source {
        bigame_core::games::Source::Native => i18n("Application menu"),
        other => other.label().to_owned(),
    }
}

/// Overflow menu for one card.
#[expect(
    clippy::too_many_lines,
    reason = "one action per entry, built where the menu is; splitting them would separate an item from what it does"
)]
fn show_card_menu(
    entry: &game_card::Entry,
    anchor: &gtk4::Widget,
    nav: &adw::NavigationView,
    library: &std::rc::Weak<LibraryView>,
) {
    // What the card shows changed: the library is read again.
    let rescan = {
        let library = library.clone();
        move || {
            if let Some(view) = library.upgrade() {
                refresh_library(&view);
            }
        }
    };
    // Only what applies to this game, in the order a person needs it:
    // start it, set it up, look inside it, measure it, undo.
    let menu = gio::Menu::new();
    if entry.launch.is_some() {
        menu.append(Some(&i18n("Launch (Turbo)")), Some("card.launch"));
    }
    if entry.has_profile {
        menu.append(Some(&i18n("Edit profile")), Some("card.edit"));
    } else {
        menu.append(Some(&i18n("Create with Wizard")), Some("card.wizard"));
        menu.append(Some(&i18n("Create profile")), Some("card.edit"));
    }
    if entry.target.is_some() {
        menu.append(Some(&i18n("AI Graphics…")), Some("card.ai"));
    }
    // Measuring needs a handle on the game's own process, which only exists
    // for games that start without a launcher.
    if entry.launch_command.is_some() {
        menu.append(Some(&i18n("Measure in this game")), Some("card.measure"));
    }
    if entry.ai_installed {
        menu.append(
            Some(&i18n("Restore the game's graphics")),
            Some("card.restore"),
        );
    }
    if entry.has_profile && !entry.system_profile {
        menu.append(Some(&i18n("Delete profile")), Some("card.delete"));
    }

    let group = gio::SimpleActionGroup::new();

    if entry.launch.is_some() {
        let launch = gio::SimpleAction::new("launch", None);
        let entry = entry.clone();
        let anchor = anchor.clone();
        launch.set_enabled(!crate::game_watch::current().is_some_and(|g| entry.is(&g)));
        launch.connect_activate(move |_, _| launch_game(&entry, &anchor));
        group.add_action(&launch);
    }

    if !entry.has_profile {
        let wizard = gio::SimpleAction::new("wizard", None);
        let (key, native) = (entry.key.clone(), entry.game.linux_build);
        let anchor = anchor.clone();
        let rescan = rescan.clone();
        wizard.connect_activate(move |_, _| {
            crate::views::profile_wizard::open_with_suggested_name(
                &anchor,
                &key,
                native,
                rescan.clone(),
            );
        });
        group.add_action(&wizard);
    }

    if let Some(target) = entry.target.clone().filter(|_| entry.ai_installed) {
        thread_local! {
            /// Games whose Restore runs now. The menu and its actions are
            /// made anew each time it opens, so an action's own state would
            /// not keep a second Restore from starting beside the first.
            static RESTORING: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
        }
        let key = target.key();
        let restore = gio::SimpleAction::new("restore", None);
        restore.set_enabled(!RESTORING.with_borrow(|r| r.contains(&key)));
        let anchor = anchor.clone();
        let rescan = rescan.clone();
        restore.connect_activate(move |action, _| {
            if !RESTORING.with_borrow_mut(|r| r.insert(key.clone())) {
                return;
            }
            action.set_enabled(false);
            let action = action.clone();
            let key = key.clone();
            let anchor = anchor.clone();
            let target = target.clone();
            let rescan = rescan.clone();
            glib::spawn_future_local(async move {
                use crate::views::ai_graphics::{Over, ask_about_changed, restoration_text};
                let _busy = crate::app::Busy::hold();
                let changed = ask_about_changed(&anchor, &target, Over::Restore).await;
                if let Some(changed) = changed {
                    // The page's Restore: Big Game Mode's Wine FSR switch goes
                    // too, and what was left alone is said, not a success.
                    let restore = move || bigame_core::graphics::restore(&target, changed);
                    let result = gio::spawn_blocking(restore).await;
                    let is_done = matches!(&result, Ok(Ok(done)) if done.is_complete());
                    let text = restoration_text(result);
                    if !is_done {
                        tracing::warn!(target: "graphics", why = text, "a Restore did not go through");
                        crate::app::stay_open();
                    }
                    if let Some(overlay) = toast::overlay_for(&anchor, &text) {
                        overlay.add_toast(toast::result(&overlay, &text));
                    }
                    rescan();
                }
                RESTORING.with_borrow_mut(|r| r.remove(&key));
                action.set_enabled(true);
            });
        });
        group.add_action(&restore);
    }

    if let Some(command) = entry.launch_command.clone() {
        let measure = gio::SimpleAction::new("measure", None);
        let title = entry.title.clone();
        let process = entry.key.clone();
        let anchor = anchor.clone();
        measure.connect_activate(move |_, _| {
            crate::views::measure_dialog::present(&anchor, &title, &process, &command);
        });
        group.add_action(&measure);
    }

    if let Some(target) = entry.target.clone() {
        let ai = gio::SimpleAction::new("ai", None);
        let anchor = anchor.clone();
        ai.connect_activate(move |_, _| {
            crate::views::ai_graphics::open(&anchor, target.clone(), None);
        });
        group.add_action(&ai);
    }

    let edit = gio::SimpleAction::new("edit", None);
    {
        let nav = nav.clone();
        let entry = entry.clone();
        edit.connect_activate(move |_, _| open_profile(&entry, &nav));
    }
    group.add_action(&edit);

    if let Some(stem) = entry.profile_stem.clone().filter(|_| !entry.system_profile) {
        let delete = gio::SimpleAction::new("delete", None);
        let (entry, nav) = (entry.clone(), nav.clone());
        delete.connect_activate(move |_, _| {
            let (nav, stem, entry, rescan) =
                (nav.clone(), stem.clone(), entry.clone(), rescan.clone());
            glib::spawn_future_local(async move {
                if delete_profile(&nav, stem, entry.key, &entry.title).await {
                    rescan();
                }
            });
        });
        group.add_action(&delete);
    }

    let popover = gtk4::PopoverMenu::from_model(Some(&menu));
    popover.set_parent(anchor);
    popover.insert_action_group("card", Some(&group));
    // `closed` is emitted before the chosen item's action is activated;
    // unparenting right away would detach the popover — and the "card"
    // actions inserted on it — first, so no item would do anything. Let the
    // activation run, then unparent.
    popover.connect_closed(|p| {
        let p = p.clone();
        glib::idle_add_local_once(move || p.unparent());
    });
    popover.popup();
}

#[cfg(test)]
mod tests {
    use super::*;
    use bigame_core::game_info::anticheat::{Game, Match, Status};
    use bigame_core::game_info::protondb::{Rating, Summary, Tier};
    use bigame_core::game_info::{AntiCheat, Info, Linux};

    fn info(linux: Linux, anticheat: AntiCheat) -> Info {
        Info {
            steam: Some(1),
            steam_version: None,
            linux,
            anticheat,
            anticheat_at: None,
            players: None,
        }
    }

    fn rated(tier: Option<Tier>) -> Linux {
        Linux::Rating {
            rating: Rating::Summary(Summary {
                tier,
                trending: None,
                best: None,
                reports: 10,
                confidence: None,
            }),
            at: 0,
            stale: false,
        }
    }

    fn listed(status: Status) -> AntiCheat {
        AntiCheat::Listed {
            game: Box::new(Game {
                name: "X".into(),
                slug: "x".into(),
                status,
                anticheats: vec!["Easy Anti-Cheat".into()],
                notes: Vec::new(),
                updates: Vec::new(),
                reference: None,
                changed: None,
                steam: Some(1),
            }),
            how: Match::SteamId,
        }
    }

    #[test]
    fn the_linux_filter_picks_each_rating_and_what_is_not_known() {
        let gold = info(rated(Some(Tier::Gold)), AntiCheat::NotListed);
        let native = info(Linux::Native, AntiCheat::NotListed);
        let pending = info(rated(None), AntiCheat::NotListed);
        let other = info(Linux::NoSteamId, AntiCheat::NotListed);
        assert!(linux_matches(0, &gold) && linux_matches(0, &other));
        assert!(linux_matches(1, &native) && !linux_matches(1, &gold));
        // A Linux build from another launcher is Native too.
        let build = info(Linux::LinuxBuild, AntiCheat::NotListed);
        assert!(linux_matches(1, &build) && !linux_matches(7, &build));
        assert!(linux_matches(3, &gold) && !linux_matches(2, &gold));
        // Unknown: not rated, or not a Steam game; never "Borked".
        assert!(linux_matches(7, &pending) && linux_matches(7, &other));
        assert!(!linux_matches(6, &pending));
        assert_eq!(linux_filter_labels().len(), 8);
    }

    #[test]
    fn the_anti_cheat_filter_picks_each_status_and_what_is_not_listed() {
        let denied = info(Linux::NotFetched, listed(Status::Denied));
        let none = info(Linux::NotFetched, AntiCheat::NotListed);
        let unavailable = info(Linux::NotFetched, AntiCheat::Unavailable);
        assert!(anticheat_matches(5, &denied) && !anticheat_matches(1, &denied));
        assert!(anticheat_matches(6, &none) && anticheat_matches(6, &unavailable));
        assert!(!anticheat_matches(6, &denied));
        assert_eq!(anticheat_filter_labels().len(), 7);
    }
}
