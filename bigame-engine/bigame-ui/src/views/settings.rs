//! Settings: the interface's look, what Big Game Mode does on its own, and how
//! to undo its control.
//!
//! About is not here: the application menu has it.

use adw::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;

use crate::i18n::{N_, error_text, i18n, ni18n, tr};
use crate::settings;
use crate::widgets::optimization::whole_choices;
use crate::widgets::{info, layout};

fn switch(title: &str, subtitle: &str, active: bool, about: &str) -> adw::SwitchRow {
    let row = adw::SwitchRow::builder()
        .title(title)
        .subtitle(subtitle)
        .active(active)
        .build();
    row.add_suffix(&info::button(title, about));
    row
}

/// A segmented control: one button per choice, exactly one pressed.
fn toggles(choices: &[(&str, String)], active: &str) -> adw::ToggleGroup {
    let group = adw::ToggleGroup::builder()
        .valign(gtk4::Align::Center)
        .homogeneous(true)
        .can_shrink(false)
        .build();
    for (name, label) in choices {
        group.add(adw::Toggle::builder().name(*name).label(label).build());
    }
    group.set_active_name(Some(active));
    group
}

/// The look of the interface: design and colour scheme, applied at once.
fn appearance_group() -> adw::PreferencesGroup {
    use crate::theme::{self, Design, Scheme};

    let group = layout::group(
        &i18n("Appearance"),
        "preferences-desktop-appearance-symbolic",
    );
    let (design, scheme) = theme::saved();

    let design_row = adw::ActionRow::builder()
        .title(i18n("Interface theme"))
        .subtitle(if theme::gamer_suspended() {
            i18n("Default is shown while the desktop asks for high contrast")
        } else {
            i18n("Only the look changes: every page works the same")
        })
        .build();
    let design_toggles = toggles(
        &[
            (Design::Default.id(), i18n("Default")),
            (Design::Gamer.id(), i18n("Gamer")),
        ],
        design.id(),
    );
    design_toggles.connect_active_name_notify(|g| {
        if let Some(name) = g.active_name() {
            theme::set_design(Design::from_id(&name));
        }
    });
    design_row.add_suffix(&design_toggles);
    group.add(&design_row);

    let scheme_row = adw::ActionRow::builder()
        .title(i18n("Colour scheme"))
        .subtitle(i18n("System follows the desktop's light or dark setting"))
        .build();
    let scheme_toggles = toggles(
        &[
            (Scheme::System.id(), i18n("System")),
            (Scheme::Light.id(), i18n("Light")),
            (Scheme::Dark.id(), i18n("Dark")),
        ],
        scheme.id(),
    );
    scheme_toggles.connect_active_name_notify(|g| {
        if let Some(name) = g.active_name() {
            theme::set_scheme(Scheme::from_id(&name));
        }
    });
    scheme_row.add_suffix(&scheme_toggles);
    group.add(&scheme_row);
    group
}

/// A Unix time as the user's locale writes a date and time.
fn local_time(t: u64) -> String {
    glib::DateTime::from_unix_local(i64::try_from(t).unwrap_or(0))
        .and_then(|d| d.format("%x %X"))
        .map(|s| s.to_string())
        .unwrap_or_default()
}

