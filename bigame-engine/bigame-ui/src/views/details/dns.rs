//! The computer's DNS server, next to the comparison that measures them.
//!
//! One row says which DNS servers the connection to the internet is set to,
//! or why they cannot be changed from here, and offers to put back the
//! settings from before Big Game Mode when it changed them. Each resolver the
//! comparison measured gets a button to make it the connection's first DNS
//! server — after a confirmation that says what changes and how to undo it.
//! The work is `bigame_core::dns_config`, through `NetworkManager` as the user.

use adw::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;

use std::cell::{Cell, RefCell};
use std::net::IpAddr;
use std::rc::Rc;

use bigame_core::dns_config::{
    self, Availability, Backup, Connection, DnsSettings, Kept, Latest, Outcome, SystemResolver,
};
use bigame_core::network::Resolver;
use bigame_core::text::Text;

use crate::i18n::{error_text, i18n, tr};
use crate::widgets::{info, toast};

/// What was last read about the connection.
#[derive(Default)]
struct Known {
    /// The connection, when its DNS can be changed.
    connection: Option<Connection>,
    /// Its DNS settings then.
    settings: Option<DnsSettings>,
    /// The one whose previous settings can be put back: the same, or another
    /// changed before.
    restorable: Option<Connection>,
}

/// What one look at the network says.
struct Reading {
    availability: Availability,
    /// Of the connection whose DNS can be changed.
    in_use: Option<(anyhow::Result<DnsSettings>, anyhow::Result<Option<Backup>>)>,
    /// The newest backup, when that connection has none.
    elsewhere: Option<Latest>,
}

impl Reading {
    /// Runs `nmcli`: call it off the main thread.
    fn take() -> Self {
        let availability = dns_config::availability();
        let in_use = match &availability {
            Availability::Ready(c) => {
                Some((dns_config::current(c), dns_config::load_backup(&c.uuid)))
            }
            Availability::Unavailable(_) => None,
        };
        let elsewhere = match &in_use {
            None | Some((_, Ok(None))) => Some(dns_config::latest_backup()),
            Some(_) => None,
        };
        Self {
            availability,
            in_use,
            elsewhere,
        }
    }
}

/// The row that shows the computer's DNS, and the buttons that change it.
pub struct ComputerDns {
    row: adw::ActionRow,
    restore: gtk4::Button,
    known: RefCell<Known>,
    /// The "Use" buttons on the measured resolvers, and their server.
    buttons: RefCell<Vec<(gtk4::Button, IpAddr)>>,
    /// What the last change was verified to do, shown under the row.
    note: RefCell<Option<String>>,
    /// While a change or a restore runs, no other may start.
    busy: Cell<bool>,
}

