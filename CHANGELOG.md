# Changelog

## 0.2.0

- The licence is now Apache-2.0. Earlier versions stay under MIT.
- One Mac app for Apple silicon and Intel. After installation it is called "Swale.app". An older "Nafru Swale Database Management.app" stays beside it and can be removed. Connections, passwords and settings stay where they are.
- First installers for Windows (setup program) and Linux (`.deb`, and `.tar.gz` for other distributions). Nobody has used them by hand yet.
- On Linux, Nafru Swale keeps its files in `~/.local/share/swale` and moves files to the trash of the desktop.
- Moving a file to the trash also works on a Mac older than macOS 15.
- The program for Windows has an icon.
- On Windows, SQLite files open: a path such as `C:\Users\me\shop.db` was refused before.
- `swale --version` says the version.

## 0.1.1

- The app is called Nafru Swale Database Management, Nafru Swale for short.

## 0.1.0

- First public version, for Macs with Apple silicon.
