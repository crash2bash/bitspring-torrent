//! What Windows is asked of a disk that the standard library has no way to ask it:
//! that a file's emptiness be kept as nothing, how much of a file there is on the
//! disk and where, how much room a disk has, a name given in place of another and
//! never of something that is there, and which file one is.
//!
//! A disk there is NTFS most of the time, which keeps a file whole unless it is told
//! otherwise: written to at its end first, as a torrent's file is as likely as not,
//! it is filled with zeros up to there before the write comes back, which for a file
//! of many gigabytes is minutes with nothing else done, and all the room it will
//! ever take, taken. Told otherwise ([`sparse`]) it is as a file is everywhere else.
//! A disk that cannot do one of these (FAT, a share) says so, and is believed.

use std::{
    fs::{File, OpenOptions},
    io,
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::Path,
    ptr::{null, null_mut},
};

use windows_sys::Win32::{
    Foundation::{ERROR_MORE_DATA, HANDLE},
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_STANDARD_INFO,
        FileStandardInfo, GetDiskFreeSpaceExW, GetDiskFreeSpaceW, GetFileInformationByHandle,
        GetFileInformationByHandleEx, MoveFileExW,
    },
    System::{
        IO::DeviceIoControl,
        Ioctl::{FILE_ALLOCATED_RANGE_BUFFER, FSCTL_QUERY_ALLOCATED_RANGES, FSCTL_SET_SPARSE},
    },
};

fn handle(file: &File) -> HANDLE {
    file.as_raw_handle() as HANDLE
}

