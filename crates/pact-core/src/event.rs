//! What a device's event is about, so the server knows whom to tell.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EventKind {
    /// For the record: started, rules applied, a normal shutdown.
    #[default]
    Info,
    /// Something to look at: Pact stopped by someone, rules refused, a file
    /// tampered with, apps it couldn't close.
    Problem,
    /// A budget warning or limit, as shown to whoever uses the device.
    Limit,
}

impl EventKind {
    pub fn is_info(&self) -> bool {
        *self == EventKind::Info
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_is_the_default_and_others_are_lowercase() {
        assert_eq!(EventKind::default(), EventKind::Info);
        assert_eq!(
            serde_json::to_string(&EventKind::Problem).unwrap(),
            "\"problem\""
        );
        assert_eq!(
            serde_json::from_str::<EventKind>("\"limit\"").unwrap(),
            EventKind::Limit
        );
    }
}
