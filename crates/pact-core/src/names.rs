//! Readable names for what devices record: `com.whatsapp` is shown as
//! "WhatsApp". Devices keep recording the raw name, which is what groups
//! list; only the dashboard shows these. Approvers can set their own on the
//! server, which win over the ones here.
//!
//! First made from the names recorded on the household's devices.

/// Raw name (compared ignoring case) and the name shown, sorted by raw name
/// in lowercase so it can be searched.
const NAMES: &[(&str, &str)] = &[
    ("air.com.midjiwan.polytopia", "Polytopia"),
    ("applicationframehost.exe", "Windows app"),
    ("ashotplugctrl.exe", "ASUS hotplug control"),
    ("battle.net.exe", "Battle.net"),
    ("bg3.exe", "Baldur's Gate 3"),
    ("bg3_dx11.exe", "Baldur's Gate 3"),
    ("chrome.exe", "Chrome"),
    ("chromium", "Chromium"),
    ("cmediaaudiocontrolpanel.exe", "Audio control panel"),
    ("code", "VS Code"),
    ("code.exe", "VS Code"),
    ("com.android.chrome", "Chrome"),
    ("com.anthropic.claude", "Claude"),
    ("com.audible.application", "Audible"),
    ("com.canal.android.canal", "Canal+"),
    ("com.citymapper.app.release", "Citymapper"),
    ("com.discord", "Discord"),
    ("com.facebook.katana", "Facebook"),
    ("com.facebook.orca", "Messenger"),
    ("com.freeletics.lite", "Freeletics"),
    ("com.google.android.apps.kids.familylink", "Family Link"),
    ("com.google.android.apps.maps", "Google Maps"),
    ("com.google.android.apps.photos", "Google Photos"),
    ("com.google.android.calendar", "Google Calendar"),
    ("com.google.android.gm", "Gmail"),
    ("com.google.android.googlequicksearchbox", "Google"),
    ("com.google.android.photopicker", "Photo picker"),
    ("com.google.android.youtube", "YouTube"),
    ("com.instagram.android", "Instagram"),
    ("com.mergegames.gossipharbor", "Gossip Harbor"),
    ("com.microsoft.familysafety", "Microsoft Family Safety"),
    ("com.microsoft.office.outlook", "Outlook"),
    ("com.microsoft.teams", "Teams"),
    ("com.netflix.mediaclient", "Netflix"),
    ("com.roblox.client", "Roblox"),
    ("com.roborock.smart", "Roborock"),
    ("com.samsung.android.app.smartcapture", "Screenshot"),
    ("com.samsung.android.biometrics.app.setting", "Fingerprint"),
    ("com.samsung.android.honeyboard", "Samsung Keyboard"),
    ("com.samsung.android.spay", "Samsung Wallet"),
    ("com.screenzen", "ScreenZen"),
    ("com.sec.android.app.camera", "Camera"),
    ("com.snapchat.android", "Snapchat"),
    ("com.spotify.music", "Spotify"),
    ("com.whatsapp", "WhatsApp"),
    ("com.x8bit.bitwarden", "Bitwarden"),
    ("com.zhiliaoapp.musically", "TikTok"),
    ("crashreporter.exe", "Crash reporter"),
    ("crunchyroll.com", "Crunchyroll"),
    ("discord", "Discord"),
    ("discord.exe", "Discord"),
    ("duckduckgo.com", "DuckDuckGo"),
    ("explorer.exe", "File Explorer"),
    ("firefox", "Firefox"),
    ("firefox-bin", "Firefox"),
    ("firefox.exe", "Firefox"),
    ("javaw.exe", "Java (Minecraft)"),
    ("kitty", "Kitty terminal"),
    ("league of legends.exe", "League of Legends"),
    ("leagueclientux.exe", "League of Legends client"),
    ("lockapp.exe", "Lock screen"),
    ("lunar client.exe", "Lunar Client"),
    ("matmut.fr", "Matmut"),
    ("minecraft.exe", "Minecraft"),
    ("ms-teams.exe", "Teams"),
    ("msedge.exe", "Edge"),
    ("netflix.com", "Netflix"),
    ("nm-applet", "Network menu"),
    ("org.mozilla.firefox", "Firefox"),
    ("org.thoughtcrime.securesms", "Signal"),
    ("overwolf.exe", "Overwolf"),
    ("overwolflauncher.exe", "Overwolf"),
    ("pact-setup.exe", "Pact setup"),
    ("pact-user.exe", "Pact"),
    ("pavucontrol", "Volume control"),
    ("pgadmin4", "pgAdmin"),
    ("riot client.exe", "Riot Client"),
    ("robloxplayerbeta.exe", "Roblox"),
    ("runtimebroker.exe", "Windows permissions"),
    ("searchhost.exe", "Windows search"),
    ("shellexperiencehost.exe", "Windows taskbar"),
    ("shellhost.exe", "Windows shell"),
    ("signal-desktop", "Signal"),
    ("slidetoshutdown.exe", "Slide to shut down"),
    ("soffice.bin", "LibreOffice"),
    ("spotify.exe", "Spotify"),
    ("sqoolsys.exe", "Sqool"),
    ("startmenuexperiencehost.exe", "Start menu"),
    ("steam", "Steam"),
    ("steam.exe", "Steam"),
    ("steamwebhelper.exe", "Steam"),
    ("systemsettingsadminflows.exe", "Windows settings"),
    ("taskmgr.exe", "Task Manager"),
    ("thunar", "Thunar"),
    ("tiktok.com", "TikTok"),
    ("twitch.tv", "Twitch"),
    ("useraccountbroker.exe", "Windows sign-in"),
    ("wikipedia.org", "Wikipedia"),
    ("windowsterminal.exe", "Windows Terminal"),
    ("wpcmon.exe", "Microsoft Family"),
    ("xdg-desktop-portal-gtk", "File dialog"),
    ("xed", "Text editor"),
    ("youtube.com", "YouTube"),
];

/// The readable name built in for `name`, if there is one. A Linux program
/// replaced while it ran is recorded with " (deleted)", and named the same.
pub fn default_label(name: &str) -> Option<&'static str> {
    let name = name.trim();
    let name = name.strip_suffix(" (deleted)").unwrap_or(name);
    let lower = name.to_ascii_lowercase();
    NAMES
        .binary_search_by(|(raw, _)| (*raw).cmp(lower.as_str()))
        .ok()
        .map(|index| NAMES[index].1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_is_sorted_lowercase_and_without_repeats() {
        for pair in NAMES.windows(2) {
            assert!(pair[0].0 < pair[1].0, "{} before {}", pair[0].0, pair[1].0);
        }
        for (raw, label) in NAMES {
            assert_eq!(*raw, raw.to_ascii_lowercase());
            assert!(!label.is_empty());
        }
    }

    #[test]
    fn names_are_found_ignoring_case_and_deleted() {
        assert_eq!(default_label("com.whatsapp"), Some("WhatsApp"));
        assert_eq!(
            default_label("League of Legends.exe"),
            Some("League of Legends")
        );
        assert_eq!(default_label("firefox-bin (deleted)"), Some("Firefox"));
        assert_eq!(default_label("Taskmgr.exe"), Some("Task Manager"));
        assert_eq!(default_label("com.sbs.diet"), None);
    }
}
