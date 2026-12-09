[![ci](https://github.com/etokiyra/rei/actions/workflows/ci.yml/badge.svg)](https://github.com/etokiyra/rei/actions/workflows/ci.yml)

# rei

A package manager for Arch-based distributions, written in Rust.

`rei` is **not a wrapper around the `pacman` binary**. It talks to `libalpm`
directly for repository databases, dependency resolution and transactions, and
adds its own parallel downloader, AUR client, safety review and terminal UI.

> **Status: 0.1.0, experimental.** It shares the normal libalpm database with
> pacman, but it is not battle-tested. Use it in a VM first. Do not run it on a
> system you cannot reinstall.

## Features

- **Real libalpm transactions** for install, remove, upgrade and download-only.
- **Parallel package prefetch** into the pacman cache with SHA-256 checks,
  before libalpm commits. Progress bars, resumable cache hits, mirror fallback.
- **Transaction summary** before commit: installs, upgrades, reinstalls,
  removals and total download size.
- **Fast queries** against the existing sync databases: search, info, files,
  owns, orphans, list.
- **AUR support**: search, info, build and install.
- **Recursive AUR dependencies**: repository dependencies and AUR dependencies
  are resolved, reviewed and built in dependency order. AUR dependencies are
  not silently skipped.
- **AUR safety review**: static PKGBUILD analysis, maintainer/vote/out-of-date
  metadata, high-risk confirmation, optional bubblewrap build sandbox. Every
  AUR dependency in a plan is reviewed too.
- **No root AUR builds**: `makepkg` runs as your user; `sudo` is used only for
  the final libalpm installs.
- **Self-elevation**: run `rei -su` as a normal user and rei re-runs itself
  through `sudo` when the command really needs root.
- **ASCII UI**: neutral colours, plain `+---+` tables and `=>-` progress bars,
  so it looks right in a TTY, over SSH and in logs.
- **JSON output** for search/info/list, shell completions, `NO_COLOR`.
- **Pacman-compatible configuration**: reads `/etc/pacman.conf`, mirrorlists,
  `SigLevel`, `CacheDir`, `IgnorePkg`, `NoUpgrade`, `NoExtract` and repo order.

## Install

Requirements:

- Arch-based system (Arch, Artix, …) with `pacman` installed, which provides
  `libalpm` and `/usr/include/alpm.h`;
- Rust 1.85 or newer;
- `git` and `base-devel` for AUR builds;
- `bubblewrap` for the optional AUR sandbox (`bwrap`).

```sh
cargo build --release
sudo install -Dm755 target/release/rei /usr/local/bin/rei
```

Or:

```sh
cargo install --path . --locked
```

## Commands

```text
rei search <term...>          search repositories
rei info <package>            package details
rei list                      installed packages
rei install <pkg|file...>     install packages or local package files
rei install --download-only   only fetch packages into the cache
rei remove <pkg...>           remove packages and unneeded dependencies
rei sync                      force-refresh every repository database
rei upgrade                   upgrade from the databases already on disk
rei update                    force-refresh, then upgrade
rei files <package>           files installed by a package
rei owns <path>               which package owns a path
rei orphans                   orphaned dependencies
rei autoremove                remove orphaned dependencies
rei clean                     remove cached package files
rei doctor                    package-manager health checks
rei completions <shell>       bash/zsh/fish completions
```

AUR:

```text
rei aur search <term...>
rei aur info <package>
rei aur build <package>
rei aur install <package>
```

### Shortcuts

Every shortcut is lowercase, and one letter has exactly one meaning here:

```text
-i  install          -r  remove           -s  sync
-u  upgrade          -su update           -f  search
-q  info             -l  list             -p  files
-w  owns             -o  orphans          -or autoremove
-c  clean            -d  doctor

-ai aur install      -ab aur build
-af aur search       -aq aur info
```

`-su` reads as "sync + upgrade" and is the same as `rei update`. `-u` alone
never touches the databases; it only upgrades from what is already on disk.
`-f` is "find", `-p` is "paths", and `-q` is "query", because `s` and `i` are
already taken by sync and install.

Global flags:

```text
-y, --yes         answer yes to transaction and safety prompts
-n, --no-color    disable colour
-v, --version     print the version
--json            machine-readable output (search/info/list/aur search/info)
--asdeps          install packages as dependencies (used by AUR plans)
--no-sandbox      build AUR packages without bubblewrap
--skip-deps       continue when AUR build dependencies are missing
```

`rei sync` and the sync half of `rei update` always force a full refresh of
every configured repository every time; they do not trust conditional HTTP
metadata. `rei upgrade` (`-u`) never refreshes anything.

Privileged commands (`install`, `remove`, `sync`, `upgrade`, `update`,
`autoremove`, `clean`) self-elevate through `sudo` when run from an interactive
terminal. Set `REI_NO_ELEVATE=1` to disable that and use plain `sudo` yourself.

## Examples

```sh
rei -f firefox
rei -q firefox
rei -i firefox          # asks for sudo only if it needs it
rei -su                 # force-refresh + upgrade
rei -u                  # upgrade from the already-synced databases
rei -o
rei -or

rei -af yay
rei -aq yay
rei -ab yay
rei -ai yay             # resolves and builds AUR dependencies too
```

## AUR safety model

Every `rei aur build` / `rei aur install` runs these checks before building:

- **PKGBUILD rules**: downloads piped into a shell, `eval`, `sudo`, `rm -rf /`,
  `dd`, `mkfs`, `pacman -S/U/R`, base64-to-shell, `chown root`, `chmod 777`,
  netcat, ssh/scp, network/git access inside the build, `systemctl`.
- **Sources**: no checksum array, or `SKIP` checksums, or plain HTTP sources.
- **Metadata**: orphaned package, flagged out of date, low votes/popularity,
  package submitted less than 30 days ago.
- **Diff**: if the AUR checkout already exists, changes to the PKGBUILD are
  shown before rebuilding.

The report is colour-coded. Medium risk asks for confirmation; high risk asks
you to type the package name. `--yes` bypasses the review for scripts, but the
report is still printed.

`rei aur install` first prints the whole plan: repository dependencies, then
AUR packages in build order. Every AUR entry is cloned and reviewed before any
privileged action, so aborting on a suspicious dependency changes nothing. It
installs the repository dependencies in one libalpm transaction, builds each
AUR dependency as your user, installs it with a small `sudo` handoff, and only
then builds the package you asked for. Dependency packages are marked
`--asdeps`, so the target stays the only explicit package.

The build itself runs as your user. With `bwrap` available and sandboxing on,
`makepkg` runs in a bubblewrap sandbox with a read-only root, a writable build
directory and network access for sources. If the sandbox cannot run, rei falls
back to a normal user build and says so.

This is a **heuristic safety layer**, not a proof. AUR packages are
community code. Read the PKGBUILD before installing anything you do not trust.

## Configuration

`rei` reads `/etc/pacman.conf` for repositories, mirrors, signature levels and
cache paths. Optional rei settings live in `/etc/rei/rei.conf` or
`~/.config/rei/rei.conf`:

```toml
[downloads]
# concurrent prefetch downloads
parallel = 8

[aur]
dir = "~/.cache/rei/aur"
sandbox = true

[ui]
color = "auto"  # auto, always, never
```

## How it works

```text
src/config.rs    pacman.conf/mirrorlist parser, rei.conf
src/alpm.rs      libalpm handle, queries, transactions, event/question UI
src/download.rs  parallel prefetch with SHA-256 and progress bars
src/aur.rs       AUR RPC, dependency planning, git checkout, srcinfo, makepkg, install handoff
src/safety.rs    PKGBUILD rules and AUR metadata scoring
src/ui.rs        colours, tables, prompts, size/time formatting
```

Transactions use libalpm's own resolver. `rei` resolves the targets, lets
libalpm prepare the transaction, prefetches the resulting package set in
parallel, then commits. Removal/upgrade follow the same model.

The package database is libalpm's normal database
(`/var/lib/pacman`, `/var/cache/pacman/pkg`), so `rei` and pacman can be used
on the same system.

## Performance

`rei` is designed for a fast path: no shelling out to pacman, a compact Rust
front-end, and a parallel prefetcher that fills the package cache before the
transaction. That is not a blanket "faster than pacman" claim: pacman also has
parallel downloads, and benchmark results depend on mirrors, cache state and
the transaction. Measure it on your machine rather than trusting a slogan.

## Roadmap

- Parallel repository database sync.
- Package diff / file-list comparison between versions.
- A TUI (`rei` with no subcommand) and richer transaction progress.
- Keyring/trust management UI.
- Integration as the default package manager in Kawori Linux.

## License

GPL-3.0-or-later. `libalpm` and the `alpm` Rust crate are GPL; a package manager
linking `libalpm` must be GPL-compatible.
