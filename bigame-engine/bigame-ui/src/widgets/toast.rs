//! Toast notification helpers.

use adw::prelude::*;
use libadwaita as adw;

/// A toast that says `text` as it is: error texts, file and game names carry
/// `&` and `<`, which markup would turn into an empty pill.
#[expect(clippy::disallowed_methods, reason = "every toast is built here")]
#[must_use]
pub fn plain(text: &str) -> adw::Toast {
    adw::Toast::builder().title(text).use_markup(false).build()
}

/// Where a toast about `widget` shows: the overlay around it, or the one of
/// the window in front once its page was left. Without either, the log says
/// what went unsaid.
pub fn overlay_for(widget: &impl IsA<gtk4::Widget>, message: &str) -> Option<adw::ToastOverlay> {
    let overlay = find_overlay(widget).or_else(in_front);
    if overlay.is_none() {
        tracing::warn!(message, "no window to say this in");
    }
    overlay
}

/// The toast overlay of the window in front.
pub fn in_front() -> Option<adw::ToastOverlay> {
    let app = gtk4::gio::Application::default().and_downcast::<gtk4::Application>()?;
    in_window(&app.active_window()?)
}

/// Find the nearest `AdwToastOverlay` ancestor of a widget.
pub fn find_overlay(widget: &impl IsA<gtk4::Widget>) -> Option<adw::ToastOverlay> {
    let mut current = widget.ancestor(adw::ToastOverlay::static_type());
    while let Some(w) = current {
        if let Ok(overlay) = w.clone().downcast::<adw::ToastOverlay>() {
            return Some(overlay);
        }
        current = w.ancestor(adw::ToastOverlay::static_type());
    }
    None
}

/// The toast overlay in `window`: for a caller with no widget inside it. One
/// in the dialog open there comes first; a dialog being closed is still among
/// the window's widgets, and takes its toasts with it.
pub fn in_window(window: &gtk4::Window) -> Option<adw::ToastOverlay> {
    let mut left: Vec<_> = match window.downcast_ref::<adw::ApplicationWindow>() {
        Some(window) => {
            let dialog = window.visible_dialog().and_then(|dialog| dialog.child());
            window.content().into_iter().chain(dialog).collect()
        }
        None => window.child().into_iter().collect(),
    };
    while let Some(w) = left.pop() {
        if let Some(overlay) = w.downcast_ref::<adw::ToastOverlay>() {
            return Some(overlay.clone());
        }
        left.extend(std::iter::successors(
            w.first_child(),
            gtk4::prelude::WidgetExt::next_sibling,
        ));
    }
    None
}

/// Show a toast message by searching for the nearest `ToastOverlay`.
pub fn show(widget: &impl IsA<gtk4::Widget>, message: &str) {
    if let Some(overlay) = overlay_for(widget, message) {
        overlay.add_toast(plain(message));
    }
}

/// Show `message` until the returned toast is dismissed: work under way.
pub fn working(widget: &impl IsA<gtk4::Widget>, message: &str) -> adw::Toast {
    let toast = plain(message);
    toast.set_timeout(0);
    toast.set_priority(adw::ToastPriority::High);
    if let Some(overlay) = overlay_for(widget, message) {
        overlay.add_toast(toast.clone());
    }
    toast
}

/// A toast with one button, which runs `action` when pressed.
pub fn with_action(
    widget: &impl IsA<gtk4::Widget>,
    message: &str,
    button: &str,
    action: impl Fn() + 'static,
) {
    let Some(overlay) = overlay_for(widget, message) else {
        return;
    };
    let toast = plain(message);
    toast.set_button_label(Some(button));
    toast.set_timeout(0);
    toast.connect_button_clicked(move |_| action());
    overlay.add_toast(toast);
}

/// Say that something failed: a short toast with the message, and a
/// *Details* button that shows the technical text. It does not wait for the
/// toasts already there. The full error also goes to the log.
pub fn error(widget: &impl IsA<gtk4::Widget>, message: &str, details: &str) {
    refused(widget, message, details);
}

/// [`error`] for an action the person tries again: its toast is dismissed
/// then, or the old answer would still stand beside the new one.
pub fn refused(
    widget: &impl IsA<gtk4::Widget>,
    message: &str,
    details: &str,
) -> Option<adw::Toast> {
    tracing::warn!(message, details, "shown to the user");
    let overlay = overlay_for(widget, message)?;
    let toast = plain(message);
    toast.set_timeout(8);
    toast.set_priority(adw::ToastPriority::High);
    if !details.is_empty() {
        add_details(&toast, &overlay, message, details);
    }
    overlay.add_toast(toast.clone());
    Some(toast)
}

/// Characters one line of a toast holds in the main window; the rest is cut.
const LINE: usize = 80;

/// A toast for `overlay` that says what a change did. A text longer than a
/// toast's one line, as one that names files is, stays until it is read, with
/// *Details* to see it whole.
#[must_use]
pub fn result(overlay: &adw::ToastOverlay, text: &str) -> adw::Toast {
    let toast = plain(text);
    if text.chars().count() > LINE {
        toast.set_timeout(0);
        add_details(&toast, overlay, &crate::i18n::i18n("Details"), text);
    }
    toast
}

/// Give `toast` a *Details* button that shows `body` in a dialog.
fn add_details(toast: &adw::Toast, overlay: &adw::ToastOverlay, heading: &str, body: &str) {
    toast.set_button_label(Some(&crate::i18n::i18n("Details")));
    let (heading, body) = (heading.to_owned(), body.to_owned());
    let anchor = overlay.downgrade();
    toast.connect_button_clicked(move |_| {
        let dialog = adw::AlertDialog::builder()
            .heading(&heading)
            .body(&body)
            .build();
        dialog.add_response("close", &crate::i18n::i18n("Close"));
        dialog.present(anchor.upgrade().as_ref());
    });
}
