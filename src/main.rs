mod alpm;
mod aur;
mod config;
mod download;
mod safety;
mod ui;

use std::io::IsTerminal;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command as ProcessCommand, ExitCode};

use anyhow::{Context, Result, bail};
use clap::{CommandFactory, Parser, Subcommand};
use clap_complete::Shell;
use serde_json::json;

use crate::alpm::TxOptions;
use crate::aur::{Aur, AurOptions};
use crate::config::Config;

#[derive(Parser, Debug)]
#[command(
    name = "rei",
    version,
    propagate_version = true,
    disable_version_flag = true,
    about = "A fast, safe package manager for Arch-based distributions",
    long_about = None,
    arg_required_else_help = true,
    after_help = "Shortcuts (one letter means one thing):\n  -i install    -r remove    -s sync      -u upgrade    -su update\n  -f search     -q info      -l list      -p files      -w owns\n  -o orphans    -or autoremove    -c clean    -d doctor\n  -af aur search    -aq aur info    -ai aur install    -ab aur build\n\nGlobal: -y/--yes, -n/--no-color, -v/--version"
)]
struct Cli {
    /// Print version.
    #[arg(
        short = 'v',
        long = "version",
        action = clap::ArgAction::Version,
        required = false,
        global = true
    )]
    _version: Option<bool>,

    /// Disable coloured output.
    #[arg(long, short = 'n', global = true)]
    no_color: bool,

    /// Answer yes to transaction and AUR safety prompts.
    #[arg(long, short = 'y', global = true)]
    yes: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Search the configured repositories.
    #[command(alias = "find", alias = "f")]
    Search {
        query: Vec<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Show package information.
    #[command(alias = "show", alias = "query", alias = "q")]
    Info {
        package: String,
        #[arg(long)]
        json: bool,
    },
    /// List installed packages.
    #[command(alias = "ls", alias = "l")]
    List {
        #[arg(long)]
        json: bool,
    },
    /// Install packages from the repositories or local package files.
    #[command(alias = "add", alias = "i")]
    Install {
        packages: Vec<String>,
        /// Only download the required packages into the cache.
        #[arg(long)]
        download_only: bool,
        /// Reinstall packages that are already up to date.
        #[arg(long)]
        reinstall: bool,
        /// Mark the installed packages as dependencies instead of explicit.
        #[arg(long = "asdeps", alias = "as-deps")]
        as_deps: bool,
    },
    /// Remove installed packages.
    #[command(alias = "uninstall", alias = "rm", alias = "r")]
    Remove { packages: Vec<String> },
    /// Refresh the repository databases.
    #[command(alias = "s", alias = "refresh")]
    Sync,
    /// Refresh the databases and upgrade the system.
    #[command(alias = "su")]
    Update {
        #[arg(long)]
        download_only: bool,
    },
    /// Upgrade installed packages from the already-synced databases.
    #[command(alias = "u")]
    Upgrade {
        #[arg(long)]
        download_only: bool,
    },
    /// List the files installed by a package.
    #[command(alias = "filelist", alias = "paths", alias = "p")]
    Files { package: String },
    /// Show which package owns a file.
    #[command(alias = "whoowns", alias = "w")]
    Owns { path: String },
    /// List packages installed as dependencies that nothing needs.
    #[command(alias = "orphan", alias = "o")]
    Orphans,
    /// Remove orphaned packages.
    #[command(alias = "autoclean", alias = "or")]
    Autoremove,
    /// Remove downloaded package files from the cache.
    #[command(alias = "c")]
    Clean {
        #[arg(long)]
        yes: bool,
    },
    /// Run package-manager health checks.
    #[command(alias = "check", alias = "d")]
    Doctor,
    /// Work with AUR packages.
    Aur {
        #[command(subcommand)]
        command: AurCommand,
    },
    /// Generate shell completions.
    Completions { shell: Shell },
    /// Internal: install local package files as root.
    #[command(name = "_install-local", hide = true)]
    InstallLocal {
        packages: Vec<PathBuf>,
        #[arg(long = "asdeps", alias = "as-deps")]
        as_deps: bool,
    },
}

