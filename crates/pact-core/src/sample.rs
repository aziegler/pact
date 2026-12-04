//! What a helper reports to the service: one short text line per second.

/// What a helper sees in its session: the program on screen, and how long since
/// the last keyboard or mouse input.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    pub foreground_exe: String,
    pub idle_seconds: u64,
}

impl Sample {
    /// One line: idle seconds, a tab, the program file name.
    pub fn encode(&self) -> String {
        let exe: String = self
            .foreground_exe
            .chars()
            .filter(|c| !c.is_control())
            .collect();
        format!("{}\t{exe}\n", self.idle_seconds)
    }

    pub fn decode(line: &str) -> Option<Sample> {
        let (idle, exe) = line.trim_end_matches(['\r', '\n']).split_once('\t')?;
        Some(Sample {
            foreground_exe: exe.to_owned(),
            idle_seconds: idle.parse().ok()?,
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
        };
        assert_eq!(sample.encode(), "42\tLeague of Legends.exe\n");
        assert_eq!(Sample::decode(&sample.encode()), Some(sample));
    }

    #[test]
    fn nothing_on_screen_is_an_empty_name() {
        let sample = Sample {
            foreground_exe: String::new(),
            idle_seconds: 0,
        };
        assert_eq!(Sample::decode(&sample.encode()), Some(sample));
    }

    #[test]
    fn control_characters_cannot_break_the_line() {
        let sample = Sample {
            foreground_exe: "a\nb\tc.exe".into(),
            idle_seconds: 1,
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
