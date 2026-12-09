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
- **Fast queries** against the existing sync databases: search, info, files,
  owns, orphans, list.
- **AUR support**: search, info, build and install.
- **AUR safety review**: static PKGBUILD analysis, maintainer/vote/out-of-date
  metadata, high-risk confirmation, optional bubblewrap build sandbox.
- **No root AUR builds**: `makepkg` runs as your user; `sudo` is used only for
  the final libalpm install.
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
rei sync                      refresh repository databases
rei update                    sync + system upgrade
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

Useful flags:

```text
--yes             answer yes to transaction and safety prompts
--no-color        disable colour
--json            machine-readable output (search/info/list/aur search/info)
--no-sandbox      build AUR packages without bubblewrap
--skip-deps       continue when AUR build dependencies are missing
```

## Examples

```sh
rei search firefox
rei info firefox
sudo rei install firefox
sudo rei update
rei orphans
sudo rei autoremove

rei aur search yay
rei aur info yay
rei aur build yay
rei aur install yay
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
src/aur.rs       AUR RPC, git checkout, srcinfo, makepkg, install handoff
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
- Recursive AUR dependency builds.
- Package diff / file-list comparison between versions.
- A TUI (`rei` with no subcommand) and richer transaction progress.
- Keyring/trust management UI.
- Integration as the default package manager in Kawori Linux.

## License

GPL-3.0-or-later. `libalpm` and the `alpm` Rust crate are GPL; a package manager
linking `libalpm` must be GPL-compatible.