/// Who is in charge of falcond, and the one action that makes sense now:
/// hand it back while Big Game Mode manages it, take it back while it does not.
///
/// Read again whenever the row is shown, because switching Turbo on the Home
/// page takes charge too.
#[expect(clippy::too_many_lines, reason = "one row and what its controls do")]
fn falcond_row() -> adw::ActionRow {
    use bigame_core::turbo::Control;

    let row = adw::ActionRow::builder()
        .title(i18n("Control of falcond"))
        .subtitle(i18n("Checking…"))
        .build();
    let release = gtk4::Button::builder()
        .label(i18n("Hand back"))
        .valign(gtk4::Align::Center)
        .visible(false)
        .build();
    let take = gtk4::Button::builder()
        .label(i18n("Take back control"))
        .valign(gtk4::Align::Center)
        .visible(false)
        .build();
    row.add_suffix(&release);
    row.add_suffix(&take);
    row.add_suffix(&info::button(
        &i18n("Control of falcond"),
        &i18n(
            "Turbo turns falcond's service on and off. The first time it did, it recorded whether falcond was enabled and running. Handing back restores exactly that and leaves falcond alone. Taking control back records falcond's state as it is then — so a later hand-back restores that — and makes it follow Turbo again: kept running and enabled if it runs, kept stopped and disabled if it does not. Switching Turbo on or off also takes control back.",
        ),
    ));

    // Show what was read. `None`: systemd could not be asked.
    let show = {
        let row = row.clone();
        let release = release.clone();
        let take = take.clone();
        move |control: Option<Control>| {
            let subtitle = match control {
                None => i18n("Could not read falcond's service"),
                Some(Control::NotInstalled) => i18n("falcond is not installed"),
                Some(Control::Managed { since }) => {
                    i18n("Managed by Big Game Mode since %s").replace("%s", &local_time(since))
                }
                Some(Control::HandedBack { at }) => {
                    i18n("Handed back on %s: falcond is as it was before Big Game Mode")
                        .replace("%s", &local_time(at))
                }
                Some(Control::NeverManaged) => {
                    i18n("Not managed: Big Game Mode has not changed falcond's service")
                }
            };
            row.set_subtitle(&subtitle);
            release.set_visible(matches!(control, Some(Control::Managed { .. })));
            release.set_sensitive(true);
            take.set_visible(control.is_some_and(Control::can_take));
            take.set_label(&if matches!(control, Some(Control::NeverManaged)) {
                i18n("Take control")
            } else {
                i18n("Take back control")
            });
            take.set_sensitive(true);
        }
    };
    let refresh = move || {
        let show = show.clone();
        glib::spawn_future_local(async move {
            let control = gio::spawn_blocking(bigame_core::turbo::control_blocking)
                .await
                .ok()
                .and_then(Result::ok);
            show(control);
        });
    };
    {
        let refresh = refresh.clone();
        row.connect_map(move |_| refresh());
    }

    {
        let refresh = refresh.clone();
        release.connect_clicked(move |b| {
            let Some(busy) = busy_alone(b) else { return };
            let b = b.clone();
            let refresh = refresh.clone();
            glib::spawn_future_local(async move {
                b.set_sensitive(false);
                // A falcond stopped by the hand-back takes Turbo off: the
                // preset and the Booster's changes go with it, as they would
                // with Turbo off.
                let result = gio::spawn_blocking(|| {
                    let released = bigame_core::dbus_client::daemon_proxy_blocking()
                        .and_then(|p| Ok(p.release_game_backend()?))?;
                    let tidied = if released {
                        bigame_core::turbo::tidy_up_blocking()
                    } else {
                        Ok(())
                    };
                    anyhow::Ok((released, tidied))
                })
                .await;
                drop(busy);
                let text = match result {
                    Ok(Ok((true, Ok(())))) => {
                        i18n("falcond is back as it was before Big Game Mode")
                    }
                    Ok(Ok((true, Err(e)))) => format!(
                        "{}. {}: {}",
                        i18n("falcond is back as it was before Big Game Mode"),
                        i18n("Some settings could not be put back"),
                        error_text(&e)
                    ),
                    Ok(Ok((false, _))) => i18n("There was nothing to hand back"),
                    Ok(Err(e)) => {
                        crate::i18n::labelled(&i18n("Could not hand it back"), &error_text(&e))
                    }
                    Err(_) => i18n("Could not hand it back"),
                };
                crate::widgets::toast::show(&b, &text);
                refresh();
            });
        });
    }
    take.connect_clicked(move |b| {
        let Some(busy) = busy_alone(b) else { return };
        let b = b.clone();
        let refresh = refresh.clone();
        glib::spawn_future_local(async move {
            b.set_sensitive(false);
            let result = gio::spawn_blocking(bigame_core::turbo::take_back_blocking).await;
            drop(busy);
            let text = match result {
                Ok(Ok(_)) => i18n("Big Game Mode manages falcond again"),
                Ok(Err(e)) => {
                    crate::i18n::labelled(&i18n("Could not take control back"), &error_text(&e))
                }
                Err(_) => i18n("Could not take control back"),
            };
            crate::widgets::toast::show(&b, &text);
            refresh();
        });
    });
    row
}

