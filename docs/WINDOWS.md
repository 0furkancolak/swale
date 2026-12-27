# Swale on Windows

How to build Swale on Windows, what is different there, and what is missing.

## Building on a Windows computer

1. Windows 10 or 11, 64 bit.
2. Visual Studio Build Tools with "Desktop development with C++" and a Windows SDK. The SDK also brings `fxc.exe`, which compiles the shaders of gpui. When it is not found, `GPUI_FXC_PATH` names it.
3. Rust from <https://rustup.rs>, for `x86_64-pc-windows-msvc`. `rust-toolchain.toml` picks the version.
4. `cargo run` starts the app. `SWALE_DATA_DIR` gives it another folder, so real connections stay untouched.

A release build cannot be made on a Mac: `fxc.exe` runs on Windows only, and gpui stops the build without it. `scripts/check-windows.sh` checks on a Mac that the code compiles.

## The installer

`packaging/package.sh` builds, and `packaging/installers.sh` packs with [Inno Setup 6](https://jrsoftware.org/isinfo.php) and `packaging/windows/setup.iss`. Both run in Git Bash, and `.github/workflows/release.yml` runs them at GitHub. The installer works for one user under `%LOCALAPPDATA%\Programs\Swale` and needs no administrator.

- It is not signed, so SmartScreen warns whoever opens the downloaded file.
- Removing the app leaves the data folder and the saved passwords where they are.

## What is different from the Mac

| | Mac | Windows |
|---|---|---|
| Files of Swale | `~/Library/Application Support/Swale` | `%USERPROFILE%\AppData\Local\Swale` |
| Passwords | Keychain | Credential Manager, long ones in parts |
| Containers | Unix sockets | Named pipes `docker_engine` and `podman-machine-default`, and the one of `DOCKER_HOST` or the docker context |
| Listening programs | `netstat` | The crate `listeners` |
| Throwing away | Trash | Recycle Bin, with the crate `trash` |
| Records for undoing changes | Encrypted, left out of Time Machine | Encrypted. File History has no mark for leaving them out, and by default does not copy `AppData` |
| Import | DBeaver, TablePlus, DataGrip, pgAdmin | The same without TablePlus |
| Keys | ⌘ | Ctrl |
| Menu bar | At the top of the screen | None. Every action in it has a key or a button, F1 lists the keys |
| iCloud Keychain | Yes, when signed | Not there |
| Asking Claude with its program | `~/.local/bin`, Homebrew or a chosen file | `%USERPROFILE%\.local\bin\claude.exe` or a chosen `.exe`. Not the `claude.cmd` that npm installs: a script reads its arguments a second time |

`src/platform.rs` holds what several places need. `ssh`, `discovery` and `secrets` have the rest, because nobody else needs it.

## Who can read the files

On a Mac each file is made for this user only (`0600`). Windows has no such mode. A new file takes over the rights of its folder, and a user's `AppData\Local` is open to that user, to administrators and to the system. So the files are private there. They are **not** when:

- `SWALE_DATA_DIR` points to a folder that others can read, such as one on another disk.
- The disk has no rights at all (FAT32, exFAT).
- Somebody opened the profile folder to others.
- A person saves an export or a backup to a shared folder. The backup is encrypted, an export is not.

Swale does not notice any of these yet.

## Good to know

- SSH tunnels are beta on Windows. When a tunnel does not open, Swale stops waiting after 60 seconds.
- PowerShell may swallow the `--` in the setup line of `swale mcp`. `cmd` does not.

## Missing

- Backup and restore, and undo of a dropped schema or database and of a dropped table in PostgreSQL. They need the engine's own tools, and Swale types their password into a terminal that it cannot make on Windows yet (`transfer/prompted_windows.rs`). The page says so, and such a drop gets the two warnings.
- Windows on ARM.
