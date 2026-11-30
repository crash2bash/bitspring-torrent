//! Android: working while the app is not on screen. Android stops an app it cannot see
//! before long, and its downloads with it, unless a service of the app says, in a
//! notification, that it is at work (DownloadService.kt, in gen/android). The service is
//! started while a torrent downloads (or is checked, or moved), and while one seeds if
//! that is wanted (`Settings::seed_in_background`), and stopped when nothing is left to
//! do; its notification says what is going on, in the words of the interface.
//!
//! Android lets an app start such a service only while it is on screen: one started then
//! goes on after it is left. A download that begins unseen (a watched folder, a feed's
//! rule) has to wait for the app to be opened, and is tried again until then.

use std::{
    collections::HashMap,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use tauri::{AppHandle, Manager};
use torrent_engine::TorrentState;

use crate::speed::{self, Shown};

/// What the notification says: its title and its text.
type Notice = (String, String);

/// The service is running: there is work going on that the app's window is not needed for.
static AT_WORK: AtomicBool = AtomicBool::new(false);
/// The app's window went while it was at work, and has not been opened again.
static WINDOW_GONE: AtomicBool = AtomicBool::new(false);

/// Whether work is going on unseen. When the app is swiped away from the recent ones,
/// Android takes its window, and the app would end with it: it does not while this is so.
pub(crate) fn at_work() -> bool {
    AT_WORK.load(Ordering::Relaxed)
}

/// Keeps the service running for as long as there is something to do.
pub(crate) fn keep(app: &AppHandle) {
    let Some(engine) = app.state::<crate::Backend>().engine().ok().cloned() else { return };
    let app = app.clone();
    std::thread::spawn(move || {
        let mut shown: Option<Notice> = None;
        let mut tried: Option<Notice> = None;
        loop {
            std::thread::sleep(Duration::from_secs(2));
            let snapshot = engine.snapshot();
            let downloading = snapshot
                .torrents
                .iter()
                .filter(|t| matches!(t.state, TorrentState::Downloading | TorrentState::Checking | TorrentState::Moving))
                .count();
            let seeding = snapshot.torrents.iter().filter(|t| t.state == TorrentState::Seeding).count();
            let wording = app.state::<Shown>().get();
            let speeds = format!(
                "↓ {}   ↑ {}",
                speed::label(snapshot.session.download_speed, &wording).unwrap_or_else(|| "0".into()),
                speed::label(snapshot.session.upload_speed, &wording).unwrap_or_else(|| "0".into()),
            );
            let now = if downloading > 0 {
                Some((counted(&wording.downloading, &wording.locale, downloading), speeds))
            } else if seeding > 0 && engine.settings().seed_in_background {
                Some((counted(&wording.seeding, &wording.locale, seeding), speeds))
            } else {
                None
            };
            match now {
                Some(notice) if shown.as_ref() != Some(&notice) && tried.as_ref() != Some(&notice) => {
                    if service::show(&notice, &wording.channel) {
                        shown = Some(notice);
                        tried = None;
                        AT_WORK.store(true, Ordering::Relaxed);
                    } else {
                        // Not on screen: tried again when there is something new to say.
                        tried = Some(notice);
                    }
                }
                None if shown.is_some() || tried.is_some() => {
                    service::hide();
                    AT_WORK.store(false, Ordering::Relaxed);
                    shown = None;
                    tried = None;
                    // Done, with nobody looking: the app ends as it would have when its
                    // window went, saving where everything is, rather than being stopped
                    // by Android at some moment of its own with nothing saved.
                    if WINDOW_GONE.load(Ordering::Relaxed) {
                        tracing::info!("nothing left to do unseen: the app ends");
                        app.exit(0);
                    }
                }
                _ => {}
            }
        }
    });
}

/// The app is opened again after its window went (swiped away while at work): Android
/// gives it an activity of its own, which no window of ours is in. One is made, as at
/// start, as soon as there is such an activity to make it in; until then making it fails.
pub(crate) fn window_when_opened(app: &AppHandle) {
    let app = app.clone();
    WINDOW_GONE.store(true, Ordering::Relaxed);
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_millis(500));
            if app.get_webview_window("main").is_some() {
                WINDOW_GONE.store(false, Ordering::Relaxed);
                return;
            }
            let Some(config) = app.config().app.windows.first().cloned() else { return };
            if tauri::WebviewWindowBuilder::from_config(&app, &config).and_then(|b| b.build()).is_ok() {
                tracing::info!("opened again: the window is back");
                WINDOW_GONE.store(false, Ordering::Relaxed);
                return;
            }
        }
    });
}