impl ComputerDns {
    /// The row, read in the background once it exists.
    pub fn new() -> Rc<Self> {
        let row = adw::ActionRow::builder()
            // It names the connection, which is whatever its owner called it.
            .use_markup(false)
            .title(i18n("This computer's DNS"))
            .subtitle(i18n("Checking…"))
            .build();
        let restore = gtk4::Button::builder()
            .label(i18n("Restore previous"))
            .valign(gtk4::Align::Center)
            .visible(false)
            .build();
        row.add_suffix(&restore);
        row.add_suffix(&info::button(
            &i18n("This computer's DNS"),
            &i18n(
                "The DNS servers of the network connection that carries your traffic, as NetworkManager has them. \"Use\" on a measured resolver makes it the first one, and the servers your router hands out are no longer used. Before the first change, the connection's DNS settings are saved in ~/.local/state/bigame-mode/network; \"Restore previous\" puts them back and removes the copy. A faster lookup does not lower the latency of a game once it has connected.",
            ),
        ));
        let this = Rc::new(Self {
            row,
            restore,
            known: RefCell::new(Known::default()),
            buttons: RefCell::new(Vec::new()),
            note: RefCell::new(None),
            busy: Cell::new(false),
        });
        {
            let weak = Rc::downgrade(&this);
            this.restore.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.ask_restore();
                }
            });
        }
        {
            let weak = Rc::downgrade(&this);
            glib::spawn_future_local(async move {
                let read = gio::spawn_blocking(Reading::take).await;
                if let Some(this) = weak.upgrade() {
                    this.show(read.ok());
                }
            });
        }
        this
    }

    /// The row to place on the page.
    pub fn row(&self) -> &adw::ActionRow {
        &self.row
    }

    /// Forget the buttons of a comparison that is being measured again.
    pub fn clear_buttons(&self) {
        self.buttons.borrow_mut().clear();
    }

    /// A button making `resolver` the computer's DNS server, or `None` for an
    /// address that cannot serve as one from any network: loopback (a local
    /// cache such as systemd-resolved's stub) or IPv6 link-local.
    pub fn use_button(self: &Rc<Self>, resolver: &Resolver) -> Option<gtk4::Button> {
        let address = resolver.address;
        let usable = match address {
            IpAddr::V4(a) => !a.is_loopback() && !a.is_unspecified(),
            IpAddr::V6(a) => !a.is_loopback() && !a.is_unspecified() && !a.is_unicast_link_local(),
        };
        if !usable {
            return None;
        }
        let button = gtk4::Button::builder()
            .label(i18n("Use"))
            .tooltip_text(i18n("Make it this computer's DNS server"))
            .valign(gtk4::Align::Center)
            .css_classes(["flat"])
            .build();
        let name = resolver.name.clone();
        let weak = Rc::downgrade(self);
        button.connect_clicked(move |b| {
            if let Some(this) = weak.upgrade() {
                this.confirm(b, &name, address);
            }
        });
        self.buttons.borrow_mut().push((button.clone(), address));
        self.show_buttons();
        Some(button)
    }

    /// Read the connection and its settings again, off the main thread.
    async fn refresh(&self) {
        self.show(gio::spawn_blocking(Reading::take).await.ok());
    }

    fn set_busy(&self, busy: bool) {
        self.busy.set(busy);
        self.restore.set_sensitive(!busy);
        self.show_buttons();
    }

    fn show(&self, read: Option<Reading>) {
        let mut known = Known::default();
        let mut lines = Vec::new();
        match read {
            None => lines.push(i18n("Could not read the network settings")),
            Some(read) => {
                match read.availability {
                    Availability::Unavailable(why) => lines.push(tr(&why)),
                    Availability::Ready(connection) => known.connection = Some(connection),
                }
                if let (Some(connection), Some((settings, backup))) =
                    (&known.connection, read.in_use)
                {
                    lines.push(format!(
                        "{} ({}): {}",
                        connection.name,
                        connection.device,
                        settings.as_ref().map_or_else(error_text, servers_text)
                    ));
                    if self.backup_lines(&mut lines, &backup, settings.as_ref().ok()) {
                        known.restorable = Some(connection.clone());
                    }
                    known.settings = settings.ok();
                }
                if let Some(latest) = read.elsewhere {
                    if let Some(backup) = latest.backup {
                        lines.push(Text::fill(
                            &i18n(
                                "Big Game Mode set %s on the connection “%s”; its previous settings are kept",
                            ),
                            &[backup.applied.clone(), backup.name.clone()],
                        ));
                        known.restorable = Some(backup.connection());
                    }
                    lines.extend(latest.unreadable.as_ref().map(unreadable));
                }
            }
        }
        self.row.set_subtitle(&lines.join("\n"));
        self.restore.set_visible(known.restorable.is_some());
        *self.known.borrow_mut() = known;
        self.show_buttons();
    }

    /// What the connection's own backup adds to the row. Returns whether there
    /// is one to restore.
    fn backup_lines(
        &self,
        lines: &mut Vec<String>,
        backup: &anyhow::Result<Option<Backup>>,
        settings: Option<&DnsSettings>,
    ) -> bool {
        match backup {
            Ok(Some(b)) => {
                let changed = settings.is_some_and(|s| b.changed_since(s));
                lines.push(
                    if changed {
                        i18n("Big Game Mode set %s, and the DNS was changed again since; the settings from before are kept")
                    } else {
                        i18n("Big Game Mode set %s; the previous settings are kept")
                    }
                    .replace("%s", &b.applied),
                );
                if changed {
                    self.note.borrow_mut().take();
                }
                lines.extend(self.note.borrow().clone());
                true
            }
            Ok(None) => false,
            Err(e) => {
                lines.push(unreadable(e));
                false
            }
        }
    }

    /// Offer "Use" only where it can work, and not for the server already
    /// first with the automatic ones ignored.
    fn show_buttons(&self) {
        let known = self.known.borrow();
        for (button, address) in self.buttons.borrow().iter() {
            button.set_visible(known.connection.is_some());
            let in_use = known
                .settings
                .as_ref()
                .is_some_and(|s| is_primary(s, *address));
            button.set_sensitive(!in_use && !self.busy.get());
            button.set_label(&if in_use { i18n("In use") } else { i18n("Use") });
        }
    }

    /// Ask before changing the system's network settings.
    fn confirm(self: &Rc<Self>, button: &gtk4::Button, name: &str, server: IpAddr) {
        let Some(connection) = self.known.borrow().connection.clone() else {
            return;
        };
        let dialog = adw::AlertDialog::builder()
            .heading(i18n("Use %s as this computer's DNS?").replace("%s", name))
            .body(
                Text::fill(
                    &i18n(
                        "This changes the system's network settings for the connection “%s”: %s becomes its first DNS server, and the servers handed out automatically are no longer used. The current settings are saved first; “Restore previous” under Optimization › Network and apps puts them back.",
                    ),
                    &[connection.name.clone(), server.to_string()],
                ),
            )
            .build();
        dialog.add_response("cancel", &i18n("Cancel"));
        dialog.add_response("apply", &i18n("Change DNS"));
        dialog.set_response_appearance("apply", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        let this = Rc::clone(self);
        let feedback = button.clone();
        dialog.connect_response(None, move |_, response| {
            if response == "apply" {
                this.apply(&feedback, connection.clone(), server);
            }
        });
        dialog.present(Some(button));
    }

    fn apply(self: &Rc<Self>, feedback: &gtk4::Button, connection: Connection, server: IpAddr) {
        self.set_busy(true);
        self.note.borrow_mut().take();
        let this = Rc::clone(self);
        let feedback = feedback.clone();
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || dns_config::apply(&connection, server)).await;
            let server = server.to_string();
            let text = match result {
                Ok(Ok(outcome)) => {
                    let (short, verified) = verification(&outcome, &server);
                    *this.note.borrow_mut() = Some(verified);
                    short
                }
                Ok(Err(e)) => {
                    crate::i18n::labelled(&i18n("Could not change the DNS"), &error_text(&e))
                }
                Err(_) => i18n("Could not change the DNS"),
            };
            toast::show(&feedback, &text);
            this.refresh().await;
            this.set_busy(false);
        });
    }

    /// Restore, after a question when there is more than one way back or it
    /// undoes what was set elsewhere since.
    fn ask_restore(self: &Rc<Self>) {
        let Some(connection) = self.known.borrow().restorable.clone() else {
            return;
        };
        self.set_busy(true);
        let this = Rc::clone(self);
        glib::spawn_future_local(async move {
            let asked = connection.clone();
            let question = gio::spawn_blocking(move || {
                let Some(backup) = dns_config::load_backup(&asked.uuid)? else {
                    return Ok(None);
                };
                Ok(question(&backup, &dns_config::current(&asked)?))
            })
            .await;
            let kept = match question {
                Ok(Ok(None)) => Some(Kept::Original),
                Ok(Ok(Some(question))) => this.answer(&connection.name, &question).await,
                Ok(Err(e)) => {
                    toast::show(&this.row, &not_restored(Some(&e)));
                    None
                }
                Err(_) => {
                    toast::show(&this.row, &not_restored(None));
                    None
                }
            };
            if let Some(kept) = kept {
                this.restore(connection, kept).await;
            }
            this.refresh().await;
            this.set_busy(false);
        });
    }

    /// Which settings to put back, or `None` to leave everything as it is.
    async fn answer(&self, connection: &str, question: &Question) -> Option<Kept> {
        let original = servers_text(&question.original);
        let (heading, body) = match &question.by_hand {
            Some(by_hand) => (
                i18n("Which DNS settings should come back?"),
                Text::fill(
                    &i18n(
                        "Before Big Game Mode, the DNS of the connection “%s” was: %s. Set by hand later: %s. Either one replaces what is set now.",
                    ),
                    &[connection.to_owned(), original, servers_text(by_hand)],
                ),
            ),
            None => (
                i18n("Undo the DNS change made since?"),
                Text::fill(
                    &i18n(
                        "The DNS of the connection “%s” was changed after Big Game Mode set it. Restoring replaces that change with the settings from before Big Game Mode: %s.",
                    ),
                    &[connection.to_owned(), original],
                ),
            ),
        };
        let dialog = adw::AlertDialog::builder()
            .heading(heading)
            .body(body)
            .build();
        dialog.add_response("cancel", &i18n("Cancel"));
        if question.by_hand.is_some() {
            dialog.add_response("by-hand", &i18n("Set by hand"));
            dialog.add_response("original", &i18n("Before Big Game Mode"));
        } else {
            dialog.add_response("original", &i18n("Restore previous"));
        }
        dialog.set_response_appearance("original", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        match dialog.choose_future(&self.restore).await.as_str() {
            "original" => Some(Kept::Original),
            "by-hand" => Some(Kept::ByHand),
            _ => None,
        }
    }

    async fn restore(&self, connection: Connection, kept: Kept) {
        self.note.borrow_mut().take();
        let result = gio::spawn_blocking(move || dns_config::restore(&connection, kept)).await;
        let text = match result {
            Ok(Ok(Some(_))) => match kept {
                Kept::Original => i18n("The previous DNS settings are back"),
                Kept::ByHand => i18n("The DNS settings set by hand are back"),
            },
            Ok(Ok(None)) => i18n("There was nothing to restore"),
            Ok(Err(e)) => not_restored(Some(&e)),
            Err(_) => not_restored(None),
        };
        toast::show(&self.row, &text);
    }
}

