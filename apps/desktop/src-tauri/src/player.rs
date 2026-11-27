//! Handing a stream to the video player: finding BitSpring Video and starting it with the
//! stream's address.
//!
//! The player takes the address as its command-line argument and nothing else will do: it
//! plays an address only when a person (or, here, the app the person pressed "watch" in) gives
//! it one that way, never one it finds in a file. So every "watch" starts a player of its own.

use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// The player's program file, as BitSpring Video's own builds name it.
const PROGRAM: &str = if cfg!(windows) { "bitspring-video.exe" } else { "bitspring-video" };

/// How long a player that cannot run at all is given to quit. One that is still there after
/// this has its own window to say what is wrong in.
const GRACE: Duration = Duration::from_millis(700);

/// The player to start: the one chosen in the settings, else BitSpring Video where it is
/// usually installed, else one on the `PATH`.
pub fn find(chosen: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(chosen) = chosen {
        return program_of(chosen).ok_or_else(|| format!("{}: no player here", chosen.display()));
    }
    usual_places()
        .into_iter()
        .find_map(|place| program_of(&place))
        .ok_or_else(|| "BitSpring Video was not found. Choose the player in the settings.".to_owned())
}

/// Where BitSpring Video is, when nobody said: the Mac's two Applications folders, then every
/// folder programs are looked for in.
fn usual_places() -> Vec<PathBuf> {
    let mut places = Vec::new();
    if cfg!(target_os = "macos") {
        places.push(PathBuf::from("/Applications/BitSpring Video.app"));
        if let Some(home) = std::env::var_os("HOME") {
            places.push(Path::new(&home).join("Applications/BitSpring Video.app"));
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        places.extend(std::env::split_paths(&path).map(|folder| folder.join(PROGRAM)));
    }
    places
}

/// The file to run for `place`: itself, or for a Mac application (a folder ending in `.app`)
/// the program inside it.
fn program_of(place: &Path) -> Option<PathBuf> {
    if place.is_file() {
        return Some(place.to_owned());
    }
    let inside = place.join("Contents/MacOS");
    let named = inside.join(PROGRAM);
    if named.is_file() {
        return Some(named);
    }
    // Another player, chosen in the settings: its bundle holds one program.
    let mut programs = std::fs::read_dir(inside).ok()?.filter_map(|e| Some(e.ok()?.path())).filter(|p| p.is_file());
    let only = programs.next()?;
    programs.next().is_none().then_some(only)
}

/// Starts `player` with `address` to play, and leaves it running.
pub fn start(player: &Path, address: &str) -> Result<(), String> {
    let mut child = Command::new(player)
        .arg(address)
        // The player writes what it does to its terminal; started from here it has none, and
        // a pipe nobody reads would stop it once full.
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{}: {e}", player.display()))?;

    let deadline = Instant::now() + GRACE;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if !status.success() => {
                return Err(format!("{} quit as soon as it was started ({status})", player.display()));
            }
            // Gone already and content: a program that hands the address on and leaves.
            Ok(Some(_)) => return Ok(()),
            Ok(None) if Instant::now() >= deadline => {
                // It is the person's now. Wait for it on the side, so that when it is closed
                // it does not linger as a finished process nobody asked about.
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                return Ok(());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(e) => return Err(format!("{}: {e}", player.display())),
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("torrent-desktop-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A stand-in player: a shell script.
    fn script(at: &Path, body: &str) -> PathBuf {
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(at, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(at, std::fs::Permissions::from_mode(0o755)).unwrap();
        at.to_owned()
    }

    #[test]
    fn the_player_gets_the_address_as_its_argument() {
        let dir = scratch("argument");
        let seen = dir.join("seen");
        let player = script(&dir.join("player"), &format!("printf '%s' \"$1\" > '{}'", seen.display()));
        let address = "http://127.0.0.1:5000/key/08ada5a7/5/A%20film%20%26%20more.mkv";
        start(&player, address).unwrap();
        assert_eq!(std::fs::read_to_string(seen).unwrap(), address);
    }

    #[test]
    fn a_player_that_stays_is_left_running() {
        let dir = scratch("stays");
        let player = script(&dir.join("player"), "sleep 3");
        let began = Instant::now();
        start(&player, "http://127.0.0.1:1/x").unwrap();
        assert!(began.elapsed() < Duration::from_secs(2), "start does not wait for the player to be closed");
    }

    #[test]
    fn a_player_that_cannot_run_says_so() {
        let dir = scratch("fails");
        let broken = script(&dir.join("player"), "exit 3");
        let e = start(&broken, "http://127.0.0.1:1/x").unwrap_err();
        assert!(e.contains("quit as soon as it was started"), "{e}");
        let e = start(&dir.join("nothing-here"), "http://127.0.0.1:1/x").unwrap_err();
        assert!(e.contains("nothing-here"), "{e}");
    }

    #[test]
    fn the_program_inside_a_mac_application() {
        let dir = scratch("bundle");
        let ours = script(&dir.join("BitSpring Video.app/Contents/MacOS").join(PROGRAM), "true");
        assert_eq!(find(Some(&dir.join("BitSpring Video.app"))).unwrap(), ours);
        // A program file is taken as it is.
        assert_eq!(find(Some(&ours)).unwrap(), ours);
        // Another player's bundle: the one program in it.
        let other = script(&dir.join("Other.app/Contents/MacOS/other-player"), "true");
        assert_eq!(find(Some(&dir.join("Other.app"))).unwrap(), other);
        // Two programs and neither is ours: not guessed at.
        script(&dir.join("Other.app/Contents/MacOS/helper"), "true");
        assert!(find(Some(&dir.join("Other.app"))).is_err());
        assert!(find(Some(&dir.join("gone.app"))).unwrap_err().contains("gone.app"));
    }
}
