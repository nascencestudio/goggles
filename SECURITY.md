# Security

Goggles handles your GOG sign-in and runs games, so security problems
matter more than features here.

## Reporting a vulnerability

Please **don't open a public issue** for a vulnerability. Use GitHub's
private reporting instead: the repository's **Security** tab, then
**Report a vulnerability**. Include what you found, how to reproduce it,
and which version or commit you tested.

Expect a reply within a week. Fixes go out as soon as they're ready, and
you'll be credited in the release notes unless you'd rather not be.

## What's in scope

- Anything that leaks the GOG session (refresh or access tokens, the
  sign-in code), or lets another program or website obtain it.
- Files from a downloaded installer, an archive or a GOG install script
  ending up outside the game's folder, or with unsafe permissions.
- Goggles starting a program it shouldn't, or passing it attacker-controlled
  arguments.
- Network traffic that isn't HTTPS to GOG, or that skips certificate checks.
- The sign-in window loading anything other than GOG's sign-in pages.
- Goggles installing an update of itself that isn't signed with the project's
  keys, or an older version than the one that's running.

How Goggles is built to resist these is described under "Security model"
in the [README](README.md).

## Out of scope

Games themselves, Wine/Proton, DevilutionX, innoextract and umu-launcher
are separate projects: report problems in them upstream. Goggles only
starts them.
