mod alpm;
mod aur;
mod config;
mod download;
mod safety;
mod ui;

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Result, bail};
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
    about = "A fast, safe package manager for Arch-based distributions",
    long_about = None,
    arg_required_else_help = true
)]
struct Cli {
    /// Disable coloured output.
    #[arg(long, global = true)]
    no_color: bool,

    /// Answer yes to transaction and AUR safety prompts.
    #[arg(long, global = true)]
    yes: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Search the configured repositories.
    Search {
        query: Vec<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Show package information.
    Info {
        package: String,
        #[arg(long)]
        json: bool,
    },
    /// List installed packages.
    List {
        #[arg(long)]
        json: bool,
    },
    /// Install packages from the repositories or local package files.
    Install {
        packages: Vec<String>,
        /// Only download the required packages into the cache.
        #[arg(long)]
        download_only: bool,
        /// Reinstall packages that are already up to date.
        #[arg(long)]
        reinstall: bool,
    },
    /// Remove installed packages.
    Remove { packages: Vec<String> },
    /// Refresh the repository databases.
    Sync,
    /// Refresh the databases and upgrade the system.
    Update {
        #[arg(long)]
        download_only: bool,
    },
    /// List the files installed by a package.
    Files { package: String },
    /// Show which package owns a file.
    Owns { path: String },
    /// List packages installed as dependencies that nothing needs.
    Orphans,
    /// Remove orphaned packages.
    Autoremove,
    /// Remove downloaded package files from the cache.
    Clean {
        #[arg(long)]
        yes: bool,
    },
    /// Run package-manager health checks.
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
    InstallLocal { packages: Vec<PathBuf> },
}

#[derive(Subcommand, Debug)]
enum AurCommand {
    /// Search the AUR.
    Search {
        query: Vec<String>,
        #[arg(long, default_value_t = 30)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Show AUR package information.
    Info {
        package: String,
        #[arg(long)]
        json: bool,
    },
    /// Clone, review and build an AUR package.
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
    let cli = Cli::parse();
    ui::init(cli.no_color);
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            ui::error(&format!("{err:#}"));
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    if let Command::Completions { shell } = &cli.command {
        let mut cmd = Cli::command();
        clap_complete::generate(shell.clone(), &mut cmd, "rei", &mut std::io::stdout());
        return Ok(());
    }

    let config = Config::load()?;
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
            println!("  {:<12} {}", ui::dim("name:"), info.name);
            println!("  {:<12} {}", ui::dim("version:"), info.version);
            println!("  {:<12} {}", ui::dim("repo:"), info.repo);
            println!("  {:<12} {}", ui::dim("description:"), info.description);
            if !info.url.is_empty() {
                println!("  {:<12} {}", ui::dim("url:"), info.url);
            }
            println!("  {:<12} {}", ui::dim("arch:"), info.arch);
            println!(
                "  {:<12} {}",
                ui::dim("download:"),
                ui::human_size(info.size)
            );
            println!(
                "  {:<12} {}",
                ui::dim("installed:"),
                ui::human_size(info.isize)
            );
            println!("  {:<12} {}", ui::dim("packager:"), info.packager);
            println!(
                "  {:<12} {}",
                ui::dim("build date:"),
                ui::human_time(info.build_date)
            );
            if let Some(date) = info.install_date {
                println!(
                    "  {:<12} {}",
                    ui::dim("install date:"),
                    ui::human_time(date)
                );
            }
            println!("  {:<12} {}", ui::dim("reason:"), info.reason);
            println!(
                "  {:<12} {}",
                ui::dim("installed:"),
                if info.installed { "yes" } else { "no" }
            );
            if info.installed {
                println!("  {:<12} {}", ui::dim("files:"), info.file_count);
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
                        "  {:<12} {}",
                        ui::dim(&format!("{label}:")),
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
        } => {
            ui::require_root("install")?;
            let mut rei = alpm::Rei::open(config)?;
            let opts = TxOptions {
                assume_yes,
                download_only,
                needed: !reinstall,
                prefetch: true,
            };
            rei.install(&packages, &opts)?;
        }
        Command::Remove { packages } => {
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
                "  {:<16} {}",
                ui::dim("db path:"),
                rei.config.db_path.display()
            );
            println!(
                "  {:<16} {}",
                ui::dim("cache:"),
                ui::human_size(rei.cache_size() as i64)
            );
            println!("  {:<16} {}", ui::dim("orphans:"), rei.orphans().len());
            println!(
                "  {:<16} {}",
                ui::dim("keyring:"),
                if rei.config.gpg_dir.is_dir() {
                    ui::green("present")
                } else {
                    ui::red("missing")
                }
            );
            if !rei.config.gpg_dir.is_dir() {
                ui::warn("run pacman-key --init / --populate to create the keyring");
            }
        }
        Command::Aur { command } => return run_aur(command, config, assume_yes),
        Command::InstallLocal { packages } => {
            ui::require_root("_install-local")?;
            let mut rei = alpm::Rei::open(config)?;
            let opts = TxOptions {
                assume_yes,
                needed: true,
                prefetch: false,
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
            let rei = alpm::Rei::open(config.clone())?;
            let opts = AurOptions {
                yes: assume_yes,
                sandbox: resolve_sandbox(sandbox, no_sandbox, config.aur_sandbox),
                skip_deps,
            };
            aur.install(&rei, &config, &package, &opts)?;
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
    println!("  {:<16} {}", ui::dim("name:"), pkg.name);
    println!("  {:<16} {}", ui::dim("version:"), pkg.version);
    println!(
        "  {:<16} {}",
        ui::dim("description:"),
        pkg.description.as_deref().unwrap_or("")
    );
    println!(
        "  {:<16} {}",
        ui::dim("maintainer:"),
        pkg.maintainer.as_deref().unwrap_or("orphan")
    );
    println!("  {:<16} {}", ui::dim("votes:"), pkg.num_votes);
    println!("  {:<16} {:.2}", ui::dim("popularity:"), pkg.popularity);
    println!(
        "  {:<16} {}",
        ui::dim("out of date:"),
        pkg.out_of_date.map(|_| "yes").unwrap_or("no")
    );
    println!(
        "  {:<16} {}",
        ui::dim("first submitted:"),
        ui::human_time(pkg.first_submitted)
    );
    println!(
        "  {:<16} {}",
        ui::dim("last modified:"),
        ui::human_time(pkg.last_modified)
    );
    if let Some(url) = &pkg.url {
        println!("  {:<16} {}", ui::dim("url:"), url);
    }
    if let Some(base) = &pkg.package_base {
        if base != &pkg.name {
            println!("  {:<16} {}", ui::dim("package base:"), base);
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
                "  {:<16} {}",
                ui::dim(&format!("{label}:")),
                values.join(" ")
            );
        }
    }
}
