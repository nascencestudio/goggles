#!/bin/bash
# One-time setup for updates, run by the maintainer: makes the two signing
# keys, stores them as secrets only the signing jobs on GitHub can read, and
# turns on GitHub Pages. See docs/RELEASING.md.
#
#   scripts/setup-update-keys.sh [BACKUP_DIR]    (default: ~/goggles-update-keys)
#
# The secret keys go to GitHub and to BACKUP_DIR, nowhere else. KEEP THE
# BACKUP: with other keys, no installed copy would accept an update again.
set -euo pipefail
cd "$(dirname "$0")/.."
repo=nascencestudio/goggles
backup=${1:-$HOME/goggles-update-keys}
gpg_pub=packaging/flatpak/update-key.gpg
app_pub=crates/goggles-core/update-key.pub

die() { echo "$*" >&2; exit 1; }
for c in gh gpg openssl; do command -v $c >/dev/null || die "$c isn't installed"; done
[ ! -e "$gpg_pub" ] || die "There are keys already ($gpg_pub). New ones would cut off every installed copy."
[ ! -e "$backup" ] || die "$backup already exists."
[ "$(gh api "repos/$repo" --jq .permissions.admin)" = true ] || die "Run 'gh auth login' as an admin of $repo first."

echo "This makes new signing keys for $repo, stores them as GitHub secrets, turns on"
echo "GitHub Pages, and saves a backup in $backup."
read -rp "Go on? [y/N] " yes
[[ $yes == [yY]* ]] || exit 1

umask 077
mkdir -p "$backup"
# In memory where possible, and a short path (gpg's sockets need one).
tmp=$(mktemp -d "${XDG_RUNTIME_DIR:-/tmp}/gk-XXXXXX")
cleanup() { gpgconf --homedir "$tmp" --kill all || true; rm -rf "$tmp"; }
trap cleanup EXIT

echo "Making the keys…"
gpg --homedir "$tmp" --batch --quiet --passphrase '' \
  --quick-generate-key "Goggles updates" ed25519 sign never
gpg --homedir "$tmp" --batch --armor --export-secret-keys > "$backup/flatpak-secret.asc"
openssl genpkey -algorithm ed25519 -out "$backup/appimage-secret.pem"

echo "Setting up GitHub…"
# Only release tags can use the keys.
only_tags() {
  echo '{"deployment_branch_policy":{"protected_branches":false,"custom_branch_policies":true}}' |
    gh api -X PUT "repos/$repo/environments/$1" --input - >/dev/null
  if ! gh api "repos/$repo/environments/$1/deployment-branch-policies" \
    --jq '.branch_policies[] | select(.type == "tag") | .name' | grep -qxF 'v*'; then
    gh api -X POST "repos/$repo/environments/$1/deployment-branch-policies" \
      -f name='v*' -f type=tag >/dev/null
  fi
}
only_tags signing
gh secret set FLATPAK_GPG_KEY --repo "$repo" --env signing < "$backup/flatpak-secret.asc"
gh secret set APPIMAGE_KEY --repo "$repo" --env signing < "$backup/appimage-secret.pem"
gh api "repos/$repo/pages" >/dev/null 2>&1 ||
  gh api -X POST "repos/$repo/pages" -f build_type=workflow >/dev/null
only_tags github-pages

# Last: these files are what turns updates on. They're public.
umask 022
{
  echo "# Ed25519 public key (hex) that signs updates; see docs/RELEASING.md."
  openssl pkey -in "$backup/appimage-secret.pem" -pubout -outform DER |
    tail -c 32 | od -An -v -tx1 | tr -d ' \n'
  echo
} > "$app_pub"
gpg --homedir "$tmp" --batch --export > "$gpg_pub"

echo
echo "Done. Next:"
echo "  1. Put the two files in $backup somewhere safe (a password manager, or a USB"
echo "     stick in a drawer), then delete that folder."
echo "  2. Commit $gpg_pub and $app_pub (these are the public halves)."
