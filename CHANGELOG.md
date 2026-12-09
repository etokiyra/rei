# Changelog

## 0.1.0

- Initial standalone `rei` package manager for Arch-based distributions.
- libalpm-backed search, info, list, files, owns, orphans, install, remove,
  sync, upgrade, update, autoremove and clean.
- Transaction summary with installs, upgrades, reinstalls, removals and total
  download size before commit.
- Forced full repository refresh for sync and update.
- Parallel package prefetch with SHA-256 verification and progress bars.
- AUR search, info, build and install.
- Recursive AUR dependency resolution: repository deps are installed first,
  then AUR deps are reviewed and built in dependency order. Dependencies are
  marked `--asdeps`; only the requested package stays explicit.
- AUR safety review: PKGBUILD rules, metadata checks, high-risk confirmation
  and an optional bubblewrap build sandbox. Every AUR dependency is reviewed.
- Lowercase shortcuts with one meaning per letter: `-i`, `-r`, `-s`, `-u`,
  `-su`, `-f`, `-q`, `-l`, `-p`, `-w`, `-o`, `-or`, `-c`, `-d`, `-ai`, `-ab`,
  `-af`, `-aq`.
- Self-elevation through `sudo` for privileged commands on an interactive
  terminal.
- ASCII-only UI with neutral colours: plain tables and progress bars that work
  in a TTY, over SSH and in logs.
- JSON output, shell completions, `NO_COLOR` support.
- Reads `/etc/pacman.conf` and mirrorlists directly; no `pacman` binary calls.
