//! A settings row that holds a whole number.
//!
//! In place of `adw::SpinRow`, which libadwaita 1.10 leaves out of the
//! accessible tree: a screen reader finds neither its title nor its value.

use adw::prelude::*;
use libadwaita as adw;

/// The row, and the spin button at its end.
#[derive(Clone)]
pub struct NumberRow {
    /// What goes into a group.
    pub row: adw::ActionRow,
    spin: gtk4::SpinButton,
}

impl NumberRow {
    /// A row called `title` for the whole numbers from `min` to `max`, `step`
    /// by `step`, starting at `value`.
    pub fn new(title: &str, value: f64, (min, max): (f64, f64), step: f64) -> Self {
        let spin = gtk4::SpinButton::with_range(min, max, step);
        spin.set_value(value);
        spin.set_valign(gtk4::Align::Center);
        spin.update_property(&[gtk4::accessible::Property::Label(title)]);
        // Scrolling the page must not change the number under the pointer.
        let controllers = spin.observe_controllers();
        for i in 0..controllers.n_items() {
            if let Some(scroll) = controllers
                .item(i)
                .and_downcast::<gtk4::EventControllerScroll>()
            {
                scroll.set_propagation_phase(gtk4::PropagationPhase::None);
            }
        }
        let row = adw::ActionRow::builder()
            .title(title)
            .activatable_widget(&spin)
            .build();
        row.add_suffix(&spin);
        Self { row, spin }
    }

    /// What is under the title.
    pub fn set_subtitle(&self, text: &str) {
        self.row.set_subtitle(text);
        self.spin
            .update_property(&[gtk4::accessible::Property::Description(text)]);
    }

    /// The number.
    pub fn value(&self) -> f64 {
        self.spin.value()
    }

    /// Put `value` in.
    pub fn set_value(&self, value: f64) {
        self.spin.set_value(value);
    }

    /// Run `f` with each new number.
    pub fn connect_changed(&self, f: impl Fn(f64) + 'static) {
        self.spin.connect_value_changed(move |spin| f(spin.value()));
    }
}
