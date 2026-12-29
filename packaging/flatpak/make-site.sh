#!/bin/sh
# Make the Flatpak update repository (published on GitHub Pages) from a signed
# release bundle:
#   GNUPGHOME=… make-site.sh Goggles-X.Y.Z-x86_64.flatpak OUTDIR URL
# GNUPGHOME must hold the secret half of update-key.gpg.
set -eu
bundle=$1 out=$2 url=$3
here=$(dirname "$0")
app=io.github.nascencestudio.Goggles
key=$(gpg --show-keys --with-colons "$here/update-key.gpg" | awk -F: '/^fpr/{print $10; exit}')

mkdir "$out"
ostree init --mode=archive --repo="$out/repo"
flatpak build-import-bundle "$out/repo" "$bundle"
# The bundle was signed when it was built; without that, no copy would take it.
# (ostree reads public keys from *.gpg files, not from gpg's own keyring.)
ref=$(ostree --repo="$out/repo" refs | grep "^app/$app/")
keys=$(mktemp -d)
cp "$here/update-key.gpg" "$keys/"
LC_ALL=C ostree --repo="$out/repo" show --gpg-homedir="$keys" "$ref" | grep 'Good signature'
rm -r "$keys"
flatpak build-update-repo --title=Goggles --gpg-sign="$key" --gpg-homedir="$GNUPGHOME" "$out/repo"

# Installs Goggles from here in one step.
cat > "$out/goggles.flatpakref" <<EOF
[Flatpak Ref]
Name=$app
Branch=$(echo "$ref" | cut -d/ -f4)
Title=Goggles
Homepage=https://github.com/nascencestudio/goggles
Url=$url/repo/
SuggestRemoteName=goggles
IsRuntime=false
RuntimeRepo=https://dl.flathub.org/repo/flathub.flatpakrepo
GPGKey=$(base64 -w0 "$here/update-key.gpg")
EOF
cat > "$out/index.html" <<EOF
<!doctype html>
<html lang="en"><meta charset="utf-8"><title>Goggles</title>
<meta name="viewport" content="width=device-width">
<p>This is where <a href="https://github.com/nascencestudio/goggles">Goggles</a>
gets its Flatpak updates. To install it:</p>
<pre>flatpak install --user $url/goggles.flatpakref</pre>
</html>
EOF
