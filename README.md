# Goggles

A fast, security-first, unofficial client for GOG on Linux. Native Rust throughout: a
`goggles-core` library and an egui (dark mode) desktop app. There is no web UI,
no JavaScript and no IPC layer.

Goggles is not affiliated with or endorsed by GOG sp. z o.o. "GOG" is used only
to say what Goggles works with.

![Goggles library with a game's details](packaging/screenshots/library.png)

## Build & run

```sh
# Arch / CachyOS
sudo pacman -S --needed webkit2gtk-4.1     # recommended: the sign-in window
sudo pacman -S --needed innoextract        # optional: unpack Windows-only games
sudo pacman -S --needed umu-launcher wine  # optional: play Windows games
# optional: devilutionx (AUR), plays GOG's Diablo / Hellfire natively
# optional: jazz2-bin (AUR), plays GOG's Jazz Jackrabbit 2 natively

cargo build --release                      # target/release/{goggles,goggles-login}
cargo run --release -p goggles             # build goggles-login first (above)
cargo test
```

To get the app icon and a launcher entry (Wayland compositors take the icon
from the desktop entry, not the window):

```sh
scripts/install-desktop.sh              # uses target/release/goggles
scripts/install-desktop.sh --uninstall
```

## Layout

```
crates/goggles-core   All logic, no GUI deps: auth, GOG API, downloads,
                      installs, launching. Unit-tested.
crates/goggles        egui app (OpenGL via glow). No web engine, no GTK.
crates/goggles-login  The sign-in window: the only part that links WebKitGTK.
```

Icons: [Font Awesome Free](https://fontawesome.com) 6.7.2 (icons CC BY 4.0, fonts
SIL OFL 1.1), embedded from `crates/goggles/assets/fonts/` with SHA-256 sums.

## Sign-in

**Sign in** opens a small GOG sign-in window (`goggles-login`). Sign in there
and it closes by itself; that's it. The session is remembered in your system
keyring, so this happens once.

Why a separate program: every third-party GOG client has to use the GOG Galaxy
client ID, and GOG fixes its redirect to its own `on_login_success` page, so
the only way to catch the result automatically is to show the login page
ourselves, which needs a web engine. That engine (system WebKitGTK) lives only
in `goggles-login`, a separate process with an incognito webview whose whole
interface is one line on stdout. The main `goggles` binary links no web engine
or GTK at all, and looks for `goggles-login` only next to itself, never on
`PATH`.

**Fallback:** if `goggles-login` or WebKitGTK is missing (or you click *Use my
web browser instead*), sign-in opens in your own browser. Copy the address of
the blank page you land on (Ctrl+L, Ctrl+C) and Goggles picks it up from the
clipboard, or paste it into the dialog. The clipboard is watched only during
browser sign-in (at most 20 minutes). Its text is checked and discarded
immediately, never logged or stored, and only an exact
`https://embed.gog.com/on_login_success?…code=…` address is used.

## Security model

| Threat | Mitigation |
|---|---|
| Password theft | Login runs on GOG's own page in a **separate process** (`goggles-login`) with an incognito webview and no bridge to the app; the main app links no web engine. Only the redirect URL comes back, and the one-time `code` is checked strictly for host, path and charset. New windows, downloads, devtools and non-web schemes are refused. The browser fallback never touches the password at all. |
| Token theft | Only the refresh token is stored, in the OS keyring (Secret Service). No plaintext fallback: if the keyring is unavailable, the session simply isn't remembered. Tokens are redacted from `Debug` output, and URLs (which carry CDN tokens) are stripped from every error. |
| Bearer token leaks | The `Authorization` header is only ever sent to a fixed allowlist of `*.gog.com` API hosts. |
| Network tampering | rustls with the OS trust store, TLS ≥ 1.2, HTTPS-only, including every redirect. |
| Corrupt or tampered installers | Every file is verified against GOG's published MD5 before install. Optional strict mode refuses files without a checksum. |
| Malicious archives | Linux installers are **never executed**: the embedded zip is read directly. Every entry is path-validated before anything is written, symlinks can't leave the game dir (including chained links), setuid bits are stripped, and size limits guard against zip bombs. |
| Compromised UI (XSS → RCE) | Strict CSP (`script-src 'self'`, no inline, no remote). No `innerHTML`: all GOG data goes through `textContent`. Prototype frozen. IPC commands take **only IDs and enums**, never paths, URLs or command lines. The install folder changes only via a native picker run by the backend, and the Windows runner is an enum. Each command is individually allow-listed for the main window only. |
| Path traversal | Directory names are sanitized; manifest paths (`goggame-*.info`) are confined to the game dir; uninstall refuses any path not strictly inside the install root it was installed to. |
| Malicious updates | Updates to Goggles itself must be signed with the project's keys: the Flatpak's by GPG, checked by Flatpak; the AppImage's by an Ed25519 signature over the exact version, size and SHA-256, checked before the file is swapped in. Older versions are refused. The keys are only available to the signing jobs of a tagged release, and nothing is offered until a person publishes that release. |
| Supply chain | No JavaScript or npm anywhere; a single-language Rust dependency tree that `cargo audit` can cover. |

## Speed

- The library renders instantly from a disk cache, then refreshes in the background (pages fetched in parallel).
- Cover art is cached on disk, decoded and downscaled on worker threads, and GPU textures are capped by an LRU.
- Downloads: parallel files per game, parallel games, resume after cancel/crash (HTTP Range), MD5 computed while streaming, automatic retry with backoff.
- Extraction runs in parallel across CPU cores, and installs land atomically (staging dir, then rename).
- The grid is virtualized: only visible rows are laid out and drawn, so a 2,000-game library scrolls smoothly. The UI only repaints when something changes.
- Release profile: fat LTO, 1 codegen unit, stripped.

## Status

Working: sign-in, library, search/filter, details, install (native Linux and,
via innoextract, Windows), resume/cancel, uninstall, launch/stop (native, or
umu-run/wine for Windows games), game updates (full installers), DLC, extras/goodies,
cloud saves for Windows games, a wishlist (with store prices and catalog
search), ProtonDB ratings for games without a Linux version, settings. GOG's Diablo and Hellfire are played
with [DevilutionX](https://github.com/diasurgical/devilutionX) when it's
available (the Flatpak includes it): their menus don't draw under Wine
([Wine bug 59782](https://bugs.winehq.org/show_bug.cgi?id=59782)). GOG's Wine
launch options stay in the Play menu. Jazz Jackrabbit 2 is played the same way
with [Jazz² Resurrection](https://github.com/deathkiller/jazz2-native).

Controllers: Linux games, Proton games and Jazz Jackrabbit 2 use them directly.
In DOS games (with [DOSBox Staging](https://www.dosbox-staging.org), also in the
Flatpak) a controller presses the game's keys; "Controller" and "Change buttons…"
in the game's options change how.

DOS games that play their music over MIDI need a set of instruments. The Flatpak
includes one; elsewhere, Goggles uses the one your distribution installs (such as
Arch's `soundfont-fluid`).

DLC can be added to installed games, and updates keep it in step.

ProtonDB ratings: when you open a game that has no Linux version, Goggles asks
GOG's GamesDB for its Steam ID and protondb.com for that game's rating (the
Steam version's, which GOG's build usually matches). ProtonDB sees which of
those games you open; nothing else is sent, and answers are cached for a day.
Turn it off in Settings.

Goggles has a tray icon while it runs, and closing the window keeps it there
(on desktops with a tray), so downloads and cloud saves carry on. Click the
icon to open the window; quit from its menu, from the account menu in the
window or with Ctrl+Q. Settings can make closing quit instead. Starting Goggles
again shows the one already running.

Goggles updates itself: once a day it asks GitHub whether there's a newer
version (Settings can turn that off), shows what changed, and installs it only
when you say so. That works for the Flatpak and the AppImage; other installs
get a link to the release.

Not yet: GOG's patch files (updates use full installers), removing a single DLC.
Goggles is a Linux client; macOS games aren't supported.

## How Goggles is made

Goggles is written by an AI: Anthropic's Claude (via Claude Code) wrote the
code, the packaging and most of the documentation. I don't take credit for the
code. I'm not a Rust programmer. Commits made this way carry a
`Co-Authored-By: Claude` line.

My part is deciding what Goggles should be and holding it to that: security
and speed first, then features. I test every change on my own machine with
real GOG games before it counts as done. The code has automated tests and is
checked with Rust's linter (clippy). Some of the security rules are deliberate:
no shell is ever used to start games, files from installers can't escape the
game folder, and sign-in tokens live in the system keyring (see
[Security model](#security-model)).

If that's a dealbreaker for you, that's fair, and I'd rather you know up front.
If you do use it, bug reports, contributions, and especially security reviews are very
welcome: please open an issue.

Mostly, I just wanted something working consistently. I couldn't get other solutions
to work well enough, or they were just clunky (IMHO). I just wanted something clean,
fast, secure, and dedicated to GOG. It worked well enough (from my perspective) that 
I thought I'd just post it up on GitHub if anyone else was interested.

## License

Goggles is free software: you can redistribute it and/or modify it under the
terms of the GNU General Public License as published by the Free Software
Foundation, either version 3 of the License, or (at your option) any later
version. See [LICENSE](LICENSE).

Bundled third-party assets keep their own licenses: Font Awesome Free icons
(CC BY 4.0) and fonts (SIL OFL 1.1), and egui's default fonts (OFL 1.1 and the
Ubuntu Font Licence).

The Flatpak also includes programs under their own licenses: DevilutionX
(Sustainable Use License, shipped as `share/licenses/.../devilutionx/LICENSE.md`;
built without Discord or ZeroTier), DOSBox Staging (GPL-2.0-or-later), Jazz²
Resurrection (GPL-3.0) with libopenmpt (BSD-3-Clause), innoextract (zlib),
umu-launcher (GPL-3.0), and the GeneralUser GS instruments (its own permissive
license, shipped as `share/licenses/.../generaluser-gs/LICENSE.txt`).
