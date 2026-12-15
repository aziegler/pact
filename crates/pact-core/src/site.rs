//! Websites, counted like programs: a phone reports the site in its
//! browser's address bar in place of the browser. Only the site's own
//! domain is kept, such as `youtube.com` for `music.youtube.com/watch?v=…`,
//! never the rest of the address.

/// The longest site name kept, as DNS allows.
const MAX_SITE: usize = 253;

/// The site in what a browser's address bar shows, such as
/// `en.wikipedia.org/wiki/Cat` (`wikipedia.org`) or
/// `https://app.example.co.uk/x` (`example.co.uk`). `None` for anything
/// else: a search being typed, a placeholder ("Search or type URL"), or the
/// browser's own pages (`chrome://newtab`).
pub fn site_of(address: &str) -> Option<String> {
    let address = address.split_whitespace().next()?;
    let rest = match address.split_once("://") {
        Some((scheme, rest))
            if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") =>
        {
            rest
        }
        Some(_) => return None,
        None => address,
    };
    let host = rest.split(['/', '?', '#']).next()?;
    // user:password@ before the host isn't part of the site.
    let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
    let host = host
        .split(':')
        .next()?
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let labels: Vec<&str> = host.split('.').collect();
    let valid = host.len() <= MAX_SITE
        && labels.len() >= 2
        && labels.iter().all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
    if !valid {
        return None;
    }
    if labels.len() == 4 && labels.iter().all(|n| n.parse::<u8>().is_ok()) {
        return Some(host);
    }
    // A top-level domain is never only digits.
    if !labels[labels.len() - 1]
        .bytes()
        .any(|b| b.is_ascii_alphabetic())
    {
        return None;
    }
    // The part one can register: one label above the public suffix, which
    // can itself have several (`co.uk`, `gouv.fr`).
    let domain = psl::domain(host.as_bytes())?;
    if !domain.suffix().is_known() {
        return None;
    }
    std::str::from_utf8(domain.as_bytes())
        .ok()
        .map(str::to_owned)
}

/// What websites are shown as to anyone but the person who visited them.
pub const PRIVATE_SITES: &str = "(websites)";

/// What a recorded name stands for, to tell them apart on the dashboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A website, such as `youtube.com`.
    Site,
    /// A phone app, named by its package, such as `com.whatsapp`.
    App,
    /// A computer program, such as `league.exe` or `firefox-bin`.
    Program,
}

/// Top-level domains phone packages start with, besides countries' (`fr.`).
const PACKAGE_STARTS: [&str; 9] = [
    "com", "org", "net", "edu", "gov", "info", "biz", "air", "app",
];

/// Sites are recorded as their domain, which is what `site_of` gives back
/// for them. Phone packages are written the other way round, starting with
/// a top-level domain (`com.`, `org.`, `fr.`), which a site's domain almost
/// never does. (Any word can be a top-level domain now, `youtube.` too, so
/// only the usual ones count.)
pub fn kind_of(name: &str) -> Kind {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".exe") || !lower.contains('.') {
        return Kind::Program;
    }
    let first = lower.split('.').next().unwrap_or_default();
    let country = first.len() == 2
        && first.bytes().all(|b| b.is_ascii_alphabetic())
        && psl::suffix(first.as_bytes()).is_some_and(|s| s.is_known());
    let reversed = country || PACKAGE_STARTS.contains(&first);
    // Even so, `info.gouv.fr` or `air.fr` are whole domains, under a suffix
    // no package ends with.
    let labels: Vec<&str> = lower.split('.').collect();
    let reversed = reversed && labels.len() == 2 && labels[1].len() != 2;
    if !reversed && site_of(&lower).as_deref() == Some(lower.as_str()) {
        Kind::Site
    } else {
        Kind::App
    }
}

/// Whether `entry`, a program or site in a group, covers `exe`, what a
/// device reports. Program names must match exactly, ignoring case; a site
/// stands for its whole domain, so `music.youtube.com` covers `youtube.com`.
pub fn covers(entry: &str, exe: &str) -> bool {
    let entry = entry.trim();
    if entry.eq_ignore_ascii_case(exe) {
        return true;
    }
    // Windows programs end in .exe, which isn't a top-level domain.
    if entry.to_ascii_lowercase().ends_with(".exe") {
        return false;
    }
    // Devices report a site by its domain, which an entry such as
    // `music.youtube.com` or `https://youtube.com` stands for.
    entry.contains('.') && site_of(entry).is_some_and(|site| site.eq_ignore_ascii_case(exe))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_address_bars_show() {
        for (shown, site) in [
            ("en.wikipedia.org/wiki/Cat", Some("wikipedia.org")),
            ("https://m.youtube.com/watch?v=abc", Some("youtube.com")),
            (
                " m.youtube.com. Search or enter address",
                Some("youtube.com"),
            ),
            ("app.Example.COM", Some("example.com")),
            ("http://user:pw@a.b.example.com:8080/x", Some("example.com")),
            ("www.bbc.co.uk/news", Some("bbc.co.uk")),
            ("www.service-public.gouv.fr", Some("service-public.gouv.fr")),
            ("youtube.com", Some("youtube.com")),
            ("192.168.1.10/admin", Some("192.168.1.10")),
            ("Search or type URL", None),
            ("Search or enter address", None),
            ("chrome://newtab", None),
            ("about:blank", None),
            ("cat videos", None),
            ("", None),
            ("file:///sdcard/a.html", None),
            ("localhost:8080", None),
            ("1.2.3", None),
            ("bad_host.com", None),
            ("co.uk", None),
            ("something.notarealtld", None),
        ] {
            assert_eq!(site_of(shown).as_deref(), site, "{shown:?}");
        }
    }

    #[test]
    fn sites_stand_for_their_domain_and_programs_match_exactly() {
        assert!(covers("youtube.com", "youtube.com"));
        assert!(covers("music.YouTube.com", "youtube.com"));
        assert!(covers("https://www.youtube.com/", "youtube.com"));
        assert!(!covers("youtube.com", "notyoutube.com"));
        assert!(covers("com.android.chrome", "com.android.chrome"));
        assert!(!covers("Code.exe", "Visual Studio Code.exe"));
        assert!(!covers("game.exe", "x.game.exe"));
        assert!(covers("vlc", "VLC"));
    }

    #[test]
    fn sites_apps_and_programs_are_told_apart() {
        for site in [
            "youtube.com",
            "bbc.co.uk",
            "service-public.gouv.fr",
            "info.gouv.fr",
            "air.fr",
            "127.0.0.1",
        ] {
            assert_eq!(kind_of(site), Kind::Site, "{site}");
        }
        for app in [
            "com.whatsapp",
            "com.android.chrome",
            "com.google.android.youtube",
            "air.com.midjiwan.polytopia",
            "org.thoughtcrime.securesms",
            "fr.lemonde.app",
            "com.netflix",
        ] {
            assert_eq!(kind_of(app), Kind::App, "{app}");
        }
        for program in ["league.exe", "Firefox.EXE", "firefox-bin", "steam"] {
            assert_eq!(kind_of(program), Kind::Program, "{program}");
        }
    }
}
