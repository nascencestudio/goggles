# TODO

## Packaging & distribution

Plan agreed 2026-12-13: **Flatpak first** (covers Bazzite, SteamOS, Ubuntu, Pop!_OS,
Fedora, Mint), **AUR** for Arch-family, optional `.deb`/`.rpm` on GitHub Releases.
2026-12-14: sign-in window split into its own binary, `goggles-login` (the only part
linking WebKitGTK); main `goggles` links only libc. Without `goggles-login`/WebKit, sign-in
falls back to the user's browser + clipboard pickup. So an **AppImage** is now easy.

- [x] User to try the new sign-in window and the browser fallback (both work, 2026-12-20)
- [x] Every package must ship `goggles-login` **next to** `goggles` (it's only looked up there):
      checked 2026-12-20, Flatpak `/app/bin`, AppImage `usr/bin`, AUR `/usr/bin`

Decisions needed before starting:
- [x] App ID: `io.github.nascencestudio.Goggles` (decided 2026-12-14; `goggles_core::APP_ID`)
- [x] Windows-game support: **in the first Flatpak release** (decided 2026-12-14)
- [x] License: GPL-3.0-or-later (decided 2026-12-14; LICENSE added)

Flatpak:
- [x] Switch the app id to the reverse-DNS ID; desktop file and icon renamed to match
      (`goggles-login` uses the same id). Config dir and keyring service stay `goggles`.
- [x] Manifest: `packaging/flatpak/io.github.nascencestudio.Goggles.yml` (GNOME 51 runtime; builds + installs)
- [x] Permissions: wayland+x11 (games), dri, input, pulseaudio, network, secrets, `~/Games`,
      `--persist=.` (games' home writes stay private), multiarch, per-app-dev-shm
- [x] `--device=all` (decided 2026-12-14: installs on Flatpak < 1.16 too)
- [x] Other drives: `/run/media`, `/media`, `/mnt` granted; a picked portal path
      (`/run/user/…/doc/…`) is turned back into the real path (`sandbox.rs`), or the user is
      told the `flatpak override` command
- [x] Compat libs for older GOG Linux games: libjpeg.so.8, libbsd/libmd, SDL 1.2 (sdl12-compat),
      libFLAC.so.8 (FLAC 1.3.4) + libcaca.so.0 for GOG's DOSBox builds (Cannon Fodder, 2026-12-19),
      GLU. Add more as games report missing libraries (64-bit only so far)
- [x] Old bundled libxcb (2026-12-20): GOG's native games put their own X libs first, and today's
      GL drivers need libxcb 1.12+ (Victor Vran, 32-bit: exit 139). Native launches preload
      `/usr/$LIB/libxcb.so.1` (the loader picks the 32/64-bit folder); Victor Vran then runs
- [ ] 32-bit versions of the compat libs, if 32-bit Linux games need them (Victor Vran needed none)
- [x] innoextract (upstream master 6e9e34e, 1.10-dev) + static Boost 1.92 built in
- [x] Windows games: umu-launcher 1.4.4 zipapp built in (it downloads Proton + Steam
      Runtime itself on first use); Compat.i386 + GL32 extensions added
- [ ] Test in the Flatpak: a Linux game, a 32-bit Linux game (Victor Vran works, 2026-12-20), a Windows game via umu,
      sign-in window, keyring restore (Beneath a Steel Sky: libs now resolve, needs a play test)
- [x] Offline Rust build: `scripts/gen-cargo-sources.py` → `packaging/flatpak/cargo-sources.json`
      (rerun when Cargo.lock changes)
- [x] AppStream metainfo (validates)
- [x] Screenshots in the metainfo + README (packaging/screenshots/, 2026-12-18)
- [x] Published github.com/nascencestudio/goggles (2026-12-18). Still to do: switch the manifest
      source from `dir` to a git tag
- [ ] (On hold, 2026-12-18: user isn't aiming for wide reach; GitHub Releases first.)
      Submit to Flathub. **Flathub's Generative AI policy (Sept 2026) applies**: disclose the
      AI-written code/docs/packaging (README "How Goggles is made"); the **Flathub manifest
      must contain no AI-written content, even disclosed**, so the user writes it by hand
      (packaging/flatpak/ stays for local + GitHub Releases builds); the user opens the PR and
      writes its description and reviewer replies, with no AI. Reviewers may still reject it
      for the amount of AI code. Fallback: `.flatpak` bundle on GitHub Releases

Other channels:
- [ ] AppImage on GitHub Releases (static type2 runtime; zsync update info). Bundle
      `goggles-login` but use the **system** WebKit (no bundling); browser fallback otherwise
- [ ] AUR `PKGBUILD` (depends: `webkit2gtk-4.1`; optdepends: `innoextract`, `umu-launcher`, `wine`)
- [ ] `.deb` (cargo-deb) and `.rpm` (cargo-generate-rpm), built on the **oldest**
      supported distro (e.g. Ubuntu 22.04 container) so the C library version works everywhere
- [x] GitHub Actions CI (2026-12-19): fmt, clippy (-D warnings), tests, release build, cargo-deny
      (advisories/licenses/sources; policy in deny.toml), weekly re-check; actions pinned by SHA.
      Dependabot (weekly, grouped). SECURITY.md (user must enable private vulnerability reporting)
- [x] Release workflow (2026-12-19, .github/workflows/release.yml): tag vX.Y.Z -> Flatpak bundle +
      AppImage (built on Ubuntu 22.04, pinned type2 runtime) -> **draft** release with SHA256SUMS
      and build provenance. Tag must match Cargo.toml + metainfo. Manual run = artifacts only
- [x] Manual runs pass (Flatpak ~17 min, AppImage ~6 min); v0.1.0 tagged 2026-12-19
- [x] v0.2.0 released 2026-12-20 (Flatpak bundle + AppImage, SHA256SUMS and provenance checked);
      the outdated v0.1.0 draft deleted (the user's empty "Initial Release" on v0.1.0 kept).
      packaging/aur/ bumped to 0.2.0 (checksum of the tag tarball; test-built with makepkg)
- [x] v0.2.1 released 2026-12-29 (files, SHA256SUMS and provenance checked); packaging/aur/ bumped
- [x] v0.3.0 released 2026-12-29 (files, SHA256SUMS and provenance checked); packaging/aur/ bumped
      (test-built with makepkg)
- [x] v0.3.1 released 2026-12-30 (same checks); packaging/aur/ bumped
- [x] v0.3.2 released 2026-12-30 (same checks); packaging/aur/ bumped
- [ ] Upload packaging/aur/ to the AUR (user needs an AUR account + SSH key)
- [x] **Self-update** (2026-12-29, for 0.3.0; docs/RELEASING.md): Update button, notes, Flatpak via its
      portal from GitHub Pages (GPG), AppImage via a signed manifest (Ed25519). Built and tested
      locally; keys made and committed. publish.yml ran for real with 0.3.0: site, signatures and a
      full install from it checked. 0.3.0 -> 0.3.1 with the Update button works (user, Flatpak,
      2026-12-30). <=0.2.1 update by hand once
  - [ ] Still untested: a real AppImage updating itself
- [x] Flatpak installed over <=0.2.1 kept `gpg-verify=false`, so signatures weren't checked (found
      2026-12-30): `flatpak remote-modify --user --gpg-verify goggles-origin`, in the release notes
- [ ] Revisit zbus 5 -> 6 when zbus-secret-service-keyring-store moves (RUSTSEC-2026-0370/71/72,
      unmaintained only, ignored in deny.toml)

Housekeeping:
- [x] Font Awesome attribution (2026-12-20): in the README and assets/fonts/; its license file now
      ships in the Flatpak, AppImage and AUR package (AUR license= lists OFL-1.1, CC-BY-4.0)
- [x] "for GOG" wording only, no GOG logo (checked 2026-12-20): desktop GenericName "Game Library"
      (was "GOG Client"); README and metainfo say unofficial / not affiliated with GOG
- [x] README note: uses the GOG Galaxy public client ID, like every third-party client (in "Sign in")

## Features not built yet
- [x] Store button (gog.com in the browser; GOG has no purchase API) + red badge on Refresh
      counting purchases since the last refresh (owned-ID check on window focus, max 1/min)
- [x] Proton per game (2026-12-19): "Ran with" from the umu log line; dropdown Default
      (UMU-Proton) / GE-Proton latest / any installed build (PROTONPATH). Settings: list
      installed builds, download GE-Proton releases (SHA-512 + GitHub SHA-256, safe unpack,
      marker file; only Goggles' own builds can be removed). User to test in the Flatpak
- [x] Game updates: after each refresh, installed games are checked against GOG's installer versions; Update lays the new installer over the game folder (saves kept, undone on failure). Full installers only, no GOG patches. User to test.
- [x] DLC (2026-12-20; tested with Victor Vran + Fractured Worlds, Linux, plays with the DLC): details panel "DLC (n of m owned)" lists
      each DLC (installed / Install + size / not owned / no installer for this OS / install the game
      first) and "Install all". Installs lay the DLC's installer (same OS + language as the game)
      over the game folder with the update merge; recorded in installed.json (`dlcs`). Updates also
      re-lay installed DLC GOG has a newer version of (a DLC-only update counts). No DLC uninstall
      (removing the game removes them). Not-owned DLC have a "Store page" button; the page reloads
      when a purchase is noticed on window focus
- [x] Extras/goodies downloads: Extras section in the details panel; saved as GOG ships them under `<install folder>/Extras/<game>/`. User to test.
- [x] Cloud saves (Windows games: automatic sync around play, per-game switch, conflict prompt, backups of replaced saves)
- [x] Wishlist (2026-12-20): "Wishlist" tab with covers, platforms and prices (sale badges) in
      the account's country; click opens a side panel (genres, platforms, price, developer,
      year, description, "View on GOG", wishlist toggle), the heart removes it; "Find games on
      GOG" searches the public catalog to add games. Wishlist read/add/remove on embed.gog.com
      (unofficial); titles/covers/prices/search are public, sent without the token. Public parts
      checked live (`live_store_public`). User to test add/remove; `live_wishlist_read`
      (signed in, read-only) checks the wishlist.json shape and account country

- [x] ProtonDB rating (2026-12-20) in the details panel of games with no Linux version: GOG
      GamesDB gives the Steam ID, ProtonDB's (undocumented) summary JSON the tier; colour pill
      links to the ProtonDB page. Public, no cookies, cached a day on disk (cache/protondb.json).
      On by default; Settings > "ProtonDB ratings" turns it off

- [x] Tray icon (2026-12-29): StatusNotifierItem + menu written on zbus 5 (`tray.rs`; ksni needs
      zbus 6). Closing keeps Goggles in the tray if there is one (Settings > "When closed").
      Wayland can't hide windows, so the window is really closed and a new one opened over the
      same app state; `wake.rs` wakes the UI either way. One running copy, by D-Bus name;
      a second launch shows the first. Works in the Flatpak (2026-12-29)

## Small polish
- [x] Launch menu next to Play: every launchable task from the GOG manifest (skip launchers,
      start expansions directly, e.g. Diablo / Hellfire)
- [x] Game folder missing (drive not mounted): grey dot, warning, "Remove from library";
      installs refuse a missing non-default install folder instead of creating it
- [x] Remember the last-used launch task per game? Decided 2026-12-20: no, Play always starts
      the game's main entry (the menu next to it starts the others). May revisit
- [x] GOG install scripts (`goggame-<id>.script`): `setRegistry` actions imported into the
      Wine prefix before launch (once per script version; HKCU/HKLM `Software\` only, HKLM
      mirrored to Wow6432Node). Fixes Diablo's "insert the CD" (DiabloInstall/DiabloCD)
- [x] Wrapper DLLs bundled next to a Windows game (ddraw, d3d8/9, dinput, dsound, winmm)
      are preferred over Wine's built-ins via WINEDLLOVERRIDES (Diablo/Hellfire white screen)
- [x] Play skips GOG's launcher when the primary task is category `launcher` and a `game`
      task exists (Diablo's DiabloLauncher.exe exits silently under Proton)
- [x] Per-game Compatibility switches (Windows games): bundled DirectX wrapper on/off,
      WineD3D instead of DXVK. Stored in installed.json
- [x] Diablo (DX)/Hellfire: menu redraw glitches (solved with DevilutionX, below) (white box top-left, pentagrams not animating,
      stale highlight) with GOG's d3d9 ddraw wrapper. WineD3D did NOT fix it (2026-12-15).
      Next ideas: dxcfg.exe/dxcfg.ini options (presentation=, display=), cnc-ddraw instead of
      GOG's wrapper, DXVK d3d9 options via dxvk.conf (e.g. d3d9.deferSurfaceCreation), or
      DevilutionX (the open-source Diablo engine) as a native option.
      2026-12-18: GOG wrapper's dxcfg.ini keys: presentation=application|windowed|fullscreen,
      vsync=application|enabled|disabled, scaling=fit|integer, display=desktop|application|WxH@Hz.
      2026-12-18 RESULT: not fixable via Wine. Wine bug 59782 (open, May 2026): the menu
      only repaints where touched; renderer-independent. Tried and failed: dxcfg
      presentation=windowed, root-folder Diablo.exe, cnc-ddraw 7.1 (fullscreen + windowed GL),
      PROTON_NO_NTSYNC, PROTON_ENABLE_WAYLAND, virtual desktop (X BadWindow), GE-Proton10-34.
      Everything reverted; GOG's ddraw.dll restored.
- [x] **DOSBox Staging for GOG's DOS games** (2026-12-19): GOG's Linux DOS games bundle DOSBox
      0.74/SDL 1.2 (garbled `output=overlay`, no reliable fullscreen, `cycles=max` lag).
      `dosbox.rs`: detect `run_dosbox "a.conf" "b.conf"` in start.sh, run Staging with GOG's
      confs + Goggles' own `data/dosbox/<id>.conf` last (game folder never edited). Options:
      Picture (sharp/CRT/smooth), CPU speed (Automatic = 20000 when GOG says max / 386 / 486 /
      Pentium). "GOG's DOSBox (original)" stays in the menu. Built in the Flatpak (0.83.1 +
      SDL2_image, iir1, asio, munt, FluidSynth (no drivers), zlib-ng; Flathub's SDL2 patch)
- [x] Cannon Fodder plays through Goggles with DOSBox Staging (2026-12-19)
- [x] GOG's other DOSBox layout (Descent, 2026-12-29): start.sh runs `game/PlayGame.sh`, which starts
      DOSBox with `-conf ./config/..`. It wasn't recognised, so GOG's DOSBox 0.74 ran (small window,
      garbled). Now detected too (`dosbox.rs`, `from_inner_script`). Descent plays well
- [x] DOS CPU speed had no effect where GOG's conf sets `cycles` (Descent 2 ran too fast, 2026-12-29):
      while `cycles` has a value, DOSBox Staging drops `cpu_cycles*`. Goggles now blanks it. Automatic:
      `max` = 486, `auto` = 486 real mode / Pentium protected mode. Checked by DOSBox's title bar.
      Descent 2 runs well (user, 2026-12-29); Cannon Fodder and Warcraft (`max`) now really run at 486 speed too
- [x] Windows-installed GOG DOS games (Warcraft, 2026-12-19): `DOSBOX\\dosbox.exe -conf ..` tasks
      get a "(DOSBox Staging)" variant that Play starts; GOG's stays as "(GOG's DOSBox, via Wine)".
      Also fixed for all Windows games: manifest paths matched case-insensitively, arguments
      split Windows-style (quotes), and GOG script `supportData` actions carried out once per
      script version (copies `__support/...` into the game folder; confined, no symlinks)
- [x] Warcraft plays well through Goggles (2026-12-19)
- [x] **DevilutionX for Diablo/Hellfire** (GOG id 1412601690), decided 2026-12-18: built
      from source into the Flatpak (1.5.5 vendored tarball; no Discord, no ZeroTier).
      `launch.rs` engine tasks: Play = "Diablo (DevilutionX)" (`--diablo --data-dir <root>`),
      "Hellfire (DevilutionX)" runs with cwd `hellfire/` (it also searches PWD for the MPQs).
      GOG's Wine tasks stay in the menu. Binary: next to `goggles`, else PATH.
- [x] Play-tested from the installed Flatpak: Diablo plays well (2026-12-18)
- [x] Hellfire (DevilutionX) plays well from the Flatpak (2026-12-18)
- [x] AUR PKGBUILD: optdepends `devilutionx`
- [x] NW.js games (CrossCode, 2026-12-20): fullscreen drew small in the top-left (NVIDIA +
      XWayland, Chromium's in-process GPU compositing). Fixed by hand with
      `--disable-gpu-compositing`; built in: Play starts `game/<binary>` from start.sh's `./"Name"`
      line directly with that flag, "GOG's start.sh (original)" stays in the menu. CrossCode
      works from the installed Flatpak (2026-12-29)
- [x] "Ran with" (2026-12-29) also names DOSBox Staging (it said "Not started yet" for anything but
      Proton); the "Download other Proton versions" link is now a button
- [x] Side panels (game details, wishlist) scroll as a whole, not just the description (2026-12-29)
- [x] Top bar: when it doesn't fit on one row, the tabs move to a second (2026-12-29)
- [ ] Controllers (asked 2026-12-20; user has PS4 + Xbox One pads over Bluetooth), for 0.3.0.
      Written 2026-12-29 and tested with virtual pads (uinput: wired Xbox, PS4, Bluetooth Xbox);
      system-wide remapping (uinput) stays out of Goggles
  - [x] DOS games: `gamepad.rs` translates DOSBox Staging's ready layouts (made for a wired Xbox
        pad) to the connected pad; "Controller" option: Automatic / Keyboard keys / Joystick
  - [x] Jazz² Resurrection 3.9.0 for Jazz Jackrabbit 2 (1597842603, 1351891846): engine task, built
        into the Flatpak; played with the shareware data. Its pad list never matches SDL 2.26+
        IDs (they contain a checksum of the name), so Goggles passes it the pad's exact mapping
  - [x] Jazz 2 works (user, 2026-12-29); Jazz 1 too
  - [x] "Change buttons…": own keys per DOS game (`keymap.rs`, asked by the user 2026-12-29)
  - [x] Jazz Jackrabbit Collection ran in GOG's DOSBox 0.74 (small, garbled window): its start.sh
        does `cd game` before `run_dosbox`. `dosbox.rs` now follows the script's `cd`s
  - [x] The user's Xbox One S pad (firmware 9.03, Bluetooth) sends KEY_BACK for View
  - [x] Real PS4 pad (054c:09cc, Bluetooth) works, in Descent too (user, 2026-12-30)
  - [x] Buttons doubled or swapped in Descent, Descent 2 and Cannon Fodder (user report, 2026-12-30): GOG's
        files set `buttonwrap=true`, so button 7 (R2) also counted as 3 (Square). Goggles now turns it
        off when a pad presses keys. Test layouts with GOG's own .conf, not an empty one.
        Works in 0.3.2 with the PS4 pad (user)
  - [ ] User to test: a game without its own layout, with a real pad
- [x] Own title bar with version number and Update button (2026-12-29, `titlebar.rs`)
- [x] DOS games in DOSBox Staging (user report on Tyrian 2000, 2026-12-29), all in `dosbox.rs`:
  - [x] No music: the game plays it over MIDI, and nothing on Linux turns that into sound. Now
        FluidSynth, with GeneralUser GS in the Flatpak (+32 MB)
  - [x] "?" for the frame of GOG's menu: Staging reads `.conf` as UTF-8, GOG writes code page 437
  - [x] Saves went into the game folder and never to GOG's cloud (Tyrian, Warcraft): Staging can't
        `mount` a folder written with backslashes, so `"..\cloud_saves" -t overlay` failed.
        Saves made before this (up to 0.2.1) stay in the game folder: say so in the release notes
- [x] "Quit Goggles" in the account menu (2026-12-29)
- [x] "First Windows launch: setting up Proton" showed on every launch of a game with cloud saves (user
      report on DOOM + DOOM II, 2026-12-30): that heading covered the cloud sync too. Now `SetupStep`
- [x] 0.3.0: PKGBUILD optdepends `jazz2-bin` (Jazz Jackrabbit 2), `soundfont-fluid` (DOS music)
- [ ] `Execute` script actions (redistributables, `directplay.cmd` "as admin") are skipped
      on purpose; revisit only if a game needs one (e.g. DirectPlay for LAN multiplayer)
- [x] Proton first-launch download shown in the details panel (umu log lines)
- [x] Games that close within 10 s of starting: toast + reason (missing library / exit code)
      + "Open log" button
- [x] Usual exit code (2026-12-20): learned from sessions of 10 s+ (Victor Vran always exits 139,
      the game crashing on the way out); a quick exit with it is the player quitting, not a failure
- [x] Purchases noticed after a store page is opened from Goggles: for 15 min, checked on focus
      (every 3 s at most) and every 30 s (DLC bought in the browser showed "Not owned" until a restart)
- [x] "Games at once" applies at once (2026-12-20): raising adds slots; lowering takes free
      slots now and busy ones as their games finish
- [x] Card hover tooltip only when the title is cut off (wishlist cards: also the old price)
- [x] Download progress can't pass 100%: the total is corrected with each file's exact size
      (checksum file or CDN) and never shown below the bytes received
 