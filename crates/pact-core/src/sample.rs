//! What a helper reports to the service: one short text line per second.

/// What a helper sees in its session: the program on screen, how long since
/// the last keyboard or mouse input, and the programs playing sound.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Sample {
    pub foreground_exe: String,
    pub idle_seconds: u64,
    /// Programs playing sound, in front or not: a video playing behind
    /// another window, or on a second screen, counts too.
    pub playing: Vec<String>,
}

fn clean(name: &str) -> String {
    name.chars().filter(|c| !c.is_control()).collect()
}

impl Sample {
    /// One line: idle seconds, a tab, the program file name, then a tab
    /// before each program playing sound.
    pub fn encode(&self) -> String {
        let mut line = format!("{}\t{}", self.idle_seconds, clean(&self.foreground_exe));
        for name in &self.playing {
            line.push('\t');
            line.push_str(&clean(name));
        }
        line.push('\n');
        line
    }

    pub fn decode(line: &str) -> Option<Sample> {
        let mut parts = line.trim_end_matches(['\r', '\n']).split('\t');
        let idle = parts.next()?.parse().ok()?;
        let exe = parts.next()?.to_owned();
        Some(Sample {
            foreground_exe: exe,
            idle_seconds: idle,
            playing: parts.filter(|p| !p.is_empty()).map(str::to_owned).collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let sample = Sample {
            foreground_exe: "League of Legends.exe".into(),
            idle_seconds: 42,
            playing: Vec::new(),
        };
        assert_eq!(sample.encode(), "42\tLeague of Legends.exe\n");
        assert_eq!(Sample::decode(&sample.encode()), Some(sample));

        let sample = Sample {
            foreground_exe: "explorer.exe".into(),
            idle_seconds: 600,
            playing: vec!["vlc.exe".into(), "firefox.exe".into()],
        };
        assert_eq!(sample.encode(), "600\texplorer.exe\tvlc.exe\tfirefox.exe\n");
        assert_eq!(Sample::decode(&sample.encode()), Some(sample));
    }

    #[test]
    fn nothing_on_screen_is_an_empty_name() {
        let sample = Sample {
            foreground_exe: String::new(),
            idle_seconds: 0,
            playing: Vec::new(),
        };
        assert_eq!(Sample::decode(&sample.encode()), Some(sample));
    }

    #[test]
    fn control_characters_cannot_break_the_line() {
        let sample = Sample {
            foreground_exe: "a\nb\tc.exe".into(),
            idle_seconds: 1,
            playing: Vec::new(),
        };
        assert_eq!(sample.encode(), "1\tabc.exe\n");
    }

    #[test]
    fn malformed_lines_are_ignored() {
        for line in ["", "\n", "abc\tx.exe\n", "12 x.exe\n", "-1\tx.exe\n"] {
            assert_eq!(Sample::decode(line), None, "{line:?}");
        }
    }

    #[test]
    fn windows_line_endings_are_accepted() {
        assert_eq!(
            Sample::decode("3\tx.exe\r\n").map(|s| s.foreground_exe),
            Some("x.exe".to_owned())
        );
    }
}