/// From now on what is not written of this file takes no room, and is not written
/// as zeros to come to what is. Asked of a file that is so already it is nothing.
pub(crate) fn sparse(file: &File) -> io::Result<()> {
    let mut returned = 0u32;
    // SAFETY: the file is open for as long as the call is; nothing is given to be
    // read and nothing to be written to but `returned`, which is there as long.
    let done =
        unsafe { DeviceIoControl(handle(file), FSCTL_SET_SPARSE, null(), 0, null_mut(), 0, &mut returned, null_mut()) };
    if done == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// How much of the disk a file takes, and how long it is.
pub(crate) fn taken(file: &File) -> Option<(u64, u64)> {
    let mut said = FILE_STANDARD_INFO::default();
    let size = size_of::<FILE_STANDARD_INFO>() as u32;
    // SAFETY: the file is open for as long as the call is, and `said` is what the
    // call is told it is, and as long as it is told: it is written to and not kept.
    let done = unsafe { GetFileInformationByHandleEx(handle(file), FileStandardInfo, (&raw mut said).cast(), size) };
    (done != 0).then(|| (u64::try_from(said.AllocationSize).unwrap_or(0), u64::try_from(said.EndOfFile).unwrap_or(0)))
}

/// Where, from `at` on, there next is something in a file: `Some(None)` if there is
/// nothing more to its end, and `None` if the disk does not say.
pub(crate) fn something_from(file: &File, at: u64) -> Option<Option<u64>> {
    let length = file.metadata().ok()?.len();
    if at >= length {
        return Some(None);
    }
    let asked =
        FILE_ALLOCATED_RANGE_BUFFER { FileOffset: i64::try_from(at).ok()?, Length: i64::try_from(length - at).ok()? };
    let mut said = FILE_ALLOCATED_RANGE_BUFFER::default();
    let (size, mut returned) = (size_of::<FILE_ALLOCATED_RANGE_BUFFER>() as u32, 0u32);
    // SAFETY: the file is open for as long as the call is; `asked` is read and `said`
    // written to, each as long as the call is told, and neither is kept.
    let done = unsafe {
        DeviceIoControl(
            handle(file),
            FSCTL_QUERY_ALLOCATED_RANGES,
            (&raw const asked).cast(),
            size,
            (&raw mut said).cast(),
            size,
            &mut returned,
            null_mut(),
        )
    };
    // There being more of them than one is no failure: the first is what was asked.
    if done == 0 && io::Error::last_os_error().raw_os_error() != Some(ERROR_MORE_DATA as i32) {
        return None;
    }
    if returned < size {
        return Some(None);
    }
    let there = u64::try_from(said.FileOffset).ok()?.max(at);
    Some((there < length).then_some(there))
}

/// How many bytes can be written on the disk a folder is on by whoever this runs as,
/// and in how much at a time the disk gives itself out.
pub(crate) fn room(folder: &Path) -> Option<(u64, u64)> {
    // (A share is asked after by a name that ends as a folder's does.)
    let name = wide(&folder.join(""))?;
    let mut free = 0u64;
    // SAFETY: `name` ends in a zero and is there for as long as the calls are, and
    // what they write to is as well; they keep none of it.
    if unsafe { GetDiskFreeSpaceExW(name.as_ptr(), &mut free, null_mut(), null_mut()) } == 0 {
        return None;
    }
    let (mut sectors, mut bytes, mut clusters, mut all) = (0u32, 0u32, 0u32, 0u32);
    // SAFETY: as above.
    let said = unsafe { GetDiskFreeSpaceW(name.as_ptr(), &mut sectors, &mut bytes, &mut clusters, &mut all) };
    // One that does not say is taken to give itself out as most do.
    let unit = if said == 0 { 4096 } else { u64::from(sectors) * u64::from(bytes) };
    Some((free, unit.max(1)))
}

/// Gives a file another name in place of the one it has, on the disk it is on, and
/// never the name of something that is there: which is one thing to the system.
pub(crate) fn renamed(old: &Path, new: &Path) -> io::Result<()> {
    let no_name = || io::Error::new(io::ErrorKind::InvalidInput, "not a name a file can have");
    let (old, new) = (wide(old).ok_or_else(no_name)?, wide(new).ok_or_else(no_name)?);
    // SAFETY: both names end in a zero and are there for as long as the call is,
    // which keeps neither. It is told nothing more: so not to write the file anew on
    // another disk, and not to take the place of anything.
    if unsafe { MoveFileExW(old.as_ptr(), new.as_ptr(), 0) } == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// Which file one is, by the number its disk knows it by and the number of the disk,
/// and by how many names it is there. Nothing where the disk has no such number.
pub(crate) fn which(file: &File) -> Option<((u64, u64), u64)> {
    let mut said = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the file is open for as long as the call is, and `said` is what the
    // call writes to and does not keep.
    if unsafe { GetFileInformationByHandle(handle(file), &mut said) } == 0 {
        return None;
    }
    let number = (u64::from(said.nFileIndexHigh) << 32) | u64::from(said.nFileIndexLow);
    (number != 0).then_some(((u64::from(said.dwVolumeSerialNumber), number), u64::from(said.nNumberOfLinks)))
}

/// As [`which`], of what is by a name: that itself, and not what a link there leads
/// to. It is opened to be asked this and for nothing else, which whoever may see it
/// is there may do, whoever else has it open and however.
pub(crate) fn which_at(path: &Path) -> io::Result<Option<(u64, u64)>> {
    let mut options = OpenOptions::new();
    options.access_mode(0).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS);
    Ok(which(&options.open(path)?).map(|(which, _)| which))
}

/// A name as these calls take one: whole, ending in a zero, and said to be taken as
/// it is written where it is longer than they would otherwise have it be.
fn wide(path: &Path) -> Option<Vec<u16>> {
    /// Past this the system reads a name only if it is told not to make anything of
    /// it: a folder may be no longer than 248, and something is to go in it.
    const LONG: usize = 240;
    let whole = std::path::absolute(path).ok()?;
    let units: Vec<u16> = whole.as_os_str().encode_wide().collect();
    if units.contains(&0) {
        return None;
    }
    let begins = |with: &str| units.iter().copied().take(with.len()).eq(with.encode_utf16());
    let mut name: Vec<u16> = match () {
        () if units.len() < LONG || begins(r"\\?\") || begins(r"\\.\") => units,
        () if begins(r"\\") => r"\\?\UNC\".encode_utf16().chain(units[2..].iter().copied()).collect(),
        () => r"\\?\".encode_utf16().chain(units).collect(),
    };
    name.push(0);
    Some(name)
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        io::{Read, Seek, SeekFrom, Write},
        os::windows::fs::FileExt,
    };

    use super::*;

    fn folder(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("torrent-drive-windows-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A file written at its end first takes what was written and no more, where
    /// the disk can keep the rest as nothing; and what is in it is found without
    /// the rest being read.
    #[test]
    fn what_is_not_written_of_a_file_takes_no_room() {
        const LONG: u64 = 256 << 20;
        let dir = folder("sparse");
        let path = dir.join("long.bin");
        let file = OpenOptions::new().read(true).write(true).create_new(true).open(&path).unwrap();
        // A disk that cannot is one this says nothing of.
        if sparse(&file).is_err() {
            return;
        }
        sparse(&file).unwrap();
        file.seek_write(b"the end of it", LONG - 13).unwrap();
        file.sync_all().unwrap();
        let (on_disk, long) = taken(&file).unwrap();
        assert_eq!(long, LONG);
        assert!(on_disk < LONG / 16, "{on_disk} bytes of the disk for 13 written");
        // Nothing at its beginning, something where it was written, and nothing after.
        let there = something_from(&file, 0).unwrap().unwrap();
        assert!(there > LONG / 2 && there <= LONG - 13, "something at {there}");
        assert_eq!(something_from(&file, LONG - 5), Some(Some(LONG - 5)));
        assert_eq!(something_from(&file, LONG), Some(None));
        // And it reads as zeros where nothing is.
        let mut read = [1u8; 64];
        file.seek_read(&mut read, 1 << 20).unwrap();
        assert_eq!(read, [0; 64]);
        drop(file);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_disk_says_how_much_room_it_has() {
        let dir = folder("room");
        let (room, unit) = room(&dir).unwrap();
        assert!(room > 0 && unit >= 512 && unit.is_power_of_two(), "{room} in {unit}");
        assert_eq!(super::room(&dir.join("not there")), None);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_is_given_another_name_and_never_that_of_something_there() {
        let dir = folder("renamed");
        let (old, new, other) = (dir.join("old"), dir.join("in").join("new"), dir.join("other"));
        fs::create_dir_all(dir.join("in")).unwrap();
        fs::write(&old, b"old").unwrap();
        fs::write(&other, b"other").unwrap();
        let refused = renamed(&old, &other).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!((fs::read(&old).unwrap(), fs::read(&other).unwrap()), (b"old".to_vec(), b"other".to_vec()));
        // Open as it is while a torrent has it, it is renamed all the same.
        let mut open = OpenOptions::new().read(true).write(true).open(&old).unwrap();
        renamed(&old, &new).unwrap();
        assert!(!old.exists());
        open.seek(SeekFrom::End(0)).unwrap();
        open.write_all(b", still").unwrap();
        drop(open);
        assert_eq!(fs::read(&new).unwrap(), b"old, still");
        assert_eq!(renamed(&old, &new).unwrap_err().kind(), io::ErrorKind::NotFound);
        // A name longer than the system has them by itself.
        let deep = (0..6).fold(dir.clone(), |deep, nth| deep.join(format!("{nth}{}", "a".repeat(60))));
        fs::create_dir_all(&deep).unwrap();
        renamed(&new, &deep.join("new")).unwrap();
        assert_eq!(fs::read(deep.join("new")).unwrap(), b"old, still");
        assert!(room(&deep).is_some());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_is_known_again_whatever_it_is_called() {
        let dir = folder("which");
        let (one, other) = (dir.join("one"), dir.join("other"));
        fs::write(&one, b"one").unwrap();
        fs::write(&other, b"other").unwrap();
        let of = |path: &Path| which(&File::open(path).unwrap()).unwrap();
        let (was, names) = of(&one);
        assert_eq!(names, 1);
        assert_ne!(was, of(&other).0);
        assert_eq!(which_at(&one).unwrap(), Some(was));
        // By another name it is the same file, and by two names it is by two.
        let now = dir.join("one, as it is called now");
        fs::rename(&one, &now).unwrap();
        assert_eq!(of(&now), (was, 1));
        if fs::hard_link(&now, &one).is_ok() {
            assert_eq!(of(&one), (was, 2));
            fs::remove_file(&one).unwrap();
        }
        // Another in its place, by its name, is another.
        fs::write(&one, b"one").unwrap();
        assert_ne!(of(&one).0, was);
        assert!(which_at(&dir.join("not there")).is_err());
        let mut read = String::new();
        File::open(&now).unwrap().read_to_string(&mut read).unwrap();
        assert_eq!(read, "one");
        fs::remove_dir_all(dir).unwrap();
    }
}
