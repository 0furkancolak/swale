//! What macOS, Windows and Linux do differently. The rest of Swale asks here. Only `ssh`, `discovery`, `secrets` and
//! `cloud` also name a system, for what nobody else needs.
//!
//! On Unix, files and folders are open to this user only because they are made so. Windows has no such mode: there
//! they take over the rights of the folder they are in, and `data_folder` lies in one that Windows keeps for the
//! user. `docs/WINDOWS.md` says where that is not enough.

use std::{
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
};

pub const THIS_COMPUTER: &str = if cfg!(windows) {
    phrase!("this PC")
} else if cfg!(target_os = "macos") {
    phrase!("this Mac")
} else {
    phrase!("this computer")
};
pub const SECRET_STORE: &str =
    if cfg!(windows) { phrase!("Windows Credential Manager") } else { phrase!("system keychain") };
pub const TRASH: &str = if cfg!(windows) { phrase!("Recycle Bin") } else { phrase!("Trash") };

/// Where Swale keeps its files.
pub fn data_folder(home: &Path) -> PathBuf {
    home.join(if cfg!(windows) {
        // Not `Roaming`, which Windows can copy to a server of the company.
        r"AppData\Local\Swale"
    } else if cfg!(target_os = "macos") {
        "Library/Application Support/Swale"
    } else {
        ".local/share/swale"
    })
}

/// Where other programs of this user keep their files.
pub fn settings_of_programs(home: &Path) -> PathBuf {
    home.join(if cfg!(windows) {
        r"AppData\Roaming"
    } else if cfg!(target_os = "macos") {
        "Library/Application Support"
    } else {
        ".config"
    })
}

/// Opens files that only this user can read when it makes them.
pub fn private_file() -> OpenOptions {
    #[cfg_attr(windows, expect(unused_mut))]
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
}

/// Makes the folder and those above it. One that is there already is closed to others too.
pub fn make_private_folder(folder: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.recursive(true).create(folder)?;
    #[cfg(unix)]
    fs::set_permissions(folder, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    Ok(())
}

/// Closes a file to others that is there already.
#[cfg_attr(windows, expect(unused_variables))]
pub fn restrict_to_this_user(file: &Path) -> io::Result<()> {
    #[cfg(unix)]
    fs::set_permissions(file, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    Ok(())
}

/// Whether the disk knows the file under this name only.
pub fn has_one_name(file: &Path) -> io::Result<bool> {
    #[cfg(unix)]
    let names = std::os::unix::fs::MetadataExt::nlink(&fs::metadata(file)?);
    #[cfg(windows)]
    let names = winapi_util::file::information(&winapi_util::Handle::from_path(file)?)?.number_of_links();
    Ok(names == 1)
}

/// A new file that is gone when the last program has closed it, however that ends.
pub fn passing_file(path: &Path) -> io::Result<File> {
    let mut options = private_file();
    options.read(true).append(true).create_new(true);
    #[cfg(windows)]
    {
        const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
        std::os::windows::fs::OpenOptionsExt::custom_flags(&mut options, FILE_FLAG_DELETE_ON_CLOSE);
    }
    let file = options.open(path)?;
    #[cfg(unix)]
    fs::remove_file(path)?;
    Ok(file)
}

/// Reads from the start, whatever another program writes to the end of the file meanwhile.
pub fn read_from_start(file: &File, content: &mut [u8]) -> io::Result<()> {
    #[cfg(unix)]
    std::os::unix::fs::FileExt::read_exact_at(file, content, 0)?;
    #[cfg(windows)]
    {
        let mut read = 0;
        while read < content.len() {
            match std::os::windows::fs::FileExt::seek_read(file, &mut content[read..], read as u64)? {
                0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                count => read += count,
            }
        }
    }
    Ok(())
}

/// Moves files to where the person can get them back.
pub fn move_to_trash(files: &[PathBuf]) -> anyhow::Result<()> {
    #[cfg_attr(not(target_os = "macos"), expect(unused_mut))]
    let mut context = trash::TrashContext::default();
    // The other way asks the Finder, and then macOS asks the person whether Swale may control it.
    #[cfg(target_os = "macos")]
    trash::macos::TrashContextExtMacos::set_delete_method(
        &mut context,
        trash::macos::DeleteMethod::NsFileManager,
    );
    context.delete_all(files).map_err(|error| {
        anyhow::anyhow!(said!(
            "The file could not be moved to the %{trash}: %{error}",
            trash = tr!(TRASH),
            error
        ))
    })
}

/// How many bytes this user can still write to the disk of the folder.
pub fn free_space(folder: &Path) -> io::Result<u64> {
    #[cfg(unix)]
    {
        let disk = rustix::fs::statvfs(folder)?;
        Ok(disk.f_bavail * disk.f_frsize)
    }
    #[cfg(windows)]
    {
        use std::{os::windows::ffi::OsStrExt as _, ptr::null_mut};
        let name: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
        let mut free = 0;
        // SAFETY: the name ends with a zero, and both live until the call returns.
        let is_known = unsafe {
            windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
                name.as_ptr(),
                &mut free,
                null_mut(),
                null_mut(),
            )
        };
        if is_known == 0 { Err(io::Error::last_os_error()) } else { Ok(free) }
    }
}

/// Keeps the folder out of Time Machine. Windows has no such mark for its File History.
#[cfg_attr(not(target_os = "macos"), expect(unused_variables))]
pub fn leave_out_of_backups(folder: &Path) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        /// Time Machine leaves out what carries this mark. It is the text "com.apple.backupd" as a property list.
        const NAME: &std::ffi::CStr = c"com.apple.metadata:com_apple_backup_excludeItem";
        const VALUE: &[u8] = b"bplist00_\x10\x11com.apple.backupd\x08\0\0\0\0\0\0\x01\x01\0\0\0\0\0\0\0\x01\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\x1c";
        rustix::fs::setxattr(folder, NAME, VALUE, rustix::fs::XattrFlags::empty())?;
    }
    Ok(())
}

/// Puts the names of new files on the disk. Windows cannot be asked for that: it writes them in its own time.
#[cfg_attr(windows, expect(unused_variables))]
pub fn sync_folder(folder: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(folder)?.sync_all()?;
    Ok(())
}

/// Whether this user has a program with this number. Another user's says no too.
pub fn is_running(program: u32) -> bool {
    #[cfg(unix)]
    {
        let program = i32::try_from(program).ok().and_then(rustix::process::Pid::from_raw);
        program.is_some_and(|program| rustix::process::test_kill_process(program).is_ok())
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            Foundation::{CloseHandle, STILL_ACTIVE},
            System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
        };
        // SAFETY: the handle is only used while it is open, and the code lives until the call returns.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, program);
            if handle.is_null() {
                return false;
            }
            let mut code = 0;
            let is_known = GetExitCodeProcess(handle, &mut code) != 0;
            CloseHandle(handle);
            is_known && code == STILL_ACTIVE as u32
        }
    }
}

/// Something in the folder that one program at a time can lock.
pub fn lockable(folder: &Path) -> io::Result<File> {
    if cfg!(windows) {
        // Windows locks files only.
        private_file().write(true).create(true).truncate(false).open(folder.join("lock"))
    } else {
        File::open(folder)
    }
}

/// A program without a window of its own.
#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