/// [`crate::app::Busy`] for a change to falcond's service, which waits for
/// other work: Turbo or a measurement under way would go on after it.
fn busy_alone(button: &gtk4::Button) -> Option<crate::app::Busy> {
    if crate::app::Busy::is_held() {
        crate::widgets::toast::show(
            button,
            &i18n("Another change or a measurement is under way. Try again once it ends."),
        );
        return None;
    }
    Some(crate::app::Busy::hold())
}

/// The ping target: one of the resolvers the DNS comparison in Details
/// measures — the system's own and the public ones — or an address typed in.
///
/// A loopback address is left out: it is a local cache (systemd-resolved's
/// stub, for one), and its round trip says nothing about the network.
fn ping_rows(current: &str) -> [adw::PreferencesRow; 2] {
    let choices: Vec<(String, String)> = crate::views::details::extras::candidates()
        .into_iter()
        .filter(|r| !r.address.is_loopback())
        .map(|r| (r.address.to_string(), format!("{} · {}", r.name, r.address)))
        .collect();
    let mut labels: Vec<String> = choices.iter().map(|(_, l)| l.clone()).collect();
    labels.push(i18n("Other address"));
    let other = u32::try_from(choices.len()).unwrap_or(u32::MAX);
    let selected = choices
        .iter()
        .position(|(a, _)| a == current)
        .and_then(|i| u32::try_from(i).ok())
        .unwrap_or(other);

    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    let combo = adw::ComboRow::builder()
        .title(i18n("Ping Target"))
        .use_subtitle(true)
        .model(&gtk4::StringList::new(&labels))
        .selected(selected)
        .build();
    whole_choices(&combo);
    combo.add_suffix(&info::button(
        &i18n("Ping Target"),
        &i18n(
            "The address pinged for the latency readings on the Home and Telemetry pages. The choices are the resolvers the DNS comparison measures: the ones this computer uses and well-known public ones. Any other address can be typed in.",
        ),
    ));

    let entry = adw::EntryRow::builder()
        .title(i18n("Address to ping"))
        .text(if selected == other { current } else { "" })
        .visible(selected == other)
        .show_apply_button(true)
        .build();

    {
        let entry = entry.clone();
        combo.connect_selected_notify(move |row| {
            let chosen = row.selected();
            let is_other = chosen == other;
            entry.set_visible(is_other);
            if is_other {
                // The one in use, until another is typed.
                entry.set_text(&settings::load().ping_target);
                let entry = entry.clone();
                // Once the list the choice was made in has given focus back.
                glib::idle_add_local_once(move || {
                    entry.grab_focus();
                });
            } else if let Some((address, _)) =
                usize::try_from(chosen).ok().and_then(|i| choices.get(i))
            {
                save_ping_target(row, address);
            }
        });
    }
    entry.connect_changed(|row| row.remove_css_class("error"));
    entry.connect_apply(|row| {
        let target = row.text();
        let target = target.trim();
        if is_host(target) {
            save_ping_target(row, target);
        } else {
            row.add_css_class("error");
            crate::widgets::toast::show(row, &i18n("Not an IP address or a host name"));
        }
    });
    [combo.upcast(), entry.upcast()]
}

/// Run `apply` with each state `row` is switched to. When it fails, say why
/// and put the switch back: it never shows a choice that is not kept.
///
/// Not within the notification: the row and the switch in it, still telling
/// each other of the change, would then switch back and forth for ever.
fn on_switch(row: &adw::SwitchRow, apply: impl Fn(bool) -> Result<(), String> + 'static) {
    let reverting = std::rc::Rc::new(std::cell::Cell::new(false));
    row.connect_active_notify(move |row| {
        if reverting.get() {
            return;
        }
        let on = row.is_active();
        if let Err(e) = apply(on) {
            crate::widgets::toast::show(
                row,
                &crate::i18n::labelled(&i18n("Could not change it"), &e),
            );
            let (row, reverting) = (row.clone(), std::rc::Rc::clone(&reverting));
            glib::idle_add_local_once(move || {
                reverting.set(true);
                row.set_active(!on);
                reverting.set(false);
            });
        }
    });
}

