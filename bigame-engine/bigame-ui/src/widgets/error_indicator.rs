#![expect(
    clippy::type_complexity,
    clippy::too_many_arguments,
    reason = "a stored callback over GTK widgets; the setter takes one argument per part of the dialog"
)]
use crate::i18n::i18n;
use adw::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;
use std::cell::RefCell;
use std::rc::Rc;

/// What the indicator's dialog says and offers.
#[derive(Clone, Default)]
struct Problem {
    title: String,
    message: String,
    solution: String,
    /// The button's label and the command it runs.
    action: Option<(String, Vec<String>)>,
    /// The button's label and the text it copies.
    copy: Option<(String, String)>,
}

/// A button that shows a prominent error indicator when something is wrong.
pub struct ErrorIndicator {
    button: gtk4::Button,
    problem: Rc<RefCell<Problem>>,
    /// Called once the action's command has ended, however it ended.
    action_done: Rc<RefCell<Option<Rc<dyn Fn()>>>>,
}

impl ErrorIndicator {
    pub fn new() -> Self {
        let button = gtk4::Button::builder()
            .icon_name("dialog-warning-symbolic")
            .css_classes(["error-indicator", "circular"])
            .visible(false)
            .build();

        let problem = Rc::new(RefCell::new(Problem::default()));
        let shown = Rc::clone(&problem);
        let action_done: Rc<RefCell<Option<Rc<dyn Fn()>>>> = Rc::default();
        let done = Rc::clone(&action_done);

        button.connect_clicked(move |btn| {
            let win = btn.root().and_then(|r| r.downcast::<gtk4::Window>().ok());
            let Problem {
                title,
                message,
                solution,
                action,
                copy,
            } = shown.borrow().clone();

            let dialog = adw::AlertDialog::builder()
                .heading(title)
                .body(format!(
                    "{}\n\n<b>{}</b>\n{}",
                    glib::markup_escape_text(&message),
                    i18n("What to do"),
                    glib::markup_escape_text(&solution)
                ))
                .body_use_markup(true)
                .close_response("close")
                .default_response("close")
                .build();

            dialog.add_response("close", &i18n("Close"));

            if let Some((label, _)) = &action {
                dialog.add_response("action", label);
                dialog.set_response_appearance("action", adw::ResponseAppearance::Suggested);
            }
            if let Some((label, _)) = &copy {
                dialog.add_response("copy", label);
            }

            if action.is_some() || copy.is_some() {
                let (button, done) = (btn.clone(), Rc::clone(&done));
                dialog.connect_response(None, move |_, response| {
                    if response == "action" {
                        if let Some((_, cmd)) = &action {
                            run_action(&button, cmd.clone(), done.borrow().clone());
                        }
                    } else if response == "copy"
                        && let Some((_, text)) = &copy
                        && let Some(display) = gtk4::gdk::Display::default()
                    {
                        display.clipboard().set_text(text);
                        crate::widgets::toast::show(&button, &i18n("Copied"));
                    }
                });
            }

            match win.as_ref() {
                Some(w) => dialog.present(Some(&w.clone())),
                None => dialog.present(None::<&gtk4::Window>),
            }
        });

        Self {
            button,
            problem,
            action_done,
        }
    }

    pub fn widget(&self) -> &gtk4::Button {
        &self.button
    }

    /// Call `f` once the action's command has ended, to read the state again.
    pub fn connect_action_done(&self, f: impl Fn() + 'static) {
        *self.action_done.borrow_mut() = Some(Rc::new(f));
    }

    pub fn set_error(&self, title: &str, msg: &str, solution: &str) {
        self.show(Problem {
            title: title.to_owned(),
            message: msg.to_owned(),
            solution: solution.to_owned(),
            ..Problem::default()
        });
    }

    /// Set error with install action and optional copy-command action.
    pub fn set_error_with_action_and_copy(
        &self,
        title: &str,
        msg: &str,
        solution: &str,
        action_label: &str,
        cmd: Vec<String>,
        copy_label: &str,
        copy_text: &str,
    ) {
        self.show(Problem {
            title: title.to_owned(),
            message: msg.to_owned(),
            solution: solution.to_owned(),
            action: Some((action_label.to_owned(), cmd)),
            copy: Some((copy_label.to_owned(), copy_text.to_owned())),
        });
    }

    fn show(&self, problem: Problem) {
        // While its action runs the button says that instead.
        if self.button.get_sensitive() {
            self.button.set_tooltip_text(Some(&problem.title));
            self.button
                .update_property(&[gtk4::accessible::Property::Label(&problem.title)]);
        }
        *self.problem.borrow_mut() = problem;
        self.button.set_visible(true);
    }

    pub fn clear(&self) {
        self.button.set_visible(false);
    }
}

/// Run the action's command off the main thread and say how it ended: an
/// install cancelled at the password prompt, a locked package database or a
/// conflict is a failure the user has to hear about.
fn run_action(button: &gtk4::Button, cmd: Vec<String>, done: Option<Rc<dyn Fn()>>) {
    let Some((prog, args)) = cmd.split_first().map(|(p, a)| (p.clone(), a.to_vec())) else {
        return;
    };
    let button = button.clone();
    // One installation at a time, and Quit waits for it.
    let busy = crate::app::Busy::hold();
    let installing = i18n("Installing the missing packages…");
    let icon = button.icon_name();
    let tooltip = button.tooltip_text();
    button.set_child(Some(&adw::Spinner::new()));
    button.set_tooltip_text(Some(&installing));
    button.update_property(&[gtk4::accessible::Property::Label(&installing)]);
    button.set_sensitive(false);
    glib::spawn_future_local(async move {
        let shown = cmd.join(" ");
        let ended =
            gio::spawn_blocking(move || std::process::Command::new(prog).args(args).status()).await;
        let failure = match ended {
            Ok(Ok(status)) if status.success() => None,
            Ok(Ok(status)) => Some(match status.code() {
                Some(code) => i18n("%s ended with exit code %d")
                    .replace("%s", &shown)
                    .replace("%d", &code.to_string()),
                None => i18n("%s was stopped by a signal").replace("%s", &shown),
            }),
            Ok(Err(e)) => Some(format!("{shown}: {e}")),
            Err(_) => Some(i18n("the worker thread stopped")),
        };
        drop(busy);
        if let Some(icon) = icon {
            button.set_icon_name(&icon);
        }
        button.set_tooltip_text(tooltip.as_deref());
        button.update_property(&[gtk4::accessible::Property::Label(
            tooltip.as_deref().unwrap_or_default(),
        )]);
        button.set_sensitive(true);
        if let Some(details) = failure {
            tracing::warn!(command = %shown, error = %details, "the missing packages were not installed");
            let dialog = adw::AlertDialog::new(
                Some(&i18n("Could not install the missing packages")),
                Some(&details),
            );
            dialog.add_response("close", &i18n("Close"));
            dialog.present(button.root().as_ref());
        }
        if let Some(done) = done {
            done();
        }
    });
}
