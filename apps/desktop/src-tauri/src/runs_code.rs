//! What is not opened from a torrent's files: what would run when opened.
//!
//! "Open" hands a file to the system, which opens it with what is set for its kind. For a
//! program, a script, a shortcut to one or a bundle that is one, that is running it, and a
//! torrent's files are a stranger's: one called "Film.mkv.command" or a folder called
//! "Extras.app" would run on a click that meant to look at it. And what this app writes is
//! not marked as come from the internet (com.apple.quarantine), so Gatekeeper would not
//! look at it first. Such files are shown in their folder instead, to be opened there by
//! someone who knows what they are. The interface keeps the same list, in
//! `src/lib/runs-code.ts`, to grey "Open" out; this one is what holds.

use std::path::Path;

/// Kinds of file that run, or have something run, when the system opens them: on macOS,
/// Windows and Linux. Lower case, without the dot.
const RUNS: &[&str] = &[
    // macOS: programs and bundles (folders the Finder takes for one thing), scripts,
    // installers, and the shortcuts and settings that open or run something.
    "app", "action", "appex", "applescript", "bundle", "command", "fileloc", "framework",
    "inetloc", "kext", "mpkg", "pkg", "plugin", "prefpane", "qlgenerator", "saver",
    "scpt", "scptd", "terminal", "tool", "workflow", "xpc", "mobileconfig", "dylib",
    // Windows.
    "application", "appref-ms", "bat", "chm", "cmd", "com", "cpl", "exe", "gadget", "hta",
    "inf", "ins", "isp", "jse", "lnk", "msc", "msi", "msix", "msixbundle", "appx",
    "appxbundle", "msp", "mst", "pif", "ps1", "ps1xml", "psc1", "psd1", "psm1", "reg",
    "scf", "scr", "sct", "shb", "url", "vb", "vbe", "vbs", "website", "ws", "wsc", "wsf",
    "wsh", "library-ms", "settingcontent-ms",
    // Linux, and scripts anywhere.
    "appimage", "bash", "csh", "deb", "desktop", "fish", "jar", "js", "ksh", "pl", "py",
    "pyw", "rb", "rpm", "run", "sh", "snap", "zsh",
];

/// Whether opening this file or folder would run something.
pub fn runs_code(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| RUNS.contains(&e.to_ascii_lowercase().as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_scripts_and_bundles_run() {
        for name in [
            "Film.mkv.command",
            "Extras.app",
            "setup.EXE",
            "readme.lnk",
            "install.sh",
            "Player.AppImage",
            "a/b/Codec.pkg",
            "Open me.scpt",
            "Start.desktop",
        ] {
            assert!(runs_code(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn the_interface_greys_out_the_same() {
        let ts = include_str!("../../src/lib/runs-code.ts");
        let list = &ts[ts.find("new Set([").unwrap()..ts.find("]);").unwrap()];
        let mut theirs: Vec<&str> = list.split('"').skip(1).step_by(2).collect();
        let mut ours = RUNS.to_vec();
        theirs.sort_unstable();
        ours.sort_unstable();
        assert_eq!(theirs, ours);
    }

    #[test]
    fn what_is_looked_at_does_not() {
        for name in ["Sintel.mkv", "Season.1", "notes.txt", "cover.jpg", "ubuntu.iso", "README", "subs.en.srt", "Disc.dmg", "app"] {
            assert!(!runs_code(Path::new(name)), "{name}");
        }
    }
}