/// What to ask before a restore: the settings each answer leaves.
struct Question {
    original: DnsSettings,
    by_hand: Option<DnsSettings>,
}

/// `None` when the original settings can come back unasked: what is set now is
/// Big Game Mode's, and nothing set by hand is kept.
fn question(backup: &Backup, current: &DnsSettings) -> Option<Question> {
    let by_hand = backup
        .restored(Kept::ByHand, current)
        .filter(|by_hand| by_hand != current);
    if by_hand.is_none() && !backup.changed_since(current) {
        return None;
    }
    Some(Question {
        original: backup.restored(Kept::Original, current)?,
        by_hand,
    })
}

/// What an apply left in place: a short line for the toast and the one kept
/// under the row, both read back rather than assumed.
fn verification(outcome: &Outcome, server: &str) -> (String, String) {
    match &outcome.system {
        SystemResolver::Uses => {
            let text = i18n("%s is now this computer's DNS server").replace("%s", server);
            (text.clone(), text)
        }
        SystemResolver::Other(servers) => (
            i18n("%s is set, but another program decides the lookups").replace("%s", server),
            Text::fill(
                &i18n(
                    "NetworkManager uses %s, but this computer's lookups go to %s, which another program (a VPN, for example) sets in /etc/resolv.conf",
                ),
                &[server.to_owned(), servers.join(", ")],
            ),
        ),
        SystemResolver::Unknown if outcome.device_ok => {
            let text = i18n("%s is now this connection's DNS server").replace("%s", server);
            (text.clone(), text)
        }
        SystemResolver::Unknown => {
            let text = i18n(
                "%s was saved for the connection, but NetworkManager does not report it in use yet",
            )
            .replace("%s", server);
            (text.clone(), text)
        }
    }
}

