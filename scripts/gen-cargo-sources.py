#!/usr/bin/env python3
"""Generate packaging/flatpak/cargo-sources.json from Cargo.lock.

Flathub builds offline, so every crate is listed as a flatpak-builder source
(crates.io download + sha256 from Cargo.lock) and unpacked into a vendor
directory, with a cargo config pointing crates.io at it. Same output format as
flatpak-builder-tools' flatpak-cargo-generator, for crates.io-only lockfiles;
stdlib only, no network access.

Usage: scripts/gen-cargo-sources.py   (run again whenever Cargo.lock changes)
"""

import json
import sys
import tomllib
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"
VENDOR = "cargo/vendor"

CONFIG = f"""\
[source.vendored-sources]
directory = "{VENDOR}"

[source.crates-io]
replace-with = "vendored-sources"
"""


def main() -> int:
    lock = tomllib.loads((REPO / "Cargo.lock").read_text())
    sources = []
    for pkg in lock["package"]:
        src = pkg.get("source")
        if src is None:
            continue  # workspace member
        if src != CRATES_IO:
            print(f"unsupported source for {pkg['name']}: {src}", file=sys.stderr)
            return 1
        name, version, checksum = pkg["name"], pkg["version"], pkg["checksum"]
        dest = f"{VENDOR}/{name}-{version}"
        sources.append({
            "type": "archive",
            "archive-type": "tar-gzip",
            "url": f"https://static.crates.io/crates/{name}/{name}-{version}.crate",
            "sha256": checksum,
            "dest": dest,
        })
        sources.append({
            "type": "inline",
            "contents": json.dumps({"package": checksum, "files": {}}),
            "dest": dest,
            "dest-filename": ".cargo-checksum.json",
        })
    sources.append({"type": "inline", "contents": CONFIG, "dest": "cargo", "dest-filename": "config.toml"})
    out = REPO / "packaging/flatpak/cargo-sources.json"
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(sources, indent=4) + "\n")
    print(f"{out.relative_to(REPO)}: {len(sources) // 2} crates")
    return 0


if __name__ == "__main__":
    sys.exit(main())