/// A card switch: its title, subtitle, state, and the setting it changes.
type ShowSwitch = (String, String, bool, fn(&mut settings::Settings, bool));

/// What Big Game Mode asks the world about the library's games, and what
/// the cards show of it: every switch takes effect at once, and off means
/// not asked, not hidden behind a switch.
#[expect(
    clippy::too_many_lines,
    reason = "one group of rows, built top to bottom"
)]
fn game_info_group(current: &settings::Settings) -> adw::PreferencesGroup {
    let group = layout::group(&i18n("Game Information"), "bigame-shield-symbolic");
    let online = switch(
        &i18n("Enable Online Game Information"),
        &i18n("ProtonDB, Are We Anti-Cheat Yet? and Steam"),
        current.game_info_online,
        &i18n(
            "Big Game Mode asks ProtonDB for each Steam game's rating, downloads Are We Anti-Cheat Yet?'s list once for the whole library, and asks Steam how many play each Steam game. A Windows game from Heroic, Lutris or Faugus is looked for on Steam's store by its title, once a month, and what is said of it is said of its Steam version. Only a game's public Steam number, or that title, is sent: never your Steam account, your list of games to anyone else, or anything about this computer. Nothing is asked while a game runs. Off, nothing is asked, and what was kept is still shown.",
        ),
    );
    on_switch(&online, |on| {
        settings::set_game_info(|s| s.game_info_online = on).map_err(|e| error_text(&e))
    });
    group.add(&online);
    let shows: [ShowSwitch; 3] = [
        (
            i18n("Show Compatibility Badges"),
            i18n("ProtonDB's rating, or Native, on the game cards"),
            current.show_linux_rating,
            |s, on| s.show_linux_rating = on,
        ),
        (
            i18n("Show Anti-Cheat Status"),
            i18n("Are We Anti-Cheat Yet?'s status on the game cards"),
            current.show_anticheat,
            |s, on| s.show_anticheat = on,
        ),
        (
            i18n("Show Steam Player Counts"),
            i18n("How many play each Steam game now; asked only while this is on"),
            current.show_players,
            |s, on| s.show_players = on,
        ),
    ];
    for (title, subtitle, active, set) in shows {
        let row = adw::SwitchRow::builder()
            .title(&title)
            .subtitle(&subtitle)
            .active(active)
            .build();
        on_switch(&row, move |on| {
            settings::set_game_info(|s| set(s, on)).map_err(|e| error_text(&e))
        });
        group.add(&row);
    }

    // Each source: when it last answered, or why it does not.
    let sources = [
        adw::ActionRow::builder().title("ProtonDB").build(),
        adw::ActionRow::builder()
            .title("Are We Anti-Cheat Yet?")
            .build(),
        adw::ActionRow::builder().title("Steam").build(),
        adw::ActionRow::builder()
            .title(i18n("Steam store search"))
            .build(),
    ];
    for r in &sources {
        r.set_subtitle_lines(3);
        r.set_use_markup(false);
        group.add(r);
    }
    let show_sources = move |snap: &bigame_core::game_info::Snapshot| {
        use bigame_core::game_info::Source;
        let now = bigame_core::unix_now();
        let st = &snap.store;
        let last = [
            st.protondb.values().map(|c| c.at).max(),
            st.anticheat_checked,
            st.current
                .values()
                .map(|c| c.at)
                .chain(st.charts.as_ref().map(|c| c.at))
                .max(),
            st.steam_by_title.values().map(|c| c.at).max(),
        ];
        for ((row, source), at) in sources
            .iter()
            .zip([
                Source::Protondb,
                Source::Anticheat,
                Source::Steam,
                Source::SteamSearch,
            ])
            .zip(last)
        {
            let text = match (st.trouble.get(&source), at) {
                (Some(t), _) if t.until > now => crate::i18n::labelled(
                    &i18n("Not reachable now"),
                    &format!(
                        "{} · {}",
                        t.message,
                        i18n("asked again %s").replace("%s", &local_time(t.until))
                    ),
                ),
                (_, Some(at)) => crate::i18n::labelled(
                    &i18n("Last Updated"),
                    &crate::widgets::game_info_tags::ago(at, now),
                ),
                (_, None) => i18n("Not asked yet"),
            };
            row.set_subtitle(&text);
        }
    };
    show_sources(&crate::game_info::snapshot());
    {
        let weak = group.downgrade();
        crate::game_info::subscribe(move |snap, _| {
            if weak.upgrade().is_none() {
                return glib::ControlFlow::Break;
            }
            show_sources(snap);
            glib::ControlFlow::Continue
        });
    }
    crate::game_info::load();

    let update = gtk4::Button::builder()
        .label(i18n("Refresh Cached Information"))
        .valign(gtk4::Align::Center)
        .sensitive(crate::game_info::wants_any(current))
        .build();
    {
        let update = update.downgrade();
        settings::follow_game_info(move |s| {
            if let Some(update) = update.upgrade() {
                update.set_sensitive(crate::game_info::wants_any(s));
            }
        });
    }
    update.connect_clicked(|b| {
        if crate::game_watch::current().is_some() {
            crate::widgets::toast::show(
                b,
                &i18n("Nothing is asked while a game runs; try again once it is closed."),
            );
            return;
        }
        let b = b.clone();
        glib::spawn_future_local(async move {
            let why = crate::game_info::why_not();
            let asked = crate::game_info::update_library().await;
            let text = match why {
                Some(why) => why,
                None if asked => i18n("Asking the sources again…"),
                None => i18n("No games found"),
            };
            crate::widgets::toast::show(&b, &text);
        });
    });
    let clear = gtk4::Button::builder()
        .label(i18n("Clear Downloaded Metadata"))
        .valign(gtk4::Align::Center)
        .css_classes(["destructive-action"])
        .build();
    clear.connect_clicked(|b| {
        let b = b.clone();
        glib::spawn_future_local(async move {
            match crate::game_info::clear().await {
                Ok(()) => {
                    crate::widgets::toast::show(&b, &i18n("Downloaded game information cleared"));
                }
                Err(e) => crate::widgets::toast::error(
                    &b,
                    &i18n("Could not clear the downloaded game information"),
                    &error_text(&e),
                ),
            }
        });
    });
    let actions = adw::WrapBox::builder()
        .child_spacing(8)
        .line_spacing(8)
        .margin_top(12)
        .build();
    actions.append(&update);
    actions.append(&clear);
    group.add(&actions);
    group
}