/// The form of a count's words that a language uses for `n`: CLDR's rules for the
/// languages the interface is in (Russian and its neighbours; English and the rest).
fn form(locale: &str, n: usize) -> &'static str {
    let language = locale.split(['-', '_']).next().unwrap_or("");
    if matches!(language, "ru" | "uk" | "be") {
        let (tens, hundreds) = (n % 10, n % 100);
        if tens == 1 && hundreds != 11 {
            "one"
        } else if (2..=4).contains(&tens) && !(12..=14).contains(&hundreds) {
            "few"
        } else {
            "many"
        }
    } else if n == 1 {
        "one"
    } else {
        "other"
    }
}

/// "Downloading 3 torrents", in the language the interface is in.
fn counted(forms: &HashMap<String, String>, locale: &str, n: usize) -> String {
    forms
        .get(form(locale, n))
        .or_else(|| forms.get("other"))
        .map_or_else(|| n.to_string(), |s| s.replace("{n}", &n.to_string()))
}

/// The calls into DownloadService.kt.
#[cfg(target_os = "android")]
mod service {
    use jni::{
        JNIEnv, JavaVM,
        objects::{JClass, JObject, JValue},
    };

    fn with_service<T>(f: impl FnOnce(&mut JNIEnv, &JObject, &JClass) -> jni::errors::Result<T>) -> Option<T> {
        let ctx = ndk_context::android_context();
        // SAFETY: the pointers are the process's Java VM and the application context, which
        // tao set at start (a global reference that lives as long as the process).
        let vm = unsafe { JavaVM::from_raw(ctx.vm().cast()) }.ok()?;
        let mut env = vm.attach_current_thread_permanently().ok()?;
        let context = unsafe { JObject::from_raw(ctx.context().cast()) };
        let result = (|| {
            // A thread of ours sees only the system's classes: the app's are found through
            // the app's own class loader.
            let loader = env.call_method(&context, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])?.l()?;
            let name = env.new_string("dev.bitspring.torrent.DownloadService")?;
            let class: JClass = env
                .call_method(&loader, "loadClass", "(Ljava/lang/String;)Ljava/lang/Class;", &[JValue::Object(&name)])?
                .l()?
                .into();
            f(&mut env, &context, &class)
        })();
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_describe();
            let _ = env.exception_clear();
        }
        match result {
            Ok(v) => Some(v),
            Err(e) => {
                tracing::warn!("the background service: {e}");
                None
            }
        }
    }

    /// Shows the notice, starting the service; whether it runs.
    pub(super) fn show((title, text): &super::Notice, channel: &str) -> bool {
        with_service(|env, context, class| {
            let (title, text, channel) = (env.new_string(title)?, env.new_string(text)?, env.new_string(channel)?);
            env.call_static_method(
                class,
                "show",
                "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Z",
                &[JValue::Object(context), JValue::Object(&title), JValue::Object(&text), JValue::Object(&channel)],
            )?
            .z()
        })
        .unwrap_or(false)
    }

    pub(super) fn hide() {
        with_service(|env, context, class| {
            env.call_static_method(class, "hide", "(Landroid/content/Context;)V", &[JValue::Object(context)])?;
            Ok(())
        });
    }
}

/// Elsewhere there is no such service: an app runs while it runs.
#[cfg(not(target_os = "android"))]
mod service {
    pub(super) fn show(_: &super::Notice, _: &str) -> bool {
        true
    }
    pub(super) fn hide() {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn forms(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn counts_in_the_forms_of_the_language() {
        let ru = forms(&[("one", "Загружается {n} торрент"), ("few", "Загружаются {n} торрента"), ("many", "Загружаются {n} торрентов")]);
        assert_eq!(counted(&ru, "ru", 1), "Загружается 1 торрент");
        assert_eq!(counted(&ru, "ru", 3), "Загружаются 3 торрента");
        assert_eq!(counted(&ru, "ru", 5), "Загружаются 5 торрентов");
        assert_eq!(counted(&ru, "ru", 11), "Загружаются 11 торрентов");
        assert_eq!(counted(&ru, "ru", 21), "Загружается 21 торрент");
        assert_eq!(counted(&ru, "ru", 112), "Загружаются 112 торрентов");
        let en = forms(&[("one", "Downloading {n} torrent"), ("other", "Downloading {n} torrents")]);
        assert_eq!(counted(&en, "en-GB", 1), "Downloading 1 torrent");
        assert_eq!(counted(&en, "en", 2), "Downloading 2 torrents");
        // A language with forms the rules here do not know falls back to "other".
        assert_eq!(counted(&en, "ru", 3), "Downloading 3 torrents");
        assert_eq!(counted(&HashMap::new(), "en", 4), "4");
    }
}