#[derive(Subcommand, Debug)]
enum AurCommand {
    /// Search the AUR.
    #[command(alias = "find", alias = "f")]
    Search {
        query: Vec<String>,
        #[arg(long, default_value_t = 30)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Show AUR package information.
    #[command(alias = "query", alias = "q")]
    Info {
        package: String,
        #[arg(long)]
        json: bool,
    },
    /// Clone, review and build an AUR package.
    #[command(alias = "b")]
    Build {
        package: String,
        #[arg(long, conflicts_with = "no_sandbox")]
        sandbox: bool,
        #[arg(long)]
        no_sandbox: bool,
        #[arg(long)]
        skip_deps: bool,
    },
    /// Build and install an AUR package.
    #[command(alias = "i")]
    Install {
        package: String,
        #[arg(long, conflicts_with = "no_sandbox")]
        sandbox: bool,
        #[arg(long)]
        no_sandbox: bool,
        #[arg(long)]
        skip_deps: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse_from(translated_args(std::env::args().collect()));
    ui::init(cli.no_color);

    if needs_root(&cli.command) && !ui::is_root() {
        if let Err(err) = elevate() {
            ui::error(&format!("{err:#}"));
            return ExitCode::FAILURE;
        }
    }

    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            ui::error(&format!("{err:#}"));
            ExitCode::FAILURE
        }
    }
}

/// Translate lowercase pacman-style shortcuts into subcommands. Only exact
/// spellings are accepted, so `-su` means "sync + upgrade" and `-u` means
/// "upgrade from the databases that are already on disk".
fn translated_args(args: Vec<String>) -> Vec<String> {
    if args.len() < 2 {
        return args;
    }
    let mut out = Vec::with_capacity(args.len() + 1);
    out.push(args[0].clone());

    for (index, arg) in args.iter().enumerate().skip(1) {
        if matches!(
            arg.as_str(),
            "-y" | "--yes" | "-n" | "--no-color" | "-h" | "--help" | "-v" | "--version"
        ) {
            out.push(arg.clone());
            continue;
        }
        if let Some(command) = shortcut(arg) {
            out.extend(command.iter().map(|part| (*part).to_string()));
            out.extend(args[index + 1..].iter().cloned());
        } else {
            out.extend(args[index..].iter().cloned());
        }
        return out;
    }
    out
}

fn shortcut(arg: &str) -> Option<&'static [&'static str]> {
    Some(match arg {
        "-i" => &["install"],
        "-r" => &["remove"],
        "-s" => &["sync"],
        "-u" => &["upgrade"],
        "-su" => &["update"],
        "-f" => &["search"],
        "-q" => &["info"],
        "-l" => &["list"],
        "-p" => &["files"],
        "-w" => &["owns"],
        "-o" => &["orphans"],
        "-or" => &["autoremove"],
        "-c" => &["clean"],
        "-d" => &["doctor"],
        "-af" => &["aur", "search"],
        "-aq" => &["aur", "info"],
        "-ai" => &["aur", "install"],
        "-ab" => &["aur", "build"],
        _ => return None,
    })
}

fn needs_root(command: &Command) -> bool {
    match command {
        Command::Install { packages, .. } => !packages.is_empty(),
        Command::Remove { packages } => !packages.is_empty(),
        Command::InstallLocal { packages, .. } => !packages.is_empty(),
        Command::Sync
        | Command::Update { .. }
        | Command::Upgrade { .. }
        | Command::Autoremove
        | Command::Clean { .. } => true,
        _ => false,
    }
}

/// Re-run the current binary through sudo when a privileged command is run as
/// a normal user. This is deliberately conservative: it only happens on a
/// terminal, never inside an already-elevated process, and can be disabled
/// with REI_NO_ELEVATE=1.
fn elevate() -> Result<()> {
    if std::env::var_os("REI_ELEVATED").is_some() {
        bail!("this command needs root; run it with sudo");
    }
    if std::env::var_os("REI_NO_ELEVATE").is_some() {
        bail!("this command needs root; run it with sudo");
    }
    if !std::io::stdin().is_terminal() {
        bail!("this command needs root; run it with sudo");
    }
    let sudo = sudo_binary().context("this command needs root, but sudo is not installed")?;
    let exe = std::env::current_exe().context("finding the rei binary")?;

    let mut command = ProcessCommand::new(sudo);
    command
        .arg("--")
        .arg(exe)
        .args(std::env::args_os().skip(1))
        .env("REI_ELEVATED", "1");

    #[cfg(unix)]
    {
        let err = command.exec();
        Err(err).context("running sudo")
    }
    #[cfg(not(unix))]
    {
        let status = command.status().context("running sudo")?;
        if !status.success() {
            bail!("sudo failed");
        }
        Ok(())
    }
}

