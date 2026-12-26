# Swale on Linux

**Nobody has used Swale by hand on Linux yet.** GitHub's Ubuntu 22.04 machine builds it, runs the tests, installs the `.deb`, opens the window on X11 with OpenGL and on Wayland (sway), both with a graphics driver in software, and removes it again. On Ubuntu 24.04 the same package was installed once and its window opened with Vulkan on X11. A real graphics card, GNOME, KDE and other distributions were never tried.

## What it needs

- 64 bit Intel or AMD, and libraries as new as those of Ubuntu 22.04 or Debian 12. The `.deb` asks for them by itself.
- Vulkan. `mesa-vulkan-drivers` has a driver that works without a graphics card.
- A Secret Service for the passwords, such as GNOME Keyring or KWallet. Without one the app starts, but saving a password fails with a message. It is never written to a file instead.
- `ssh` for tunnels, `pg_dump`, `mysqldump` and the like for backups.

## What is different from the Mac

| | Linux |
|---|---|
| Files of Swale | `~/.local/share/swale`, readable by this user only |
| Passwords | Secret Service of the desktop |
| Listening programs | Only those of this user, from `/proc`, and PostgreSQL by its sockets in `/var/run/postgresql`. A MySQL or Redis of the distribution runs as another user, so it is not listed under "Running on this computer". "Add connection" opens it |
| Throwing away | Trash of the desktop |
| Import | DBeaver, DataGrip and pgAdmin. Not TablePlus |
| Keys | Ctrl |
| Menu bar | None. Every action in it has a key or a button, F1 lists the keys |
| iCloud Keychain | Not there |