/// Put back every game AI Graphics changed, after one question: what to do
/// before removing Big Game Mode, and a way out after many games were tried.
fn restore_all_graphics_row() -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(i18n("Restore every game's graphics"))
        .subtitle(i18n(
            "Takes OptiScaler and every file AI Graphics placed out of all games, from their backups. Do it before removing Big Game Mode.",
        ))
        .build();
    let button = gtk4::Button::builder()
        .label(i18n("Restore All"))
        .valign(gtk4::Align::Center)
        .build();
    button.connect_clicked(|button| {
        let dialog = adw::AlertDialog::new(
            Some(&i18n("Restore every game's graphics?")),
            Some(&i18n(
                "Every game AI Graphics changed gets its original files back. Close your games first.",
            )),
        );
        dialog.add_response("cancel", &i18n("Cancel"));
        dialog.add_response("restore", &i18n("Restore All"));
        dialog.set_response_appearance("restore", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        let anchor = button.clone();
        dialog.connect_response(None, move |_, response| {
            if response != "restore" {
                return;
            }
            let anchor = anchor.clone();
            anchor.set_sensitive(false);
            gtk4::glib::spawn_future_local(async move {
                let results = gtk4::gio::spawn_blocking(bigame_core::graphics::restore_all)
                    .await
                    .unwrap_or_default();
                anchor.set_sensitive(true);
                if results.is_empty() {
                    let none = i18n("No game has files from AI Graphics");
                    crate::widgets::toast::show(&anchor, &none);
                    return;
                }
                show_restored(&anchor, results);
            });
        });
        dialog.present(Some(button));
    });
    row.add_suffix(&button);
    row
}