fn sudo_binary() -> Option<PathBuf> {
    let fixed = PathBuf::from("/usr/bin/sudo");
    if fixed.is_file() {
        Some(fixed)
    } else {
        which("sudo")
    }
}

fn which(name: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|dir| dir.join(name))
            .find(|path| path.is_file())
    })
}

fn run(cli: Cli) -> Result<()> {
    if let Command::Completions { shell } = &cli.command {
        let mut cmd = Cli::command();
        clap_complete::generate(*shell, &mut cmd, "rei", &mut std::io::stdout());
        return Ok(());
    }

    let config = Config::load()?;
    ui::apply_mode(config.color, cli.no_color);
    let assume_yes = cli.yes;

    match cli.command {
        Command::Search { query, limit, json } => {
            if query.is_empty() {
                bail!("give at least one search term");
            }
            let rei = alpm::Rei::open(config)?;
            let rows = rei.search(&query, limit);
            if json {
                let out: Vec<_> = rows
                    .iter()
                    .map(|r| {
                        json!({
                            "name": r.name,
                            "version": r.version,
                            "repo": r.repo,
                            "description": r.description,
                            "installed": r.installed,
                        })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&out)?);
                return Ok(());
            }
            if rows.is_empty() {
                ui::warn("no packages matched");
                return Ok(());
            }
            let mut table = ui::new_table(&["Name", "Version", "Repo", "I", "Description"]);
            for row in rows {
                table.add_row(vec![
                    row.name,
                    row.version,
                    row.repo,
                    if row.installed {
                        "yes".into()
                    } else {
                        String::new()
                    },
                    row.description,
                ]);
            }
            println!();
            ui::print_table(&table);
        }
        Command::Info { package, json } => {
            let rei = alpm::Rei::open(config)?;
            let info = rei.info(&package)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "name": info.name,
                        "version": info.version,
                        "repo": info.repo,
                        "description": info.description,
                        "url": info.url,
                        "arch": info.arch,
                        "licenses": info.licenses,
                        "groups": info.groups,
                        "depends": info.depends,
                        "optdepends": info.optdepends,
                        "provides": info.provides,
                        "conflicts": info.conflicts,
                        "replaces": info.replaces,
                        "size": info.size,
                        "installed_size": info.isize,
                        "packager": info.packager,
                        "build_date": info.build_date,
                        "install_date": info.install_date,
                        "reason": info.reason,
                        "installed": info.installed,
                        "files": info.file_count,
                    }))?
                );
                return Ok(());
            }
            ui::section("package");
            println!("  {} {}", ui::label("name:", 12), info.name);
            println!("  {} {}", ui::label("version:", 12), info.version);
            println!("  {} {}", ui::label("repo:", 12), info.repo);
            println!("  {} {}", ui::label("description:", 12), info.description);
            if !info.url.is_empty() {
                println!("  {} {}", ui::label("url:", 12), info.url);
            }
            println!("  {} {}", ui::label("arch:", 12), info.arch);
            println!(
                "  {} {}",
                ui::label("download:", 12),
                ui::human_size(info.size)
            );
            println!(
                "  {} {}",
                ui::label("installed:", 12),
                ui::human_size(info.isize)
            );
            println!("  {} {}", ui::label("packager:", 12), info.packager);
            println!(
                "  {} {}",
                ui::label("build date:", 12),
                ui::human_time(info.build_date)
            );
            if let Some(date) = info.install_date {
                println!(
                    "  {} {}",
                    ui::label("install date:", 12),
                    ui::human_time(date)
                );
            }
            println!("  {} {}", ui::label("reason:", 12), info.reason);
            println!(
                "  {} {}",
                ui::label("installed:", 12),
                if info.installed { "yes" } else { "no" }
            );
            if info.installed {
                println!("  {} {}", ui::label("files:", 12), info.file_count);
            }
            for (label, values) in [
                ("licenses", &info.licenses),
                ("groups", &info.groups),
                ("depends", &info.depends),
                ("optdepends", &info.optdepends),
                ("provides", &info.provides),
                ("conflicts", &info.conflicts),
                ("replaces", &info.replaces),
            ] {
                if !values.is_empty() {
                    println!(
                        "  {} {}",
                        ui::label(&format!("{label}:"), 12),
                        values.join(" ")
                    );
                }
            }
        }
        Command::List { json } => {
            let rei = alpm::Rei::open(config)?;
            let rows = rei.list_installed();
            if json {
                let out: Vec<_> = rows
                    .iter()
                    .map(|r| {
                        json!({
                            "name": r.name,
                            "version": r.version,
                            "size": r.size,
                            "install_date": r.install_date,
                            "reason": r.reason,
                        })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&out)?);
                return Ok(());
            }
            let mut table = ui::new_table(&["Name", "Version", "Size", "Installed", "Reason"]);
            for row in rows {
                table.add_row(vec![
                    row.name,
                    row.version,
                    ui::human_size(row.size),
                    row.install_date
                        .map(ui::human_time)
                        .unwrap_or_else(|| "-".into()),
                    row.reason.to_string(),
                ]);
            }
            println!();
            ui::print_table(&table);
        }
        Command::Install {
            packages,
            download_only,
            reinstall,
            as_deps,
        } => {
            if packages.is_empty() {
                bail!("no packages given");
            }
            ui::require_root("install")?;
            let mut rei = alpm::Rei::open(config)?;
            let opts = TxOptions {
                assume_yes,
                download_only,
                needed: !reinstall,
                prefetch: true,
                as_deps,
            };
            rei.install(&packages, &opts)?;
        }
        Command::Remove { packages } => {
            if packages.is_empty() {
                bail!("no packages given");
            }
            ui::require_root("remove")?;
            let mut rei = alpm::Rei::open(config)?;
            let opts = TxOptions {
                assume_yes,
                needed: false,
                prefetch: false,
                ..TxOptions::default()
            };
            rei.remove(&packages, &opts)?;
        }
        Command::Sync => {
            ui::require_root("sync")?;
            let mut rei = alpm::Rei::open(config)?;
            rei.sync()?;
        }
        Command::Update { download_only } => {
            ui::require_root("update")?;
            let mut rei = alpm::Rei::open(config)?;
            rei.sync()?;
            let opts = TxOptions {
                assume_yes,
                download_only,
                prefetch: true,
                ..TxOptions::default()
            };
            rei.sysupgrade(&opts)?;
        }
        Command::Upgrade { download_only } => {
            ui::require_root("upgrade")?;
            let mut rei = alpm::Rei::open(config)?;
            ui::info("using the databases already on disk; run 'rei -s' to refresh them");
            let opts = TxOptions {
                assume_yes,
                download_only,
                prefetch: true,
                ..TxOptions::default()
            };
            rei.sysupgrade(&opts)?;
        }
        Command::Files { package } => {
            let rei = alpm::Rei::open(config)?;
            for file in rei.files(&package)? {
                println!("/{file}");
            }
        }
        Command::Owns { path } => {
            let rei = alpm::Rei::open(config)?;
            match rei.owns(&path)? {
                Some(pkg) => println!("{pkg}"),
                None => ui::warn("no package owns that path"),
            }
        }
        Command::Orphans => {
            let rei = alpm::Rei::open(config)?;
            let orphans = rei.orphans();
            if orphans.is_empty() {
                ui::ok("no orphaned packages");
            } else {
                for pkg in orphans {
                    println!("{pkg}");
                }
            }
        }
        Command::Autoremove => {
            ui::require_root("autoremove")?;
            let mut rei = alpm::Rei::open(config)?;
            let orphans = rei.orphans();
            if orphans.is_empty() {
                ui::ok("no orphaned packages");
                return Ok(());
            }
            ui::section("orphaned packages");
            for pkg in &orphans {
                println!("  {pkg}");
            }
            let opts = TxOptions {
                assume_yes,
                needed: false,
                prefetch: false,
                ..TxOptions::default()
            };
            rei.remove(&orphans, &opts)?;
        }
        Command::Clean { yes } => {
            ui::require_root("clean")?;
            let rei = alpm::Rei::open(config)?;
            if !assume_yes && !yes && !ui::confirm("Remove all cached package files?", false) {
                bail!("aborted");
            }
            let freed = rei.clean()?;
            ui::ok(&format!("freed {}", ui::human_size(freed as i64)));
        }
        Command::Doctor => {
            let rei = alpm::Rei::open(config)?;
            ui::header();
            ui::section("repositories");
            for (name, packages, mirrors) in rei.repos() {
                println!(
                    "  {:<12} {:>6} packages  {} mirrors",
                    name, packages, mirrors
                );
            }
            ui::section("system");
            println!(
                "  {} {}",
                ui::label("db path:", 16),
                rei.config.db_path.display()
            );
            println!(
                "  {} {}",
                ui::label("cache:", 16),
                ui::human_size(rei.cache_size() as i64)
            );
            println!("  {} {}", ui::label("orphans:", 16), rei.orphans().len());
            println!(
                "  {} {}",
                ui::label("keyring:", 16),
                if rei.config.gpg_dir.is_dir() {
                    ui::green("present")
                } else {
                    ui::red("missing")
                }
            );
            if !rei.config.gpg_dir.is_dir() {
                ui::warn("run pacman-key --init / --populate to create the keyring");
            }
            let lock = rei.config.db_path.join("db.lck");
            println!(
                "  {} {}",
                ui::label("database lock:", 16),
                if lock.exists() {
                    ui::yellow("present")
                } else {
                    ui::green("clear")
                }
            );
            if lock.exists() {
                ui::warn(&format!(
                    "{} exists; if no pacman/rei is running, remove it with: sudo rm {}",
                    lock.display(),
                    lock.display()
                ));
            }
        }
        Command::Aur { command } => return run_aur(command, config, assume_yes),
        Command::InstallLocal { packages, as_deps } => {
            if packages.is_empty() {
                bail!("no package files given");
            }
            ui::require_root("_install-local")?;
            let mut rei = alpm::Rei::open(config)?;
            let opts = TxOptions {
                assume_yes,
                needed: true,
                prefetch: false,
                as_deps,
                ..TxOptions::default()
            };
            rei.install_local(&packages, &opts)?;
        }
        Command::Completions { .. } => unreachable!(),
    }
    Ok(())
}

