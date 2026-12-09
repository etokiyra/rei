# Changelog

## 0.1.0

- Initial standalone `rei` package manager for Arch-based distributions.
- libalpm-backed search, info, list, files, owns, orphans, install, remove,
  sync, update, autoremove and clean.
- Parallel package prefetch with SHA-256 verification and progress bars.
- AUR search, info, build and install.
- AUR safety review: PKGBUILD rules, metadata checks, high-risk confirmation
  and an optional bubblewrap build sandbox.
- JSON output, shell completions, `NO_COLOR` support.
- Reads `/etc/pacman.conf` and mirrorlists directly; no `pacman` binary calls.
