//! Main application window with `AdwNavigationSplitView` sidebar navigation.
//!
//! Six pages, in the order a person uses them: Home (Turbo and the game
//! being played), Games (the library and each game's profile),
//! Optimization (what would help, the general configuration, what is in
//! force, the network and the programs beside the game), Telemetry (the
//! live charts), Records (the Turbo report, the games that crashed, the
//! logs) and Settings. Optimization and Records are pages of tabs; simple
//! mode hides their advanced tabs (Tuning, Details, Logs).
//!
//! A place is a page, or a page and one of its tabs: `optimization/tuning`.
//! `win.go` opens one, from anywhere in the window.

use adw::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;
use std::rc::Rc;

use bigame_core::tuning_defaults::{self, Restored};

use crate::i18n::{error_text, i18n};
use crate::settings;
use crate::views;
use crate::widgets;
use crate::widgets::booster_button::State;

/// The pages, by stack name. A saved page name from an older version
/// maps to where its content went ([`migrate_tab`]).
pub const PAGES: [&str; 6] = [
    "home",
    "games",
    "optimization",
    "telemetry",
    "records",
    "settings",
];

/// Open a place (`page` or `page/tab`).
type Go = Rc<dyn Fn(&str)>;

/// Where a saved place (`page` or `page/tab`), from this version or an
/// earlier one, leads now: the page, and the tab when it names one.
#[must_use]
pub fn migrate_tab(name: &str) -> (&'static str, Option<&'static str>) {
    let (page, tab) = name.split_once('/').unwrap_or((name, ""));
    let tab_of = |tabs: &[&'static str]| tabs.iter().copied().find(|t| *t == tab);
    match page {
        // Before 3.0.0 each of these was a page of its own.
        "profiles" => ("games", None),
        "tuning" | "video" => ("optimization", Some("tuning")),
        "dashboard" | "benchmark" | "diagnostics" => ("optimization", Some("details")),
        "logs" => ("records", Some("logs")),
        "report" => ("records", Some("reports")),
        "optimization" => ("optimization", tab_of(&views::optimization::TABS)),
        "records" => ("records", tab_of(&views::records::TABS)),
        other => (
            PAGES
                .iter()
                .copied()
                .find(|p| *p == other)
                .unwrap_or("home"),
            None,
        ),
    }
}

/// The help for a place: its page's, or its tab's when the tab has its own.
#[must_use]
pub fn help_key(page: &str, tab: &str) -> String {
    match (page, tab) {
        ("optimization", "tuning" | "details") | ("records", "logs" | "crashes") => tab.to_owned(),
        ("records", _) => "report".to_owned(),
        _ => page.to_owned(),
    }
}

/// Keep the size of `window`, and whether it is maximized, for the next start.
pub fn save_geometry(window: &adw::ApplicationWindow) {
    let mut s = settings::load();
    s.maximized = window.is_maximized();
    if !window.is_maximized() {
        let (width, height) = (window.width(), window.height());
        if width > 0 {
            s.window_width = width;
        }
        if height > 0 {
            s.window_height = height;
        }
    }
    settings::save(&s);
}

/// Build the main application window.
///
/// Layout: `AdwNavigationSplitView` with a persistent sidebar (navigation list)
/// + content area (`AdwViewStack` driven by sidebar selection).
///
/// On narrow screens the split view collapses to show one pane at a time.
#[expect(clippy::too_many_lines, reason = "one view, built top to bottom")]
pub fn build(
    app: &adw::Application,
) -> (
    adw::ApplicationWindow,
    Rc<crate::widgets::error_indicator::ErrorIndicator>,
) {
    let error_indicator = Rc::new(crate::widgets::error_indicator::ErrorIndicator::new());
    // ── View stack (content driven by sidebar) ───────────────────────
    let view_stack = adw::ViewStack::new();

    let page_title = adw::WindowTitle::new(&i18n("Home"), "");

    // Records is built first: Home shows its Turbo report there.
    let records = views::records::Records::build();
    let optimization = views::optimization::Optimization::build();
    // A Turbo report is kept in Records, and shown there when asked.
    let show_report: views::home::ShowReport = {
        let stack = view_stack.clone();
        let records = Rc::clone(&records);
        Rc::new(move |report, open| {
            records.show_report(report, open);
            if open {
                stack.set_visible_child_name("records");
            }
        })
    };

    // A launcher opened before a Turbo change is asked to reopen from the
    // top of the window, whichever page is shown.
    let launcher_notice = widgets::launcher_notice::LauncherNotice::new(app);

    let (home, turn_off) =
        views::home::build(app, Rc::clone(&show_report), Rc::clone(&launcher_notice));
    view_stack.add_named(&home, Some("home"));

    let games = views::profiles::build();
    view_stack.add_named(&games, Some("games"));

    view_stack.add_named(optimization.widget(), Some("optimization"));

    let telemetry = views::telemetry::build();
    view_stack.add_named(&telemetry, Some("telemetry"));

    view_stack.add_named(records.widget(), Some("records"));

    let settings_view = views::settings::build();
    view_stack.add_named(&settings_view, Some("settings"));

    // ── Content: header + view stack wrapped in toast overlay ────────
    let content_header = adw::HeaderBar::new();
    content_header.set_title_widget(Some(&page_title));

    // A game that closed with an error is said there too, under it.
    let crash_notice = widgets::crash_notice::CrashNotice::new();
    let notices = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    notices.append(launcher_notice.widget());
    notices.append(crash_notice.widget());

    let pages = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    view_stack.set_vexpand(true);
    pages.append(&notices);
    pages.append(&view_stack);

    let toast_overlay = adw::ToastOverlay::new();
    toast_overlay.set_child(Some(&pages));

    let content_view = adw::ToolbarView::new();
    content_view.add_top_bar(&content_header);
    content_view.set_content(Some(&toast_overlay));

    let content_page = adw::NavigationPage::builder()
        .title(crate::app::NAME)
        .child(&content_view)
        .build();

    // ── Sidebar: nav list (icon + label rows) ─────────────────────────
    let nav_items = [
        ("home", i18n("Home"), "go-home-symbolic"),
        ("games", i18n("Games"), "applications-games-symbolic"),
        ("optimization", i18n("Optimization"), "speedometer-symbolic"),
        ("telemetry", i18n("Telemetry"), "bigame-telemetry-symbolic"),
        ("records", i18n("Records"), "document-open-recent-symbolic"),
        ("settings", i18n("Settings"), "emblem-system-symbolic"),
    ];
    debug_assert_eq!(nav_items.len(), PAGES.len());

    let sidebar_list = gtk4::ListBox::new();
    sidebar_list.set_selection_mode(gtk4::SelectionMode::Single);
    sidebar_list.add_css_class("navigation-sidebar");
    // Tab leaves the list instead of opening every page on its way.
    if sidebar_list.has_property("tab-behavior", None) {
        sidebar_list.set_property("tab-behavior", gtk4::ListTabBehavior::Item); // GTK 4.18
    }

    for (id, label, icon) in &nav_items {
        let row = adw::ActionRow::new();
        row.set_activatable(true);
        row.set_widget_name(id);
        row.set_title(label.as_str());
        let img = gtk4::Image::from_icon_name(icon);
        img.set_pixel_size(16);
        row.add_prefix(&img);
        sidebar_list.append(&row);
    }

    // Select first row initially
    if let Some(row) = sidebar_list.row_at_index(0) {
        sidebar_list.select_row(Some(&row));
    }

    let sidebar_scroll = gtk4::ScrolledWindow::new();
    sidebar_scroll.set_child(Some(&sidebar_list));
    sidebar_scroll.set_vexpand(true);
    sidebar_scroll.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);

    let sidebar_header = adw::HeaderBar::new();
    let app_label = gtk4::Label::builder()
        .label(crate::app::NAME)
        .css_classes(["title"])
        .build();
    sidebar_header.set_title_widget(Some(&app_label));
    show_app_icon(&sidebar_header);

    let sidebar_view = adw::ToolbarView::new();
    sidebar_view.add_top_bar(&sidebar_header);
    sidebar_view.set_content(Some(&sidebar_scroll));

    let sidebar_page = adw::NavigationPage::builder()
        .title(crate::app::NAME)
        .child(&sidebar_view)
        .build();

    // ── Split view ────────────────────────────────────────────────────
    let nav_split = adw::NavigationSplitView::new();
    // Wide enough for the longest page name ("Configurações") on one line;
    // at libadwaita's 180 px default it broke with a hyphen in a narrow window.
    nav_split.set_min_sidebar_width(200.0);
    nav_split.set_sidebar(Some(&sidebar_page));
    nav_split.set_content(Some(&content_page));

    let saved = settings::load();

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title(crate::app::NAME)
        .default_width(saved.window_width)
        .default_height(saved.window_height)
        .width_request(440) // the narrowest every page fits
        .content(&nav_split)
        .build();
    // Too narrow for both, one pane at a time: the page, then the list.
    let narrow = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
        adw::BreakpointConditionLengthType::MaxWidth,
        700.0,
        adw::LengthUnit::Sp,
    ));
    narrow.add_setter(&nav_split, "collapsed", Some(&true.to_value()));
    window.add_breakpoint(narrow);
    nav_split.set_show_content(true);

    // A notice's buttons act at once on another program (reopen Steam or
    // Heroic, rewrite a game's launch options). When the window comes to
    // the front, the focus is never left on one of them: the keys a player
    // was pressing in a game the moment the window took the focus would
    // otherwise press it (seen on the reference desktop: Heroic "reopened"
    // three times by keys meant for The Callisto Protocol). Nor on Play or
    // Turbo, which would start the game again or put its changes back. They
    // stay a click, or a Tab, away.
    window.connect_is_active_notify(move |w| {
        if w.is_active()
            && gtk4::prelude::GtkWindowExt::focus(w).is_some_and(|f| {
                f.is_ancestor(&notices)
                    || w.visible_dialog().is_none()
                        && (f.has_css_class("suggested-action")
                            || f.has_css_class("booster-button"))
            })
        {
            gtk4::prelude::GtkWindowExt::set_focus(w, None::<&gtk4::Widget>);
        }
    });

    // ── Sidebar row selection → switch content + update title ─────────
    {
        let stack = view_stack.clone();
        let title = page_title.clone();
        sidebar_list.connect_row_selected(move |_, row| {
            let Some(row) = row else { return };
            let id = row.widget_name().to_string();
            stack.set_visible_child_name(&id);
            if let Some(ar) = row.downcast_ref::<adw::ActionRow>() {
                title.set_title(&ar.title());
            }
        });
        // Also for the page already chosen, reached with the Back button.
        let split = nav_split.clone();
        sidebar_list.connect_row_activated(move |_, _| split.set_show_content(true));
    }

    // ── Places: a page, or a page and one of its tabs ─────────────────
    let go: Go = {
        let stack = view_stack.clone();
        let (optimization, records) = (Rc::clone(&optimization), Rc::clone(&records));
        Rc::new(move |place| {
            let (page, tab) = migrate_tab(place);
            if let Some(tab) = tab {
                match page {
                    "optimization" => {
                        optimization.tabs().show(tab);
                    }
                    "records" => {
                        records.tabs().show(tab);
                    }
                    _ => {}
                }
            }
            stack.set_visible_child_name(page);
        })
    };
    // The page on screen and its tab, as a place to come back to.
    let current_place: Rc<dyn Fn() -> String> = {
        let stack = view_stack.clone();
        let (optimization, records) = (Rc::clone(&optimization), Rc::clone(&records));
        Rc::new(move || {
            let page = stack
                .visible_child_name()
                .map(|n| n.to_string())
                .unwrap_or_default();
            match page.as_str() {
                "optimization" => format!("{page}/{}", optimization.tabs().current()),
                "records" => format!("{page}/{}", records.tabs().current()),
                _ => page,
            }
        })
    };

    // ── The sidebar and the title follow the page ─────────────────────
    {
        let stack = view_stack.clone();
        let place = Rc::clone(&current_place);
        view_stack.connect_visible_child_name_notify(move |_| {
            let Some(name) = stack.visible_child_name() else {
                return;
            };
            let mut idx = 0i32;
            while let Some(row) = sidebar_list.row_at_index(idx) {
                if row.widget_name() == name.as_str() {
                    if !row.is_selected() {
                        sidebar_list.select_row(Some(&row));
                    }
                    if let Some(ar) = row.downcast_ref::<adw::ActionRow>() {
                        page_title.set_title(&ar.title());
                    }
                    break;
                }
                idx += 1;
            }
            let mut s = settings::load();
            s.last_tab = place();
            settings::save(&s);
        });
    }
    // A tab chosen is remembered too.
    for tabs in [optimization.tabs().clone(), records.tabs().clone()] {
        let place = Rc::clone(&current_place);
        let stack = view_stack.clone();
        let widget = tabs.widget().clone();
        tabs.connect_changed(move |_| {
            if stack.visible_child().as_ref() != Some(widget.upcast_ref()) {
                return;
            }
            let mut s = settings::load();
            s.last_tab = place();
            settings::save(&s);
        });
    }

    // ── Restore the last place ────────────────────────────────────────
    go(&saved.last_tab);

    // ── win.go: open a place from anywhere in the window ──────────────
    let go_action = gio::SimpleAction::new("go", Some(glib::VariantTy::STRING));
    {
        let go = Rc::clone(&go);
        go_action.connect_activate(move |_, place| {
            if let Some(place) = place.and_then(glib::Variant::get::<String>) {
                go(&place);
                nav_split.set_show_content(true);
            }
        });
    }
    window.add_action(&go_action);

    // ── Persist window geometry on close ──────────────────────────────
    window.connect_close_request(|window| {
        save_geometry(window);
        glib::Propagation::Proceed
    });

    if saved.maximized {
        window.maximize();
    }

    // ── Restore Defaults (win.restore-defaults) ───────────────────────
    let restore_action = gio::SimpleAction::new("restore-defaults", None);
    {
        let stack = view_stack.clone();
        let overlay = toast_overlay.clone();
        let win = window.clone();
        let opt = Rc::clone(&optimization);
        let go = Rc::clone(&go);
        restore_action.connect_activate(move |_, _| {
            let dialog = adw::AlertDialog::new(
                Some(&i18n("Restore Defaults")),
                Some(
                    &i18n("Every setting shown in Tuning goes back to its default. The files that change are copied first to %s.")
                        .replace("%s", &tuning_defaults::copies_dir().to_string_lossy()),
                ),
            );
            dialog.add_response("cancel", &i18n("Cancel"));
            dialog.add_response("restore", &i18n("Restore"));
            dialog.set_response_appearance("restore", adw::ResponseAppearance::Destructive);
            dialog.set_default_response(Some("cancel"));
            dialog.set_close_response("cancel");
            let stack2 = stack.clone();
            let overlay2 = overlay.clone();
            let opt2 = Rc::clone(&opt);
            let go2 = Rc::clone(&go);
            dialog.connect_response(None, move |_, response| {
                if response != "restore" {
                    return;
                }
                let (stack, overlay) = (stack2.clone(), overlay2.clone());
                let (optimization, go) = (Rc::clone(&opt2), Rc::clone(&go2));
                glib::spawn_future_local(async move {
                    let _busy = crate::app::Busy::hold();
                    if restore_and_rebuild(&stack, &overlay, &optimization).await {
                        widgets::toast::show(&stack, &i18n("Default settings restored"));
                    }
                    go("optimization/tuning");
                });
            });
            dialog.present(Some(&win));
        });
    }
    window.add_action(&restore_action);

    // ── Back to normal (win.back-to-normal) ───────────────────────────
    // The one way out for anyone: Turbo off, the choice back to Fastest, and
    // everything Restore Defaults resets. Games and their files stay.
    let normal_action = gio::SimpleAction::new("back-to-normal", None);
    {
        let win = window.clone();
        let opt = Rc::clone(&optimization);
        let app = app.clone();
        normal_action.connect_activate(move |_, _| {
            let dialog = adw::AlertDialog::new(
                Some(&i18n("Back to normal?")),
                Some(
                    &i18n("Turbo turns off, the choice goes back to Performance, and every setting shown in Tuning goes back to its default. The files that change are copied first to %s. Your games are not touched.")
                        .replace("%s", &tuning_defaults::copies_dir().to_string_lossy()),
                ),
            );
            dialog.add_response("cancel", &i18n("Cancel"));
            dialog.add_response("normal", &i18n("Back to normal"));
            dialog.set_response_appearance("normal", adw::ResponseAppearance::Suggested);
            dialog.set_default_response(Some("cancel"));
            dialog.set_close_response("cancel");
            let (stack, overlay, opt, app, turn_off) = (
                view_stack.clone(),
                toast_overlay.clone(),
                Rc::clone(&opt),
                app.clone(),
                Rc::clone(&turn_off),
            );
            dialog.connect_response(None, move |_, response| {
                if response != "normal" {
                    return;
                }
                let (stack, overlay, optimization, app) = (
                    stack.clone(),
                    overlay.clone(),
                    Rc::clone(&opt),
                    app.clone(),
                );
                let turn_off = Rc::clone(&turn_off);
                glib::spawn_future_local(async move {
                    let _busy = crate::app::Busy::hold();
                    let off = turbo_off_and_fastest(&app, &turn_off).await;
                    if let Err(why) = &off {
                        widgets::toast::error(&stack, &i18n("Turbo is not back to normal"), why);
                    }
                    let restored = restore_and_rebuild(&stack, &overlay, &optimization).await;
                    if off.is_ok() && restored {
                        widgets::toast::show(&stack, &i18n("Everything is back to normal"));
                    }
                });
            });
            dialog.present(Some(&win));
        });
    }
    window.add_action(&normal_action);
    // Not while a measurement switches Turbo.
    crate::standing::connect_held(move |held| normal_action.set_enabled(!held));

    // ── Simple and advanced mode ──────────────────────────────────────
    // Tuning, Details and Logs only in advanced mode; a tab hidden while it
    // is shown gives way to its page's first.
    {
        let (optimization, records) = (Rc::clone(&optimization), Rc::clone(&records));
        settings::follow_advanced(move |advanced| {
            optimization.set_advanced(advanced);
            records.set_advanced(advanced);
            // It resets Tuning, which simple mode does not show; Back to
            // normal does the same there.
            restore_action.set_enabled(advanced);
        });
    }

    // ── Welcome screen (win.welcome) ──────────────────────────────────
    let welcome_action = gio::SimpleAction::new("welcome", None);
    {
        let win = window.clone();
        welcome_action.connect_activate(move |_, _| widgets::welcome::show(&win));
    }
    window.add_action(&welcome_action);
    // Once per run, the first time the window is on screen: a start hidden
    // in the tray shows it when the window is first opened from there.
    {
        let offered = std::cell::Cell::new(false);
        window.connect_map(move |win| {
            if offered.replace(true) || !settings::load().show_welcome {
                return;
            }
            // After the window has its size, so the dialog is laid out over
            // it rather than over a window still being mapped.
            let win = win.clone();
            glib::idle_add_local_once(move || widgets::welcome::show(&win));
        });
    }

    // ── Main menu button (content header, end) ────────────────────────
    let menu = adw::gio::Menu::new();
    let tools = adw::gio::Menu::new();
    tools.append(Some(&i18n("Back to normal")), Some("win.back-to-normal"));
    let restore = gio::MenuItem::new(
        Some(&i18n("Restore Defaults")),
        Some("win.restore-defaults"),
    );
    restore.set_attribute_value("hidden-when", Some(&"action-disabled".to_variant()));
    tools.append_item(&restore);
    menu.append_section(None, &tools);
    let app_items = adw::gio::Menu::new();
    app_items.append(Some(&i18n("Welcome")), Some("win.welcome"));
    app_items.append(Some(&i18n("About")), Some("app.about"));
    app_items.append(Some(&i18n("Quit")), Some("app.quit"));
    menu.append_section(None, &app_items);

    let menu_btn = gtk4::MenuButton::builder()
        .icon_name("open-menu-symbolic")
        .menu_model(&menu)
        .primary(true)
        .tooltip_text(i18n("Main Menu"))
        .build();
    // ── Info button: context-aware tutorial ──────────────────────────
    let info_btn = gtk4::Button::builder()
        .icon_name("dialog-information-symbolic")
        .tooltip_text(i18n("Help & Tutorial"))
        .css_classes(["flat"])
        .build();
    {
        let place = Rc::clone(&current_place);
        info_btn.connect_clicked(move |btn| {
            let place = place();
            let (page, tab) = place.split_once('/').unwrap_or((place.as_str(), ""));
            widgets::tutorial::show(btn, &help_key(page, tab));
        });
    }

    content_header.pack_end(&menu_btn);
    content_header.pack_end(&info_btn);
    content_header.pack_end(error_indicator.widget());

    (window, error_indicator)
}

