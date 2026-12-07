//! What the agent needs from the operating system. Everything else is shared.

pub use pact_core::Sample;

/// A running program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Process {
    pub pid: u32,
    /// The program's file name, such as `vlc.exe` on Windows or `vlc` on Linux.
    pub exe: String,
}

/// A button on a message, opening a page of the dashboard in the browser.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub label: String,
    pub url: String,
}

pub trait Platform {
    /// What's in front in each session someone is using, and how long they've
    /// been idle there.
    fn samples(&mut self) -> Vec<Sample>;

    /// Every running program the agent can see.
    fn processes(&mut self) -> Vec<Process>;

    /// Closes a program. Returns whether that worked or was under way.
    fn terminate(&mut self, process: &Process) -> bool;

    /// Shows a message to whoever is using the device, without waiting.
    fn notify(&mut self, text: &str);

    /// A message with a button that opens a page, such as "More time…".
    /// Platforms without buttons show only the text.
    fn notify_with_link(&mut self, text: &str, link: &Link) {
        let _ = link;
        self.notify(text);
    }

    /// Locks every session. Called again every `relock_seconds` during night
    /// mode, so it should do nothing if the screen is still locked.
    fn lock(&mut self);
}
