//! Help for the page on screen: what it is for, how to use it, and what
//! each part of it does.
//!
//! Every page's help has the same shape, so it is learnt once: a sentence
//! on what the page is for, the steps of its usual task when it has one,
//! one row per part of the page (in the order they appear), and a tip. Each
//! line names a control by the label the page gives it, and says only what
//! that control does.

use adw::prelude::*;
use gtk4::glib;
use libadwaita as adw;

use bigame_core::turbo_preset;

use crate::i18n::i18n;
use crate::widgets::turbo_presets;
use crate::widgets::welcome::feature_row;

/// One page's help.
struct Help {
    /// The page's icon, as in the sidebar.
    icon: &'static str,
    title: String,
    /// What the page is for, in a sentence.
    lead: String,
    /// The usual task, in order; empty for a page that has none.
    steps: Vec<String>,
    /// One per part of the page: icon, name, what it does.
    parts: Vec<(&'static str, String, String)>,
    tip: String,
}

/// Show the help for the page named `tab` (its `AdwViewStack` child name).
pub fn show(widget: &impl IsA<gtk4::Widget>, tab: &str) {
    let help = content(tab, crate::settings::load().advanced_mode);

    let page = gtk4::Box::new(gtk4::Orientation::Vertical, 18);
    page.set_margin_start(24);
    page.set_margin_end(24);
    page.set_margin_top(12);
    page.set_margin_bottom(24);

    let icon = gtk4::Image::from_icon_name(help.icon);
    icon.set_pixel_size(48);
    icon.add_css_class("help-page-icon");
    let intro = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    intro.append(&icon);
    intro.append(
        &gtk4::Label::builder()
            .label(&help.title)
            .css_classes(["title-2"])
            .build(),
    );
    intro.append(
        &gtk4::Label::builder()
            .label(&help.lead)
            .wrap(true)
            .justify(gtk4::Justification::Center)
            .css_classes(["dim-label"])
            .build(),
    );
    page.append(&intro);

    if !help.steps.is_empty() {
        page.append(&heading(&i18n("Step by step")));
        let steps = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
        for (n, step) in (1..).zip(&help.steps) {
            steps.append(&step_row(n, step));
        }
        page.append(&steps);
    }

    page.append(&heading(&i18n("On this page")));
    let parts = gtk4::Box::new(gtk4::Orientation::Vertical, 14);
    for (icon, title, text) in &help.parts {
        parts.append(&feature_row(icon, title, text, 24));
    }
    page.append(&parts);

    let tip_icon = gtk4::Image::from_icon_name("dialog-information-symbolic");
    tip_icon.set_valign(gtk4::Align::Start);
    let tip = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
    tip.add_css_class("help-tip");
    tip.append(&tip_icon);
    tip.append(
        &gtk4::Label::builder()
            .label(&help.tip)
            .wrap(true)
            .xalign(0.0)
            .hexpand(true)
            .build(),
    );
    page.append(&tip);

    let scrolled = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .propagate_natural_height(true)
        .child(&page)
        .build();

    let got_it = gtk4::Button::builder()
        .label(i18n("Got It"))
        .halign(gtk4::Align::Center)
        .margin_top(12)
        .margin_bottom(12)
        .css_classes(["suggested-action", "pill"])
        .build();

    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    view.set_content(Some(&scrolled));
    view.add_bottom_bar(&got_it);

    let dialog = adw::Dialog::builder()
        .title(i18n("Help: %s").replace("%s", &help.title))
        .content_width(620)
        .content_height(700)
        .child(&view)
        .build();
    got_it.connect_clicked(glib::clone!(
        #[weak]
        dialog,
        move |_| {
            dialog.close();
        }
    ));
    dialog.set_default_widget(Some(&got_it));
    dialog.present(Some(widget));
}

fn heading(text: &str) -> gtk4::Label {
    gtk4::Label::builder()
        .label(text)
        .xalign(0.0)
        .css_classes(["heading", "help-heading"])
        .build()
}

/// A numbered step: the number in a round badge, the instruction beside it.
fn step_row(n: u32, text: &str) -> gtk4::Box {
    let number = gtk4::Label::builder()
        .label(n.to_string())
        .valign(gtk4::Align::Start)
        .css_classes(["help-step-number"])
        .build();
    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
    row.append(&number);
    row.append(
        &gtk4::Label::builder()
            .label(text)
            .wrap(true)
            .xalign(0.0)
            .hexpand(true)
            .build(),
    );
    row
}

/// The help for a page, with what only `advanced` mode shows when it is on.
#[expect(
    clippy::too_many_lines,
    reason = "one entry per page; splitting the table would only scatter it"
)]
fn content(tab: &str, advanced: bool) -> Help {
    let mut help = match tab {
        "home" => Help {
            icon: "go-home-symbolic",
            title: i18n("Home"),
            lead: i18n(
                "Where Turbo is switched on, and where you see at a glance what games are getting.",
            ),
            steps: vec![
                i18n("Choose what games should favour: one of the three presets under the power button, in the same card."),
                i18n(
                    "Press the power button. The disc fills as each part of Turbo is really applied, and the caption under it says which.",
                ),
                i18n(
                    "Start a game from Steam, Lutris, Heroic, the application menu or Games. The Now card shows it with its flags.",
                ),
                i18n("Press the power button again to switch Turbo off: everything it changed is put back."),
            ],
            parts: std::iter::once((
                "system-shutdown-symbolic",
                i18n("Turbo"),
                i18n(
                    "Off, Big Game Mode does not intervene in games. On, falcond applies each game's profile as it starts and undoes it when the game closes.",
                ),
            ))
            // The presets in the words and icons the picker itself uses.
            .chain(turbo_preset::ALL.into_iter().map(|p| {
                (
                    turbo_presets::icon(p),
                    i18n(p.label()),
                    i18n(p.description()),
                )
            }))
            .chain([
                (
                    "utilities-system-monitor-symbolic",
                    i18n("Live readings"),
                    i18n("CPU clock, GPU load and network latency, read while Home is on screen."),
                ),
                (
                    "input-gaming-symbolic",
                    i18n("Now"),
                    i18n(
                        "While a game runs: its cover, its launcher, how long it has run, what ProtonDB and the anti-cheat list say of it, and one coloured flag per feature (profile, scheduler, power, Gamescope, upscaling, frame generation, MangoHud, vkBasalt, frame cap). Green is in force, yellow is configured but not seen in the game, grey is off or unavailable. Create profile appears when the game has none; View the Turbo report opens it in Records.",
                    ),
                ),
            ])
            .collect(),
            tip: i18n(
                "A preset can be changed at any time, here or from the tray; with Turbo on it reaches the games started from then on, and it ends when Turbo does. A launcher opened before the change (Steam, Heroic, Lutris) gets it once reopened, and a notice at the top of the window offers to reopen it.",
            ),
        },
        "games" => Help {
            icon: "applications-games-symbolic",
            title: i18n("Games"),
            lead: i18n("Your installed games, and the profile that tunes each one."),
            steps: vec![
                if advanced {
                    i18n("Find the game: search by name, or filter by launcher and by whether it has a profile.")
                } else {
                    i18n("Find the game: search by name.")
                },
                i18n(
                    "Open its menu (⋮) and choose Create with Wizard, or Edit when it already has a profile.",
                ),
                if advanced {
                    i18n(
                        "Change only what this game needs. Options left on “General configuration” follow Tuning.",
                    )
                } else {
                    i18n("Change only what this game needs.")
                },
                i18n("Save, then start the game with Launch (Turbo) or from its own launcher."),
            ],
            parts: vec![
                (
                    "view-grid-symbolic",
                    i18n("Game library"),
                    i18n(
                        "Games from Steam, Lutris, Heroic and the application menu, native or Flatpak; only installed ones appear. A green dot is your own profile, blue one that ships with falcond.",
                    ),
                ),
                (
                    "document-edit-symbolic",
                    i18n("Profile editor"),
                    i18n(
                        "The same sections as Tuning (Performance, Display, Image quality, Frame generation, Monitoring, Advanced), for this game only. falcond applies it while the game runs.",
                    ),
                ),
                (
                    "applications-science-symbolic",
                    i18n("AI Graphics"),
                    i18n(
                        "Scans the game (graphics API, the upscalers it ships, anti-cheat, the GPU it renders on) and recommends a plan. Nothing changes until you click Apply, and Restore the game's graphics puts its files back.",
                    ),
                ),
                (
                    "utilities-system-monitor-symbolic",
                    i18n("Measure in this game"),
                    i18n(
                        "Runs the game with and without optimizations, alternating, and calls a change an improvement only when it beats the variation.",
                    ),
                ),
                (
                    "bigame-linux-symbolic",
                    i18n("Game Compatibility"),
                    i18n(
                        "How each game runs on Linux (ProtonDB, or a Linux build on Steam), its anti-cheat as the Are We Anti-Cheat Yet? list says, and how many play it on Steam. Read only with the setting on, kept for offline use, and never asked while a game runs.",
                    ),
                ),
                (
                    "document-open-symbolic",
                    i18n("Import and export"),
                    i18n("Load a profile from a .conf or .toml file, or drop it on the list; export one to share it."),
                ),
            ],
            tip: i18n(
                "falcond recognises a game by the name of its process, as the system monitor shows it, not by its title. When a game without a profile starts with Turbo on, Big Game Mode can offer to create one.",
            ),
        },
        "tuning" => Help {
            icon: "preferences-system-symbolic",
            title: i18n("Tuning"),
            lead: i18n(
                "The general configuration: what every game gets, unless its own profile says otherwise.",
            ),
            steps: Vec::new(),
            parts: vec![
                (
                    "power-profile-performance-symbolic",
                    i18n("Performance"),
                    i18n(
                        "Performance mode, the sched-ext CPU scheduler for games without one of their own, and 3D V-Cache where the processor has it.",
                    ),
                ),
                (
                    "video-display-symbolic",
                    i18n("Display"),
                    i18n(
                        "Gamescope for games started from Big Game Mode: filter, sharpness, render and output sizes. Changing the sizes updates the Steam games that use it.",
                    ),
                ),
                (
                    "image-x-generic-symbolic",
                    i18n("Image quality"),
                    i18n("Wine FSR for Proton games in exclusive fullscreen, and vkBasalt's filters."),
                ),
                (
                    "media-skip-forward-symbolic",
                    i18n("Frame generation"),
                    i18n(
                        "lsfg-vk: the global switch, your Lossless.dll and each game's multiplier. It raises the frame rate you see, not the one the game renders.",
                    ),
                ),
                (
                    "utilities-system-monitor-symbolic",
                    i18n("Monitoring"),
                    i18n("The MangoHud overlay, with styles inspired by the Steam Deck."),
                ),
                (
                    "emblem-system-symbolic",
                    i18n("Advanced"),
                    i18n(
                        "falcond's own settings, the CPU governor, sched-ext availability, the Gamescope options this build accepts, and the environment file.",
                    ),
                ),
                (
                    "dialog-question-symbolic",
                    i18n("Conflicts are always asked"),
                    i18n(
                        "Switching on a technology that does the same job as one already on (Wine FSR, Gamescope's upscaling, OptiScaler, lsfg-vk) asks which to keep. Nothing is settled in silence.",
                    ),
                ),
                (
                    "action-unavailable-symbolic",
                    i18n("Only what works here"),
                    i18n(
                        "What this machine cannot do is shown as not supported or missing, with the command that fixes it, never as a control that does nothing.",
                    ),
                ),
            ],
            tip: i18n(
                "Every change is saved at once. Restore Defaults, in the main menu, puts this page back to the recommended values.",
            ),
        },
        "telemetry" => Help {
            icon: "bigame-telemetry-symbolic",
            title: i18n("Telemetry"),
            lead: i18n("What the computer and every graphics card are doing, second by second."),
            steps: Vec::new(),
            parts: vec![
                (
                    "bigame-cpu-symbolic",
                    i18n("Processor"),
                    i18n(
                        "How busy all its cores are, the fastest core's clock and the average, and its temperature.",
                    ),
                ),
                (
                    "bigame-memory-symbolic",
                    i18n("Memory"),
                    i18n("Memory in use out of the total, and swap."),
                ),
                (
                    "drive-harddisk-symbolic",
                    i18n("Disk"),
                    i18n("How much every disk reads and writes each second, together."),
                ),
                (
                    "network-transmit-receive-symbolic",
                    i18n("Network"),
                    i18n(
                        "The latency to the address chosen in Settings, and what the network cards receive and send.",
                    ),
                ),
                (
                    "video-display-symbolic",
                    i18n("Graphics cards"),
                    i18n(
                        "One card per GPU with its load, temperature, clock, video memory and power, and which one renders the game. Not reported means the driver does not publish that reading.",
                    ),
                ),
            ],
            tip: i18n(
                "Start a game, then come back here with Alt+Tab: the charts show the last minute. While the game has the screen, nothing is read.",
            ),
        },
        "optimization" => Help {
            icon: "speedometer-symbolic",
            title: i18n("Optimization"),
            lead: i18n(
                "What would help this machine and its games, the general configuration, what is really in force, and what is around the game.",
            ),
            steps: vec![
                i18n("Read Overview: each recommendation says whether it is recommended, already adequate, not supported here, or needs a measurement to tell."),
                i18n(
                    "Follow a recommendation's button to the page that changes it, or copy its command. Nothing is applied from the list itself.",
                ),
                i18n("In advanced mode, Tuning holds the general configuration and Details shows what a running game really got."),
            ],
            parts: vec![
                (
                    "speedometer-symbolic",
                    i18n("Overview"),
                    i18n(
                        "The machine at a glance, then the recommendations for its own hardware and packages, with the checks that passed.",
                    ),
                ),
                (
                    "preferences-system-symbolic",
                    i18n("Tuning"),
                    i18n("What every game gets, unless its own profile says otherwise (advanced mode)."),
                ),
                (
                    "view-list-bullet-symbolic",
                    i18n("Details"),
                    i18n(
                        "Each item of performance and of the video pipeline as Active, Configured, Not detected, Off, Missing dependency or Not supported, with the evidence (advanced mode).",
                    ),
                ),
                (
                    "network-wireless-symbolic",
                    i18n("Network and apps"),
                    i18n(
                        "The connection and a DNS comparison, programs competing for the CPU, and Steam launch options that call a missing program. A DNS is never changed, and a program never paused or closed, without you asking.",
                    ),
                ),
            ],
            tip: i18n(
                "There is no button that applies everything: each change is one you choose, on the page that makes it, and can be undone there.",
            ),
        },
        "records" | "crashes" => Help {
            icon: "document-open-recent-symbolic",
            title: i18n("Records"),
            lead: i18n("What happened, kept to read afterwards."),
            steps: Vec::new(),
            parts: vec![
                (
                    "view-list-bullet-symbolic",
                    i18n("Reports"),
                    i18n(
                        "The last Turbo report, item by item, and the support report to paste into a forum or an issue.",
                    ),
                ),
                (
                    "input-gaming-symbolic",
                    i18n("Games that crashed"),
                    i18n(
                        "Each game that closed with an error: when, what showed it, what the game said, and what else was in it. The same extras in every crash of a game are worth leaving out of it.",
                    ),
                ),
                (
                    "utilities-terminal-symbolic",
                    i18n("Logs"),
                    i18n("The journal and log files of a game session (advanced mode)."),
                ),
            ],
            tip: i18n(
                "When a game closes with an error, a notice at the top of the window says so, and the crash is kept here.",
            ),
        },
        "details" => Help {
            icon: "view-list-bullet-symbolic",
            title: i18n("Details"),
            lead: i18n("What is really in force for the game, and how Big Game Mode knows it."),
            steps: Vec::new(),
            parts: vec![
                (
                    "view-list-bullet-symbolic",
                    i18n("Performance and video pipeline"),
                    i18n(
                        "Each item is Active, Waiting for a game, Configured, Not detected, Off, Missing dependency or Not supported. Open a row for what that means, the evidence and the fix.",
                    ),
                ),
            ],
            tip: i18n(
                "Start a game and keep this page open: it is read only while it is on screen, so it costs nothing the rest of the time.",
            ),
        },
        "logs" => Help {
            icon: "utilities-terminal-symbolic",
            title: i18n("Logs"),
            lead: i18n("What matters in a game session, read from the system journal."),
            steps: Vec::new(),
            parts: vec![
                (
                    "view-list-bullet-symbolic",
                    i18n("One view"),
                    i18n(
                        "falcond, Big Game Mode, power-profiles-daemon, scx_loader, Gamescope and the kernel's GPU messages together.",
                    ),
                ),
                (
                    "system-search-symbolic",
                    i18n("Filter and search"),
                    i18n("Show only errors, warnings or one source, or search the text."),
                ),
                (
                    "media-playback-start-symbolic",
                    i18n("Follow"),
                    i18n("New entries appear while the page is open; nothing is read while it is not."),
                ),
                (
                    "document-save-symbolic",
                    i18n("Copy and export"),
                    i18n(
                        "Copy what is shown, or save it to a file with your user name, home folder and host masked.",
                    ),
                ),
            ],
            tip: i18n(
                "When something goes wrong in a game, open Logs right after it: the entries around that moment usually say why.",
            ),
        },
        "settings" => Help {
            icon: "emblem-system-symbolic",
            title: i18n("Settings"),
            lead: i18n("How Big Game Mode looks and behaves, and how to hand falcond back."),
            steps: Vec::new(),
            parts: vec![
                (
                    "preferences-desktop-appearance-symbolic",
                    i18n("Appearance"),
                    i18n("The Default or Gamer theme, light, dark or the desktop's. Only the look changes."),
                ),
                (
                    "system-run-symbolic",
                    i18n("Start in the background at login"),
                    i18n(
                        "In the tray, so games started from Steam are noticed even with the window closed.",
                    ),
                ),
                (
                    "applications-games-symbolic",
                    i18n("Game profiles"),
                    i18n("Whether a profile is offered when a game without one starts with Turbo on."),
                ),
                (
                    "network-wireless-symbolic",
                    i18n("Notifications and ping target"),
                    i18n(
                        "Notifications when a game starts or exits, and the address the Telemetry page pings for its latency chart.",
                    ),
                ),
                (
                    "emblem-synchronizing-symbolic",
                    i18n("Profiles from an older Big Game Mode"),
                    i18n("Profiles that can never match their game, and the fix."),
                ),
                (
                    "bigame-shield-symbolic",
                    i18n("Game Information"),
                    i18n(
                        "Whether ProtonDB, Are We Anti-Cheat Yet? and Steam are asked about your games, and what of it the cards show.",
                    ),
                ),
                (
                    "edit-undo-symbolic",
                    i18n("Control of falcond"),
                    i18n(
                        "Return falcond to exactly the state it was in before Big Game Mode first changed it.",
                    ),
                ),
                (
                    "preferences-other-symbolic",
                    i18n("Show advanced options"),
                    i18n("More pages and settings for people who know their hardware"),
                ),
                (
                    "view-refresh-symbolic",
                    i18n("Restore every game's graphics"),
                    i18n(
                        "Takes OptiScaler and every file AI Graphics placed out of all games, from their backups. Do it before removing Big Game Mode.",
                    ),
                ),
            ],
            tip: i18n("The welcome screen can be opened again from the main menu, under Welcome."),
        },
        "report" => Help {
            icon: "view-list-bullet-symbolic",
            title: i18n("Optimization Report"),
            lead: i18n("What the last switch of Turbo did, item by item, and why."),
            steps: Vec::new(),
            parts: vec![
                (
                    "input-gaming-symbolic",
                    i18n("Right now"),
                    i18n("While a game runs: what is in force for it, read as the page is shown."),
                ),
                (
                    "object-select-symbolic",
                    i18n("Applied and verified"),
                    i18n("Changed, then read back from the system to confirm it took."),
                ),
                (
                    "edit-undo-symbolic",
                    i18n("Put back"),
                    i18n("What was put back when Turbo was turned off."),
                ),
                (
                    "system-users-symbolic",
                    i18n("Managed per game"),
                    i18n("Left to the component that owns it, which sets it for each game."),
                ),
                (
                    "action-unavailable-symbolic",
                    i18n("Skipped, not available, conflicts avoided"),
                    i18n(
                        "Deliberately left alone, not possible on this machine, or a second controller of the same thing that was not used.",
                    ),
                ),
                (
                    "dialog-warning-symbolic",
                    i18n("Did not take effect"),
                    i18n("Attempted, and the system did not change: the reason is on the row."),
                ),
                (
                    "document-send-symbolic",
                    i18n("Support report"),
                    i18n(
                        "Everything a supporter needs about this machine. Your username, home \
                         directory, hostname and public network addresses are removed as the \
                         report is built.",
                    ),
                ),
            ],
            tip: i18n("Each new Turbo report replaces this one."),
        },
        _ => Help {
            icon: "help-about-symbolic",
            title: i18n("Help"),
            lead: i18n("No help available for this view."),
            steps: Vec::new(),
            parts: Vec::new(),
            tip: i18n("The welcome screen can be opened again from the main menu, under Welcome."),
        },
    };
    if !advanced {
        let hidden = [
            i18n("Live readings"),
            i18n("Import and export"),
            i18n("Control of falcond"),
        ];
        help.parts.retain(|(_, name, _)| !hidden.contains(name));
    }
    help
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_page_has_help_of_its_own() {
        let tabs = [
            ("optimization", "tuning"),
            ("optimization", "details"),
            ("records", "reports"),
            ("records", "crashes"),
            ("records", "logs"),
        ];
        let places = crate::window::PAGES
            .iter()
            .map(|p| crate::window::help_key(p, ""))
            .chain(tabs.iter().map(|(p, t)| crate::window::help_key(p, t)));
        for page in places {
            let page = page.as_str();
            for advanced in [false, true] {
                let help = content(page, advanced);
                assert!(!help.parts.is_empty(), "{page} has no help");
                assert!(!help.lead.is_empty() && !help.tip.is_empty(), "{page}");
            }
        }
    }
}