/// Size of the application icon at the head of the sidebar.
const APP_ICON_SIZE: i32 = 24;

/// Show the application icon at the start of the sidebar's header bar, at
/// [`APP_ICON_SIZE`], where the desktop's title-bar layout asks for one.
///
/// The window controls draw the layout's `icon` at 16 px from a texture of
/// that size, so enlarging it with CSS only blurs it. The header bar is
/// given the layout without it, and an image of its own takes its place —
/// kept in step when the desktop's layout changes.
fn show_app_icon(header: &adw::HeaderBar) {
    let image = gtk4::Image::from_icon_name(crate::app::APP_ID);
    image.set_pixel_size(APP_ICON_SIZE);
    image.add_css_class("sidebar-app-icon");
    header.pack_start(&image);

    let Some(settings) = gtk4::Settings::default() else {
        return;
    };
    let apply = {
        let header = header.clone();
        move |settings: &gtk4::Settings| {
            let layout = settings.gtk_decoration_layout().unwrap_or_default();
            if layout.is_empty() {
                // No layout to adjust: GTK's own default, which has no icon.
                header.set_decoration_layout(None);
                image.set_visible(false);
                return;
            }
            let (layout, had_icon) = layout_without_icon(&layout);
            header.set_decoration_layout(Some(&layout));
            image.set_visible(had_icon);
        }
    };
    apply(&settings);
    settings.connect_gtk_decoration_layout_notify(apply);
}

