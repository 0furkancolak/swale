<div align="center">

<img src="brand/logo/app-icon.svg" width="112" alt="Logo von Nafru Swale">

<h1>Nafru Swale Database Management</h1>

Eine Desktop-App für Ihre Datenbanken, die jede Änderung zeigt, bevor sie läuft, und viele davon sieben Tage lang zurücknehmen kann.

[Website (Englisch)](https://swale.nafru.com/en/) | [Download](https://github.com/0furkancolak/swale/releases/latest) | [Sponsor](https://github.com/sponsors/nafrucom)

[English](README.md) | [Türkçe](README.tr.md) | Deutsch

[![Neueste Version](https://img.shields.io/github/v/release/0furkancolak/swale?label=Version)](https://github.com/0furkancolak/swale/releases/latest)
[![Status der CI](https://github.com/0furkancolak/swale/actions/workflows/ci.yml/badge.svg)](https://github.com/0furkancolak/swale/actions/workflows/ci.yml)
[![Lizenz: Apache-2.0](https://img.shields.io/badge/Lizenz-Apache--2.0-blue)](LICENSE)

</div>

![Das Fenster von Nafru Swale: links ein Baum der Datenbanken, rechts die bezahlten Bestellungen der Tabelle orders](docs/swale.png)

## Ein falscher Befehl in der Produktion

Sie arbeiten mit mehreren Arten von Datenbanken, jede mit eigenem Werkzeug, und eines der offenen Fenster ist die Produktion. Ein vergessenes `WHERE` genügt, um Daten zu verlieren.

Nafru Swale öffnet PostgreSQL ebenso wie Redis in einem Fenster. Jede Änderung wartet auf eine Prüfung, die den Befehl und die Zahl der Zeilen zeigt. Eine Verbindung, die als Produktion oder gar nicht markiert ist, öffnet schreibgeschützt. Viele Änderungen lassen sich sieben Tage lang zurücknehmen, und wenn das nicht geht, sagt es die Prüfung vor der Ausführung. Geschrieben in Rust mit [GPUI](https://gpui.rs).

## Funktionen

- **Mit einem Klick in lokale Datenbanken.** Nafru Swale findet, was auf Ihrem Rechner läuft, auch in Containern, und meldet sich mit den Angaben des Containers oder Ihrer eigenen `~/.pgpass` und `~/.my.cnf` an. Passwörter rät es nie.
- **Ein Baum für den ganzen Server.** Jede Datenbank, bis zu Spalten, Indizes und dem SQL, das eine Tabelle anlegt.
- **Bearbeiten im Raster.** Änderungen warten, bis Sie speichern, und die Prüfung zeigt zuerst den Befehl und die Zahl der Zeilen.
- **Sieben Tage rückgängig.** Gespeicherte Änderungen, gelöschte Zeilen und gelöschte Tabellen in PostgreSQL, MySQL und SQLite. Ist etwas zu groß zum Aufbewahren, werden Sie vor der Ausführung zweimal gewarnt.
- **Abfragen.** Vorschläge, einzelne Befehle, Verlauf, gespeicherte Abfragen, EXPLAIN und Export als CSV, JSON, Markdown und Excel.
- **Diagramme.** Tabellen und ihre Beziehungen, Entwürfe in DBML und die Schritte, die einen Entwurf in eine Datenbank bringen.
- **Eine Ansicht für jede Art.** Ein Baum der Schlüssel für Redis, Dokumente für MongoDB und Qdrant.
- **SSH-Tunnel.** Über das `ssh` Ihres Rechners, `~/.ssh/config`, der Agent und ProxyCommand funktionieren also weiter.
- **Claude als Assistent, wenn Sie möchten.** Mit Ihrem eigenen API-Schlüssel schreibt, erklärt oder korrigiert er eine Abfrage. Zeilen sieht er nie, und nichts davon läuft von selbst. Ein lokaler MCP-Server kann anderen Clients die Struktur anbieten und ist standardmäßig aus.

Passwörter bleiben im Schlüsselbund des Systems und werden nie in eine lesbare Datei geschrieben. [docs/SAFETY.md](docs/SAFETY.md) (auf Englisch) enthält alle Regeln und wovor Nafru Swale nicht schützen kann.

## Datenbanken

| Zeilen bearbeitbar | Felder bearbeitbar | Nur lesen |
| --- | --- | --- |
| PostgreSQL, MySQL, MariaDB, SQLite | MongoDB, Redis, Qdrant | ClickHouse, SQL Server |

CockroachDB, TimescaleDB, Supabase, Neon, PlanetScale, Valkey und Dragonfly verbinden sich über die Engine, zu der sie kompatibel sind.

**Nie mit einem echten Server oder Konto getestet:** SQL Server, Supabase, Neon, PlanetScale, Cassandra, ScyllaDB, Elasticsearch und OpenSearch.

## Installation

Nach der Installation heißt die App einfach "Swale": `Swale.app` auf dem Mac, "Swale" im Startmenü von Windows und im Menü eines Linux-Desktops.

### macOS

Mit [Homebrew](https://brew.sh). Das Mac-Paket läuft auf Apple Silicon und Intel.

```sh
brew install --cask 0furkancolak/tap/swale
```

### Windows

Mit [Scoop](https://scoop.sh):

```powershell
scoop bucket add 0furkancolak https://github.com/0furkancolak/scoop-bucket
scoop install swale
```

### Installationsdateien

Auf [der Seite der neuesten Version](https://github.com/0furkancolak/swale/releases/latest) liegen `.dmg` für den Mac, `-setup.exe` für Windows, `.deb` für Debian und Ubuntu und ein `.tar.gz` für andere Linux-Systeme. Das Mac-Paket ist signiert und von Apple freigegeben. Die Windows-Datei ist nicht signiert, deshalb warnt Windows beim Öffnen.

### Aus dem Quellcode

Mit [Rust](https://rustup.rs) und auf dem Mac zusätzlich Xcode. Die Pakete, die Linux braucht, stehen in [ci.yml](.github/workflows/ci.yml).

```sh
git clone https://github.com/0furkancolak/swale
cd swale
cargo run --release
```

`SWALE_DATA_DIR=/some/folder` hält einen Versuch von Ihren echten Verbindungen getrennt. `packaging/package.sh` und `packaging/installers.sh` erzeugen, was auf der Release-Seite liegt.

## Schnellstart

1. Öffnen Sie "Add connection". Datenbanken, die auf Ihrem Rechner laufen, auch in Containern, stehen dort. Ein Klick meldet Sie an, fehlt ein Passwort, öffnet sich das Formular.
2. Markieren Sie die Verbindung als Development, Staging oder Production. Ohne Markierung gilt sie als Produktion und öffnet schreibgeschützt. Wenn Sie ihren Namen eintippen, ist das Schreiben für 15 Minuten freigegeben.
3. Wählen Sie eine Tabelle im Baum und tippen Sie in eine Zelle, um sie zu ändern. Geschrieben wird noch nichts.
4. Beim Speichern öffnet sich die Prüfung. Sie zeigt den Befehl und die betroffenen Zeilen, und nur Sie können bestätigen.
5. Die Seite Changes listet auf, was gelaufen ist, und nimmt es zurück, wo das möglich ist.

| Taste | Wirkung |
| --- | --- |
| `⌘K` | Schnellsuche nach Tabellen, Verbindungen und Seiten |
| `⌘⇧N` | Neue Verbindung |
| `⌘T` | Neue Abfrage |
| `⌘Enter` | Führt den Befehl oder die Auswahl aus. Ändert er Daten, öffnet sich zuerst die Prüfung |
| `⌘F` | Filtert die Zeilen einer Tabelle |
| `⌘S` | Öffnet die Prüfung Ihrer Änderungen in einer Tabelle |
| `F1` | Listet alle Tasten auf |

Unter Windows und Linux steht Ctrl an der Stelle von ⌘. Enter bestätigt nie eine Änderung.

## Grenzen

**Halten Sie von allem Wichtigen eine Sicherung bereit**, wie bei jedem Werkzeug, das eine Datenbank ändern kann. **Unter Windows und Linux hat Nafru Swale noch niemand von Hand benutzt.**

| System | Was getestet wurde |
| --- | --- |
| Mac, Apple Silicon | Von Hand benutzt unter macOS 27. Das Fenster öffnet sich auch unter macOS 15 bei GitHub |
| Mac, Intel | Das Fenster öffnet sich mit Rosetta unter macOS 15. Nie auf einem echten Intel-Mac getestet |
| Windows, 64 Bit | Unter Windows Server 2022 bei GitHub läuft die Installation, das Fenster öffnet sich, und die Tests bestehen |
| Linux, 64 Bit | Unter Ubuntu 22.04 bei GitHub lässt sich das `.deb` installieren, das Fenster öffnet sich mit X11 und Wayland, und die Tests bestehen |

- Der stärkste Schutz für die Produktion ist ein Datenbankbenutzer ohne Schreibrechte. Die Prüfung liest den Text eines Befehls und sieht nicht alles, was eine Funktion auf dem Server tut.
- SQL Server, MongoDB, Cassandra und ScyllaDB kennen keine schreibgeschützte Sitzung. Bei ihnen sowie bei Redis, Qdrant, Elasticsearch und OpenSearch sind Listen erlaubter Befehle der einzige Schutz neben den Rechten des Benutzers.
- Unter Windows und Linux gibt das System ein gespeichertes Passwort ohne Rückfrage an jedes Programm derselben Person.
- Rückgängig gibt es für PostgreSQL, MySQL und SQLite. Was ein Trigger anderswo geändert hat, kommt nicht zurück.
- Sicherung, Wiederherstellung und das Zurückholen mancher gelöschter Objekte fehlen unter Windows.
- Die Mac-App ist für macOS 11 und neuer gebaut, getestet wurde aber nichts Älteres als macOS 15.
- Unter Windows wurden Tunnel, der Assistent sowie Klicken und Tippen im echten Fenster nie getestet.

Mehr in [docs/SAFETY.md](docs/SAFETY.md), [docs/WINDOWS.md](docs/WINDOWS.md) und [docs/LINUX.md](docs/LINUX.md) (auf Englisch).

## Dokumentation

Diese Texte sind auf Englisch:

- [Sicherheit](docs/SAFETY.md) und [Rückgängig](docs/UNDO.md): wer Daten ändern darf, was wie lange aufbewahrt wird
- [Tastenkürzel](docs/SHORTCUTS.md)
- [Wie Datenbanken gefunden werden](docs/DISCOVERY.md), die auf Ihrem Rechner laufen
- [Windows](docs/WINDOWS.md) und [Linux](docs/LINUX.md): was dort anders ist und was fehlt
- [Änderungen](CHANGELOG.md)

## Mitmachen

Fehler und Ideen sind in [den Issues](https://github.com/0furkancolak/swale/issues) willkommen. `cargo test --features driver` führt die Tests aus. [docs/CONTRIBUTING.md](docs/CONTRIBUTING.md) (auf Englisch) zeigt, wo was liegt. Sicherheitsprobleme gehören nicht in ein öffentliches Issue. [SECURITY.md](SECURITY.md) beschreibt die private Meldung.

## Unterstützung

Wenn Ihnen Nafru Swale nützt, können Sie das Projekt über [GitHub Sponsors](https://github.com/sponsors/nafrucom) unterstützen. Alle Funktionen bleiben in jedem Fall kostenlos. Für alles andere gibt es [die Kontaktseite von Nafru](https://nafru.com/de/kontakt).

## Lizenz

[Apache-2.0](LICENSE). Die Lizenzen der enthaltenen Software stehen in [THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt). Versionen vor 0.2.0 erschienen unter der MIT-Lizenz. Die Schriften Outfit und Geist Mono stehen unter der SIL Open Font License. Die Logos der Datenbanken sind Marken ihrer Inhaber und benennen nur die Datenbank, zu der eine Verbindung gehört.
