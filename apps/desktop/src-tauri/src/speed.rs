//! The download speed where it shows without the window: on the app's icon in the Dock on a
//! Mac, in the window's title on Windows and Linux. A taskbar icon has no room for text; the
//! title is what the taskbar shows for a window, on hover and in its list of windows.

use std::{collections::HashMap, sync::Mutex};

use serde::Deserialize;

/// How the interface writes a speed in the language it is in. The backend has no
/// translations of its own, and the speed has to keep showing while the window is hidden
/// and its timers are not running.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub(crate) struct Wording {
    /// The units' names from bytes up, each 1024 of the one before.
    units: Vec<String>,
    /// A size made into a speed, with the size at `{size}`.
    per_second: String,
    /// What stands between the whole part and the tenths.
    decimal: String,
    /// The language, for the forms of a count (background.rs).
    pub(crate) locale: String,
    /// A phone's notification of work going on unseen (background.rs): what its kind of
    /// notification is called, and "Downloading 3 torrents", "Seeding 2 torrents" in each
    /// form the language has for a count (`one`, `few`, `many`, `other`), `{n}` the count.
    pub(crate) channel: String,
    pub(crate) downloading: HashMap<String, String>,
    pub(crate) seeding: HashMap<String, String>,
}

impl Default for Wording {
    fn default() -> Self {
        let forms = |one: &str, other: &str| HashMap::from([("one".to_owned(), one.to_owned()), ("other".to_owned(), other.to_owned())]);
        Self {
            units: ["B", "KiB", "MiB", "GiB", "TiB"].map(String::from).to_vec(),
            per_second: "{size}/s".into(),
            decimal: ".".into(),
            locale: "en".into(),
            channel: "Downloads".into(),
            downloading: forms("Downloading {n} torrent", "Downloading {n} torrents"),
            seeding: forms("Seeding {n} torrent", "Seeding {n} torrents"),
        }
    }
}

/// The wording in use: English until the interface says what it is in.
#[derive(Default)]
pub(crate) struct Shown(Mutex<Wording>);

impl Shown {
    pub(crate) fn set(&self, wording: Wording) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = wording;
    }

    pub(crate) fn get(&self) -> Wording {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// 1 572 864 -> "1.5 MiB/s", the way `speed()` in src/lib/format.ts writes it. Nothing at all
/// for no traffic: an idle app has a clean icon.
pub(crate) fn label(bytes_per_second: u64, wording: &Wording) -> Option<String> {
    if bytes_per_second == 0 || wording.units.is_empty() {
        return None;
    }
    let mut value = bytes_per_second as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < wording.units.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    // Three figures are enough; 99.96 is "100", not "100.0".
    let number =
        if unit == 0 || value >= 99.95 { format!("{value:.0}") } else { format!("{value:.1}").replace('.', &wording.decimal) };
    Some(wording.per_second.replace("{size}", &format!("{number} {}", wording.units[unit])))
}

/// Keeps the speed on show for as long as the app runs.
#[cfg(desktop)]
pub(crate) fn show(app: &tauri::AppHandle) {
    use tauri::Manager;

    let Some(engine) = app.state::<crate::Backend>().engine().ok().cloned() else { return };
    let app = app.clone();
    std::thread::spawn(move || {
        let mut shown: Option<String> = None;
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let (down, _) = engine.speeds();
            let now = label(down, &app.state::<Shown>().get());
            if now != shown {
                put(&app, now.as_deref());
                shown = now;
            }
        }
    });
}

#[cfg(desktop)]
fn put(app: &tauri::AppHandle, speed: Option<&str>) {
    use tauri::Manager;

    let Some(window) = app.get_webview_window("main") else { return };
    #[cfg(target_os = "macos")]
    let _ = window.set_badge_label(speed.map(str::to_owned));
    #[cfg(not(target_os = "macos"))]
    {
        let name = app.config().product_name.clone().unwrap_or_default();
        let _ = window.set_title(&match speed {
            Some(speed) => format!("{speed} · {name}"),
            None => name,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speeds_as_the_interface_writes_them() {
        let en = Wording::default();
        assert_eq!(label(0, &en), None);
        assert_eq!(label(512, &en).as_deref(), Some("512 B/s"));
        assert_eq!(label(1536, &en).as_deref(), Some("1.5 KiB/s"));
        assert_eq!(label(12 * 1024 * 1024 + 300 * 1024, &en).as_deref(), Some("12.3 MiB/s"));
        assert_eq!(label(150 * 1024 * 1024, &en).as_deref(), Some("150 MiB/s"));
        // Rounds up to three figures, never to four.
        assert_eq!(label(104_815_000, &en).as_deref(), Some("100 MiB/s"));
        // Past the largest unit there is nothing to move on to.
        assert_eq!(label(5 * 1024u64.pow(5), &en).as_deref(), Some("5120 TiB/s"));
    }

    #[test]
    fn in_the_language_of_the_interface() {
        // What src/lib/format.ts sends when the interface is in Russian.
        let ru: Wording = serde_json::from_str(r#"{"units":["Б","КиБ","МиБ","ГиБ","ТиБ"],"per_second":"{size}/с","decimal":","}"#).unwrap();
        assert_eq!(label(1536, &ru).as_deref(), Some("1,5 КиБ/с"));
        assert_eq!(label(12 * 1024 * 1024 + 300 * 1024, &ru).as_deref(), Some("12,3 МиБ/с"));
        assert_eq!(label(300 * 1024, &ru).as_deref(), Some("300 КиБ/с"));
    }
}