/// A title-bar layout (`icon:minimize,maximize,close`) without the window
/// icon, and whether the icon was on its start side, before the colon.
fn layout_without_icon(layout: &str) -> (String, bool) {
    let strip = |side: &str| {
        side.split(',')
            .filter(|item| item.trim() != "icon")
            .collect::<Vec<_>>()
            .join(",")
    };
    match layout.split_once(':') {
        Some((start, end)) => (
            format!("{}:{}", strip(start), strip(end)),
            start.split(',').any(|item| item.trim() == "icon"),
        ),
        None => (
            strip(layout),
            layout.split(',').any(|item| item.trim() == "icon"),
        ),
    }
}

/// Write the defaults off the main thread, say what could not be written, and
/// rebuild Tuning so it reads back what is in force. Whether every part was
/// written.
async fn restore_and_rebuild(
    stack: &adw::ViewStack,
    overlay: &adw::ToastOverlay,
    optimization: &views::optimization::Optimization,
) -> bool {
    // Off the main thread: falcond's goes through the helper, which may
    // wait on a password prompt, and the launch settings through the
    // session bus.
    let done = gio::spawn_blocking(tuning_defaults::restore).await;
    let ok = report_restore(overlay, done.ok());
    // Rebuilt only once both are written, so the page reads back what
    // is now in force.
    optimization.rebuild_tuning();
    views::tuning::launch_settings_changed(stack.upcast_ref());
    ok
}