/// Say how each game's restore went. One that left something in the game, or
/// kept a copy of a file, is listed with what and where.
fn show_restored(
    anchor: &gtk4::Button,
    results: Vec<(String, anyhow::Result<bigame_core::graphics::Restoration>)>,
) {
    use bigame_core::graphics::transaction::FileOutcome;
    let whole = |o: &FileOutcome| {
        matches!(
            o,
            FileOutcome::Removed(_) | FileOutcome::Restored(_) | FileOutcome::WasMissing(_)
        )
    };
    let all_back = results.iter().all(|(_, r)| r.is_ok());
    let to_say: Vec<(String, String)> = results
        .into_iter()
        .filter(|(_, r)| !r.as_ref().is_ok_and(|done| done.files.iter().all(whole)))
        .map(|(game, r)| (game, super::ai_graphics::restoration_text(Ok(r))))
        .collect();
    let heading = if all_back {
        i18n("Every game's graphics were restored")
    } else {
        i18n("Some games were not restored")
    };
    if to_say.is_empty() {
        crate::widgets::toast::show(anchor, &heading);
        return;
    }
    let list = gtk4::ListBox::builder()
        .selection_mode(gtk4::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    for (game, text) in to_say {
        let row = adw::ActionRow::builder()
            .title(game)
            .subtitle(text)
            .use_markup(false)
            .subtitle_selectable(true)
            .build();
        list.append(&row);
    }
    let scroller = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .propagate_natural_height(true)
        .max_content_height(360)
        .child(&list)
        .build();
    let dialog = adw::AlertDialog::builder()
        .heading(heading)
        .extra_child(&scroller)
        .build();
    dialog.add_response("close", &i18n("Close"));
    dialog.present(Some(anchor));
}

/// Whether `text` is an IP address or can be a host's name. One whose last
/// part is a number is an address cut short, which ping would complete.
fn is_host(text: &str) -> bool {
    let part = |part: &str| {
        !part.is_empty()
            && !part.starts_with('-')
            && part
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
    };
    let name = text.strip_suffix('.').unwrap_or(text);
    text.parse::<std::net::IpAddr>().is_ok()
        || name.split('.').all(part)
            && !name
                .rsplit('.')
                .next()
                .is_some_and(|last| last.bytes().all(|b| b.is_ascii_digit()))
}

/// Keep `target` as the ping target, or say by `row` why it is not kept.
fn save_ping_target(row: &impl IsA<gtk4::Widget>, target: &str) {
    let mut s = settings::load();
    target.clone_into(&mut s.ping_target);
    if let Err(e) = settings::try_save(&s) {
        crate::widgets::toast::show(
            row,
            &crate::i18n::labelled(&i18n("Could not change it"), &error_text(&e)),
        );
    }
}

/// What to do with each of the user's profiles, as its file is now.
fn plan_migration() -> Vec<bigame_core::migration::Action> {
    bigame_core::migration::plan(
        bigame_core::profiles::user_dir(),
        &bigame_core::games::detect_all(),
    )
}

/// Build the Settings page.
#[must_use]
#[expect(clippy::too_many_lines, reason = "one view, built top to bottom")]
pub fn build() -> gtk4::Widget {
    let page = layout::Page::new();
    let (left, right) = page.columns();
    let current = settings::load();

    left.append(&appearance_group());

    // ── Turbo Mode ──────────────────────────────────────────────────────
    let turbo = layout::group(&i18n("Turbo Mode"), "power-profile-performance-symbolic");

    let login = switch(
        &i18n("Start in the background at login"),
        &i18n("So games you start from Steam are noticed even with this window closed"),
        settings::starts_at_login(),
        &i18n(
            "Adds a login entry for your user only (~/.config/autostart). Big Game Mode then runs in the tray and can offer a profile when a new game starts. Turning this off removes the entry.",
        ),
    );
    on_switch(&login, |on| {
        settings::set_starts_at_login(on).map_err(|e| error_text(&e))
    });
    turbo.add(&login);

    let falcond = falcond_row();
    turbo.add(&falcond);
    left.append(&turbo);

    // ── Game profiles ───────────────────────────────────────────────────
    let profiles = layout::group(&i18n("Game profiles"), "applications-games-symbolic");

    let offer = switch(
        &i18n("Offer a profile for new games"),
        &i18n("When Turbo is on and a game without its own profile starts"),
        current.offer_profiles,
        &i18n(
            "Shows a notification, never a window over your game. The profile is built for this machine, and its review shows why each value was chosen. Nothing is created unless you choose to.",
        ),
    );
    on_switch(&offer, |on| {
        let mut s = settings::load();
        s.offer_profiles = on;
        settings::try_save(&s).map_err(|e| error_text(&e))
    });
    profiles.add(&offer);

    let migrate = adw::ActionRow::builder()
        .title(i18n("Profiles from an older Big Game Mode"))
        .subtitle(i18n("Checking…"))
        .use_markup(false)
        .build();
    let migrate_button = gtk4::Button::builder()
        .label(i18n("Fix"))
        .valign(gtk4::Align::Center)
        .visible(false)
        .build();
    migrate.add_suffix(&migrate_button);
    migrate.add_suffix(&info::button(
        &i18n("Profiles from an older Big Game Mode"),
        &i18n(
            "Older versions named profiles after the game's title, which falcond can never match, and stored settings falcond ignores. Fixing renames each one to the game's real process and keeps only falcond's settings. Every profile is backed up first to ~/.local/state/bigame-mode. falcond's own profiles are never touched.",
        ),
    ));
    profiles.add(&migrate);
    // Checked when the row is first shown, not when the page is built: the
    // page is built at login with the window hidden, and the check scans
    // every launcher's library.
    let checked = std::rc::Rc::new(std::cell::Cell::new(false));
    migrate.connect_map(move |migrate| {
        if checked.replace(true) {
            return;
        }
        let migrate = migrate.clone();
        let button = migrate_button.clone();
        glib::spawn_future_local(async move {
            let plan = gio::spawn_blocking(plan_migration)
                .await
                .unwrap_or_default();
            let fixable = plan
                .iter()
                .filter(|a| {
                    matches!(
                        a,
                        bigame_core::migration::Action::Rekey { .. }
                            | bigame_core::migration::Action::Clean { .. }
                    )
                })
                .count();
            let by_hand: Vec<String> = plan
                .iter()
                .filter_map(|a| match a {
                    bigame_core::migration::Action::ByHand { why, .. } => Some(tr(why)),
                    _ => None,
                })
                .collect();
            let unmatched: Vec<&str> = plan
                .iter()
                .filter_map(|a| match a {
                    bigame_core::migration::Action::Unresolved { name, .. } => Some(name.as_str()),
                    _ => None,
                })
                .collect();
            let unmatched = (!unmatched.is_empty()).then(|| {
                i18n("No installed game matches: %s").replace("%s", &unmatched.join(", "))
            });
            let left: Vec<String> = by_hand.into_iter().chain(unmatched.clone()).collect();
            if fixable == 0 {
                migrate.set_subtitle(&if left.is_empty() {
                    i18n("None need fixing")
                } else {
                    left.join("\n")
                });
                return;
            }
            let found = ni18n(
                "%n can never match its game as it is",
                "%n can never match their game as they are",
                fixable,
            );
            migrate.set_subtitle(&[vec![found], left].concat().join("\n"));
            button.set_visible(true);
            let migrate = migrate.clone();
            button.connect_clicked(move |b| {
                let migrate = migrate.clone();
                let unmatched = unmatched.clone();
                let b = b.clone();
                glib::spawn_future_local(async move {
                    b.set_sensitive(false);
                    let result = gio::spawn_blocking(move || {
                        let state = std::env::var_os("HOME")
                            .map(|h| std::path::Path::new(&h).join(".local/state/bigame-mode"))
                            .ok_or_else(|| {
                                bigame_core::error::UserError::plain(N_("HOME is not set"))
                            })?;
                        bigame_core::migration::apply(
                            // The files as they are at this moment.
                            &plan_migration(),
                            bigame_core::profiles::user_dir(),
                            &state,
                        )
                    })
                    .await;
                    match result {
                        Ok(Ok(done)) => {
                            let said: Vec<String> =
                                done.said.iter().map(tr).chain(unmatched).collect();
                            migrate.set_subtitle(&said.join("\n"));
                            b.set_sensitive(true);
                            b.set_visible(done.failed);
                        }
                        Ok(Err(e)) => {
                            migrate.set_subtitle(&crate::i18n::labelled(
                                &i18n("Could not fix them"),
                                &error_text(&e),
                            ));
                            b.set_sensitive(true);
                        }
                        Err(_) => b.set_sensitive(true),
                    }
                });
            });
        });
    });
    right.append(&profiles);

    // ── Notifications ───────────────────────────────────────────────────
    let notif = layout::group(
        &i18n("Notifications"),
        "preferences-system-notifications-symbolic",
    );
    let notif_row = switch(
        &i18n("Game Notifications"),
        &i18n("Show notifications on game launch and exit"),
        current.notifications_enabled,
        &i18n(
            "Desktop notifications when a game profile is applied and when it is restored. The profile offer is controlled separately above.",
        ),
    );
    on_switch(&notif_row, |on| {
        let mut s = settings::load();
        s.notifications_enabled = on;
        settings::try_save(&s).map_err(|e| error_text(&e))
    });
    notif.add(&notif_row);
    left.append(&notif);

    // ── Game information ────────────────────────────────────────────────
    left.append(&game_info_group(&current));

    // ── Monitoring ──────────────────────────────────────────────────────
    let monitoring = layout::group(&i18n("Monitoring"), "bigame-telemetry-symbolic");
    for row in ping_rows(&current.ping_target) {
        monitoring.add(&row);
    }
    right.append(&monitoring);

    // ── Advanced ────────────────────────────────────────────────────────
    // Last, so nobody lands on it by chance.
    let advanced = layout::group(&i18n("Advanced"), "preferences-other-symbolic");
    let advanced_row = switch(
        &i18n("Show advanced options"),
        &i18n("More pages and settings for people who know their hardware"),
        current.advanced_mode,
        &i18n(
            "Shows the Tuning and Details tabs of Optimization, the Logs of Records, and the technical settings in each page: falcond, CPU schedulers, Gamescope, vkBasalt, frame generation. Off, Big Game Mode shows Turbo, what games should favour and your games, which is all most people need.",
        ),
    );
    on_switch(&advanced_row, |on| {
        settings::set_advanced(on).map_err(|e| error_text(&e))
    });
    advanced.add(&advanced_row);
    advanced.add(&restore_all_graphics_row());
    right.append(&advanced);

    // The technical rows only in advanced mode.
    settings::follow_advanced(move |on| {
        falcond.set_visible(on);
        monitoring.set_visible(on);
    });

    page.widget().clone().upcast()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_whole_addresses_and_names_are_pinged() {
        for host in [
            "8.8.8.8",
            "2606:4700:4700::1111",
            "router",
            "ping.example.org",
            "example.org.",
            "my_nas-2.lan",
        ] {
            assert!(is_host(host), "{host}");
        }
        for text in [
            "",
            "8",
            "8.8.8",
            "8.8.8.8.8",
            "bad host name",
            "-c1",
            "a..b",
            ".",
            "https://example.org",
        ] {
            assert!(!is_host(text), "{text}");
        }
    }
}
