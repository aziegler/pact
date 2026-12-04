//! Pairing codes: short, typed by hand on a device, traded once for its
//! token. Written like `K7M4-QX2P`.

/// No 0/O, 1/I/L or U, which are easy to mix up when typing.
pub const ALPHABET: &[u8] = b"23456789ABCDEFGHJKMNPQRSTVWXYZ";
pub const LENGTH: usize = 8;

/// Turns `bytes` (at least `LENGTH` of them, random) into a code, without
/// the dash.
pub fn from_random(bytes: &[u8]) -> String {
    bytes
        .iter()
        .take(LENGTH)
        // 256 isn't a multiple of 30, so a few letters are very slightly more
        // likely. Irrelevant for a code that lives 15 minutes.
        .map(|b| ALPHABET[usize::from(*b) % ALPHABET.len()] as char)
        .collect()
}

/// The code as shown: `K7M4-QX2P`.
pub fn display(code: &str) -> String {
    let (left, right) = code.split_at(code.len().min(LENGTH / 2));
    format!("{left}-{right}")
}

/// The code as typed, with dashes, spaces and lower case allowed, or `None`
/// if it can't be a pairing code (such as a device token).
pub fn normalize(typed: &str) -> Option<String> {
    let code: String = typed
        .chars()
        .filter(|c| !matches!(c, '-' | ' '))
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let valid = code.len() == LENGTH && code.bytes().all(|b| ALPHABET.contains(&b));
    valid.then_some(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_round_trip_through_typing() {
        let code = from_random(&[0, 29, 30, 255, 7, 100, 200, 13]);
        assert_eq!(code.len(), LENGTH);
        let shown = display(&code);
        assert_eq!(shown.len(), LENGTH + 1);
        assert_eq!(normalize(&shown).as_deref(), Some(code.as_str()));
        assert_eq!(
            normalize(&format!(" {} ", shown.to_lowercase())).as_deref(),
            Some(code.as_str())
        );
    }

    #[test]
    fn tokens_and_typos_are_not_codes() {
        assert_eq!(
            normalize("kPQmqDudPb-OTJpPA694kbZIBJPuxPOrzyd8B6pfEPM"),
            None
        );
        assert_eq!(normalize("K7M4-QX2"), None);
        assert_eq!(normalize("K7M4-QX2O"), None);
    }
}