/// Turn Turbo off as Home's button does, and bring the choice back to
/// Performance.
///
/// # Errors
/// Returns why Turbo, or something it changed, stays.
async fn turbo_off_and_fastest(
    app: &adw::Application,
    turn_off: &views::home::TurnOff,
) -> Result<(), String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    turn_off(Box::new(move |state| {
        let _ = tx.send(state.clone());
    }));
    match rx.await {
        Ok(State::Off) => {}
        Ok(state) => return Err(state.subtitle()),
        Err(_) => return Err(i18n("the worker thread stopped")),
    }
    app.change_action_state(
        "turbo-preset",
        &bigame_core::turbo_preset::Preset::Fastest.id().to_variant(),
    );
    Ok(())
}

/// Say which parts of Restore Defaults failed; whether none did.
fn report_restore(overlay: &adw::ToastOverlay, done: Option<Restored>) -> bool {
    let Some(done) = done else {
        widgets::toast::error(
            overlay,
            &i18n("Could not restore falcond's settings"),
            &i18n("the worker thread stopped"),
        );
        return false;
    };
    let mut ok = true;
    match &done.falcond {
        Err(e) => {
            ok = false;
            widgets::toast::error(
                overlay,
                &i18n("Could not restore falcond's settings"),
                &error_text(e),
            );
        }
        Ok(Some(e)) => {
            ok = false;
            widgets::toast::error(
                overlay,
                &views::tuning::falcond_not_running(),
                &error_text(e),
            );
        }
        Ok(None) => {}
    }
    match &done.launch {
        Err(e) => {
            ok = false;
            widgets::toast::error(
                overlay,
                &i18n("Could not restore Gamescope's settings"),
                &error_text(e),
            );
        }
        Ok(Some(e)) => {
            ok = false;
            widgets::toast::error(
                overlay,
                &views::tuning::session_not_updated(),
                &error_text(e),
            );
        }
        Ok(None) => {}
    }
    if let Err(e) = &done.lsfg {
        ok = false;
        widgets::toast::error(
            overlay,
            &i18n("Could not update lsfg-vk's file"),
            &error_text(e),
        );
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_icon_leaves_the_layout_and_says_where_it_was() {
        assert_eq!(
            layout_without_icon("icon:minimize,maximize,close"),
            (":minimize,maximize,close".to_owned(), true)
        );
        assert_eq!(
            layout_without_icon("appmenu:close"),
            ("appmenu:close".to_owned(), false)
        );
        // On the end side it is removed too, but no icon goes at the start.
        assert_eq!(
            layout_without_icon("close:minimize,icon"),
            ("close:minimize".to_owned(), false)
        );
        assert_eq!(
            layout_without_icon("menu,icon:close"),
            ("menu:close".to_owned(), true)
        );
        assert_eq!(layout_without_icon(""), (String::new(), false));
    }

    #[test]
    fn the_pages_of_earlier_versions_lead_to_where_their_content_went() {
        assert_eq!(migrate_tab("profiles"), ("games", None));
        assert_eq!(migrate_tab("tuning"), ("optimization", Some("tuning")));
        assert_eq!(migrate_tab("video"), ("optimization", Some("tuning")));
        assert_eq!(migrate_tab("dashboard"), ("optimization", Some("details")));
        assert_eq!(migrate_tab("benchmark"), ("optimization", Some("details")));
        assert_eq!(
            migrate_tab("diagnostics"),
            ("optimization", Some("details"))
        );
        assert_eq!(migrate_tab("logs"), ("records", Some("logs")));
        assert_eq!(migrate_tab("report"), ("records", Some("reports")));
        assert_eq!(migrate_tab(""), ("home", None));
        assert_eq!(migrate_tab("nonsense"), ("home", None));
        for p in PAGES {
            assert_eq!(migrate_tab(p), (p, None));
        }
    }

    #[test]
    fn a_place_names_its_tab_and_an_unknown_tab_is_the_page() {
        assert_eq!(
            migrate_tab("optimization/around"),
            ("optimization", Some("around"))
        );
        assert_eq!(migrate_tab("records/crashes"), ("records", Some("crashes")));
        assert_eq!(migrate_tab("optimization/nonsense"), ("optimization", None));
        assert_eq!(migrate_tab("home/whatever"), ("home", None));
    }

    #[test]
    fn every_place_has_help() {
        assert_eq!(help_key("optimization", "tuning"), "tuning");
        assert_eq!(help_key("optimization", "overview"), "optimization");
        assert_eq!(help_key("records", "reports"), "report");
        assert_eq!(help_key("records", "logs"), "logs");
        assert_eq!(help_key("games", ""), "games");
    }
}