fn run_aur(command: AurCommand, config: Config, assume_yes: bool) -> Result<()> {
    let aur = Aur::new()?;
    match command {
        AurCommand::Search { query, limit, json } => {
            if query.is_empty() {
                bail!("give at least one search term");
            }
            let term = query.join(" ");
            let results = aur.search(&term, limit)?;
            if json {
                let out: Vec<_> = results
                    .iter()
                    .map(|p| {
                        json!({
                            "name": p.name,
                            "version": p.version,
                            "description": p.description,
                            "maintainer": p.maintainer,
                            "votes": p.num_votes,
                            "popularity": p.popularity,
                            "out_of_date": p.out_of_date,
                        })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&out)?);
                return Ok(());
            }
            if results.is_empty() {
                ui::warn("no AUR packages matched");
                return Ok(());
            }
            let mut table =
                ui::new_table(&["Name", "Version", "Votes", "Popularity", "Description"]);
            for pkg in results {
                table.add_row(vec![
                    pkg.name,
                    pkg.version,
                    pkg.num_votes.to_string(),
                    format!("{:.2}", pkg.popularity),
                    pkg.description.unwrap_or_default(),
                ]);
            }
            println!();
            ui::print_table(&table);
        }
        AurCommand::Info { package, json } => {
            let pkg = aur.info(&package)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "name": pkg.name,
                        "version": pkg.version,
                        "description": pkg.description,
                        "maintainer": pkg.maintainer,
                        "votes": pkg.num_votes,
                        "popularity": pkg.popularity,
                        "out_of_date": pkg.out_of_date,
                        "first_submitted": pkg.first_submitted,
                        "last_modified": pkg.last_modified,
                        "url": pkg.url,
                        "depends": pkg.depends,
                        "make_depends": pkg.make_depends,
                        "check_depends": pkg.check_depends,
                        "opt_depends": pkg.opt_depends,
                    }))?
                );
                return Ok(());
            }
            print_aur_info(&pkg);
        }
        AurCommand::Build {
            package,
            sandbox,
            no_sandbox,
            skip_deps,
        } => {
            let rei = alpm::Rei::open(config.clone())?;
            let opts = AurOptions {
                yes: assume_yes,
                sandbox: resolve_sandbox(sandbox, no_sandbox, config.aur_sandbox),
                skip_deps,
            };
            let packages = aur.build(&rei, &config, &package, &opts)?;
            for pkg in packages {
                println!("{}", pkg.display());
            }
        }
        AurCommand::Install {
            package,
            sandbox,
            no_sandbox,
            skip_deps,
        } => {
            let opts = AurOptions {
                yes: assume_yes,
                sandbox: resolve_sandbox(sandbox, no_sandbox, config.aur_sandbox),
                skip_deps,
            };
            aur.install(&config, &package, &opts)?;
        }
    }
    Ok(())
}