fn unreadable(e: &anyhow::Error) -> String {
    crate::i18n::labelled(
        &i18n("The backup of the previous settings cannot be read"),
        &error_text(e),
    )
}

fn not_restored(why: Option<&anyhow::Error>) -> String {
    let failed = i18n("Could not restore the previous DNS settings");
    match why {
        Some(e) => crate::i18n::labelled(&failed, &error_text(e)),
        None => failed,
    }
}

/// Whether `server` is first in its family's list with the automatic ones
/// ignored: what "Use" would make it.
fn is_primary(settings: &DnsSettings, server: IpAddr) -> bool {
    let (list, ignore) = if server.is_ipv4() {
        (&settings.ipv4_dns, settings.ipv4_ignore_auto_dns)
    } else {
        (&settings.ipv6_dns, settings.ipv6_ignore_auto_dns)
    };
    ignore
        && list
            .first()
            .and_then(|e| e.split('#').next())
            .and_then(|a| a.parse::<IpAddr>().ok())
            == Some(server)
}

/// The servers a connection is set to, for its row.
fn servers_text(settings: &DnsSettings) -> String {
    let mut parts: Vec<String> = settings
        .ipv4_dns
        .iter()
        .chain(&settings.ipv6_dns)
        .cloned()
        .collect();
    // Automatic servers come from the network when it connects; they are
    // not in the profile, so they are named rather than listed.
    if !settings.ipv4_ignore_auto_dns {
        parts.push(i18n("automatic"));
    } else if !settings.ipv6_ignore_auto_dns {
        parts.push(i18n("automatic IPv6"));
    }
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_restore_asks_when_there_is_something_to_lose() {
        let set = |dns: &[&str]| DnsSettings {
            ipv4_dns: dns.iter().map(|s| (*s).to_owned()).collect(),
            ..DnsSettings::default()
        };
        let (original, ours, by_hand) = (set(&["1.1.1.1"]), set(&["8.8.8.8"]), set(&["4.4.4.4"]));
        let mut backup = Backup {
            uuid: String::new(),
            name: String::new(),
            taken_at: 0,
            applied: "8.8.8.8".into(),
            previous: original.clone(),
            by_hand: None,
            written: vec![ours.clone()],
        };
        assert!(question(&backup, &ours).is_none());
        let asked = question(&backup, &by_hand).unwrap();
        assert_eq!((asked.original, asked.by_hand), (original, None));

        backup.by_hand = Some(by_hand.clone());
        assert_eq!(
            question(&backup, &ours).unwrap().by_hand,
            Some(by_hand.clone())
        );
        // It is what is set: only the original is another way.
        assert_eq!(question(&backup, &by_hand).unwrap().by_hand, None);
    }

    #[test]
    fn a_server_is_primary_only_when_first_with_automatic_ones_ignored() {
        let mut s = DnsSettings {
            ipv4_dns: vec!["1.1.1.1".into(), "1.0.0.1".into()],
            ..DnsSettings::default()
        };
        let cf: IpAddr = "1.1.1.1".parse().unwrap();
        assert!(!is_primary(&s, cf), "DHCP's servers still come along");
        s.ipv4_ignore_auto_dns = true;
        assert!(is_primary(&s, cf));
        assert!(!is_primary(&s, "1.0.0.1".parse().unwrap()));
        s.ipv4_dns[0] = "1.1.1.1#cloudflare-dns.com".into();
        assert!(is_primary(&s, cf));
        assert!(!is_primary(&s, "2606:4700:4700::1111".parse().unwrap()));
    }
}
