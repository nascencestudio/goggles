# Releasing Goggles

## Once: the update keys

Installed copies only accept updates signed with the project's own keys: a GPG
key for the Flatpak and an Ed25519 key for the AppImage. To make them, on a
computer where `gh` is signed in as the repository's admin:

    scripts/setup-update-keys.sh

It stores the secret halves in the repository's `signing` environment, which
only `v*` tags can use, turns on GitHub Pages, and saves a backup in
`~/goggles-update-keys`. Then:

1. Put the two files from that folder somewhere safe and delete the folder.
   If both GitHub's copy and the backup are lost, installed copies can't be
   updated any more: everyone has to install Goggles again by hand.
2. Commit `packaging/flatpak/update-key.gpg` and
   `crates/goggles-core/update-key.pub`. These are public.

Until those are committed, releases work as before, without updates.

## Each release

1. Set the version in `Cargo.toml` (and the path dependencies on
   `goggles-core`), and add the release to
   `packaging/io.github.nascencestudio.Goggles.metainfo.xml`.
2. Push the tag `vX.Y.Z`. `release.yml` builds and signs the files and makes a
   **draft** release.
3. Write the draft's notes above "## Install", starting with "## What's new".
   That part is what people see in Goggles before they update: `###` headings,
   `-` lists and `**bold**` are shown, links as plain text.
4. Publish the draft, as the latest release. `publish.yml` then puts the
   Flatpak on GitHub Pages and adds `goggles-update.json` and its signature to
   the release, about 15 minutes later. From then on Goggles offers the
   version for installation; before that it only links to the release page.

If `publish.yml` failed: `gh workflow run publish.yml --ref vX.Y.Z`.

## Worth knowing

- **Never change the app ID** (`io.github.nascencestudio.Goggles`) or the
  desktop file's name. People's pinned icons and menu entries point to them,
  and turn into a question mark when they're gone.
- A Flatpak that asks for a **new permission** can't be installed from inside
  Goggles. Flatpak insists on asking, so people have to use their software
  center or `flatpak update`. Goggles tells them so.
- Copies from 0.2.1 and earlier don't know where updates come from; their
  owners install a newer version by hand once. On Flatpak that keeps the old
  `gpg-verify=false`, so updates still come over HTTPS but their signature isn't
  checked until they run the `flatpak remote-modify` line from the release notes
  (or uninstall and install again; that keeps games and settings).