fn resolve_sandbox(force: bool, disable: bool, default: bool) -> bool {
    if disable {
        false
    } else if force {
        true
    } else {
        default
    }
}

fn print_aur_info(pkg: &aur::AurPackage) {
    ui::section("AUR package");
    println!("  {} {}", ui::label("name:", 16), pkg.name);
    println!("  {} {}", ui::label("version:", 16), pkg.version);
    println!(
        "  {} {}",
        ui::label("description:", 16),
        pkg.description.as_deref().unwrap_or("")
    );
    println!(
        "  {} {}",
        ui::label("maintainer:", 16),
        pkg.maintainer.as_deref().unwrap_or("orphan")
    );
    println!("  {} {}", ui::label("votes:", 16), pkg.num_votes);
    println!("  {} {:.2}", ui::label("popularity:", 16), pkg.popularity);
    println!(
        "  {} {}",
        ui::label("out of date:", 16),
        pkg.out_of_date.map(|_| "yes").unwrap_or("no")
    );
    println!(
        "  {} {}",
        ui::label("first submitted:", 16),
        ui::human_time(pkg.first_submitted)
    );
    println!(
        "  {} {}",
        ui::label("last modified:", 16),
        ui::human_time(pkg.last_modified)
    );
    if let Some(url) = &pkg.url {
        println!("  {} {}", ui::label("url:", 16), url);
    }
    if let Some(base) = &pkg.package_base {
        if base != &pkg.name {
            println!("  {} {}", ui::label("package base:", 16), base);
        }
    }
    for (label, values) in [
        ("depends", &pkg.depends),
        ("makedepends", &pkg.make_depends),
        ("checkdepends", &pkg.check_depends),
        ("optdepends", &pkg.opt_depends),
        ("conflicts", &pkg.conflicts),
        ("provides", &pkg.provides),
        ("replaces", &pkg.replaces),
    ] {
        if !values.is_empty() {
            println!(
                "  {} {}",
                ui::label(&format!("{label}:"), 16),
                values.join(" ")
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_shortcut(input: &str) -> Vec<String> {
        translated_args(
            std::iter::once("rei")
                .chain(input.split_whitespace())
                .map(String::from)
                .collect(),
        )
    }

    #[test]
    fn translates_shortcuts_without_overloading_letters() {
        assert_eq!(parse_shortcut("-i firefox"), ["rei", "install", "firefox"]);
        assert_eq!(parse_shortcut("-r firefox"), ["rei", "remove", "firefox"]);
        assert_eq!(parse_shortcut("-s"), ["rei", "sync"]);
        assert_eq!(parse_shortcut("-u"), ["rei", "upgrade"]);
        assert_eq!(parse_shortcut("-su"), ["rei", "update"]);
        assert_eq!(parse_shortcut("-f bash"), ["rei", "search", "bash"]);
        assert_eq!(parse_shortcut("-q bash"), ["rei", "info", "bash"]);
        assert_eq!(parse_shortcut("-l"), ["rei", "list"]);
        assert_eq!(parse_shortcut("-p bash"), ["rei", "files", "bash"]);
        assert_eq!(parse_shortcut("-w /bin/bash"), ["rei", "owns", "/bin/bash"]);
        assert_eq!(parse_shortcut("-o"), ["rei", "orphans"]);
        assert_eq!(parse_shortcut("-or"), ["rei", "autoremove"]);
        assert_eq!(parse_shortcut("-c"), ["rei", "clean"]);
        assert_eq!(parse_shortcut("-d"), ["rei", "doctor"]);
        assert_eq!(parse_shortcut("-ai yay"), ["rei", "aur", "install", "yay"]);
        assert_eq!(parse_shortcut("-ab yay"), ["rei", "aur", "build", "yay"]);
        assert_eq!(parse_shortcut("-af yay"), ["rei", "aur", "search", "yay"]);
        assert_eq!(parse_shortcut("-aq yay"), ["rei", "aur", "info", "yay"]);
    }

    #[test]
    fn leaves_regular_commands_and_global_flags_alone() {
        assert_eq!(parse_shortcut("search bash"), ["rei", "search", "bash"]);
        assert_eq!(parse_shortcut("-y -su"), ["rei", "-y", "update"]);
        assert_eq!(parse_shortcut("--help"), ["rei", "--help"]);
    }
}
