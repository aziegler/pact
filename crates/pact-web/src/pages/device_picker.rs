//! The device menu shared by Today and History. The choice is kept while
//! moving between them, and ignored for a person without that device.

use std::collections::BTreeSet;

use dioxus::prelude::*;

use crate::{Viewing, use_viewing};

/// The device chosen, if it's one of `devices`; None means all of them.
/// Not a hook, so it can be called after a page's early returns.
pub fn chosen(devices: &BTreeSet<String>) -> Option<String> {
    let viewing: Viewing = consume_context();
    let device = viewing.device.read().clone();
    device.filter(|name| devices.contains(name))
}

/// A menu of the person's devices, shown only when they have more than one.
#[component]
pub fn DevicePicker(devices: BTreeSet<String>) -> Element {
    let mut device = use_viewing().device;
    let selected = device.read().clone().filter(|name| devices.contains(name));
    if devices.len() < 2 {
        return rsx! {};
    }
    rsx! {
        label { class: "inline",
            "Device"
            select {
                value: selected.unwrap_or_default(),
                onchange: move |e| {
                    let value = e.value();
                    device.set((!value.is_empty()).then_some(value));
                },
                option { value: "", "All devices" }
                for name in devices.iter() {
                    option { key: "{name}", value: "{name}", "{name}" }
                }
            }
        }
    }
}
