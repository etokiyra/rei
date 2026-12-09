use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::blocking::Client;
use serde::Deserialize;
use similar::TextDiff;
use url::Url;

use crate::alpm::Rei;
use crate::config::Config;
use crate::safety;
use crate::ui;

const RPC: &str = "https://aur.archlinux.org/rpc/v5";
const AUR_GIT: &str = "https://aur.archlinux.org";

#[derive(Clone, Debug, Deserialize)]
pub struct AurPackage {
    #[serde(rename = "Name")]
    pub name: String,
    #[serde(rename = "Version")]
    pub version: String,
    #[serde(rename = "Description", default)]
    pub description: Option<String>,
    #[serde(rename = "Maintainer", default)]
    pub maintainer: Option<String>,
    #[serde(rename = "NumVotes", default)]
    pub num_votes: u64,
    #[serde(rename = "Popularity", default)]
    pub popularity: f64,
    #[serde(rename = "OutOfDate", default)]
    pub out_of_date: Option<i64>,
    #[serde(rename = "FirstSubmitted", default)]
    pub first_submitted: i64,
    #[serde(rename = "LastModified", default)]
    pub last_modified: i64,
    #[serde(rename = "URL", default)]
    pub url: Option<String>,
    #[serde(rename = "Depends", default)]
    pub depends: Vec<String>,
    #[serde(rename = "MakeDepends", default)]
    pub make_depends: Vec<String>,
    #[serde(rename = "CheckDepends", default)]
    pub check_depends: Vec<String>,
    #[serde(rename = "OptDepends", default)]
    pub opt_depends: Vec<String>,
    #[serde(rename = "Conflicts", default)]
    pub conflicts: Vec<String>,
    #[serde(rename = "Provides", default)]
    pub provides: Vec<String>,
    #[serde(rename = "Replaces", default)]
    pub replaces: Vec<String>,
    #[serde(rename = "PackageBase", default)]
    pub package_base: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RpcResponse {
    #[serde(default)]
    results: Vec<AurPackage>,
}

#[derive(Clone, Debug, Default)]
pub struct AurOptions {
    pub yes: bool,
    pub sandbox: bool,
    pub skip_deps: bool,
}

/// One AUR git checkout to build. Split packages share a base and are built
/// once; `packages` lists the package names we actually need from that base.
#[derive(Clone, Debug)]
pub struct BuildEntry {
    pub base: String,
    pub packages: Vec<String>,
    pub meta: AurPackage,
}

impl BuildEntry {
    fn from_meta(meta: AurPackage) -> Self {
        let base = meta
            .package_base
            .clone()
            .unwrap_or_else(|| meta.name.clone());
        Self {
            base,
            packages: vec![meta.name.clone()],
            meta,
        }
    }
}

#[derive(Default, Debug)]
pub struct Plan {
    /// Repository packages that must be installed before the AUR builds.
    pub repo_deps: Vec<String>,
    /// AUR builds in dependency order.
    pub aur: Vec<BuildEntry>,
    /// Dependencies that are neither installed, in a repository, nor in the AUR.
    pub missing: Vec<String>,
}

struct PreparedBuild {
    dir: PathBuf,
    srcinfo: SrcInfo,
}

pub struct Aur {
    client: Client,
}

impl Aur {
    pub fn new() -> Result<Self> {
        let client = Client::builder()
            .user_agent(concat!("rei/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(30))
            .build()
            .context("building the AUR HTTP client")?;
        Ok(Self { client })
    }

    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<AurPackage>> {
        if query.trim().is_empty() {
            bail!("empty AUR search");
        }
        let mut url = Url::parse(&format!("{RPC}/search"))?;
        url.path_segments_mut()
            .map_err(|_| anyhow::anyhow!("invalid AUR URL"))?
            .push(query);
        url.query_pairs_mut().append_pair("by", "name-desc");
        let response: RpcResponse = self.client.get(url).send()?.error_for_status()?.json()?;
        let mut results = response.results;
        let needle = query.to_lowercase();
        results.sort_by_key(|pkg| {
            let name = pkg.name.to_lowercase();
            if name == needle {
                0
            } else if name.starts_with(&needle) {
                1
            } else if name.contains(&needle) {
                2
            } else {
                3
            }
        });
        results.truncate(limit);
        Ok(results)
    }

    pub fn info(&self, name: &str) -> Result<AurPackage> {
        let mut url = Url::parse(&format!("{RPC}/info"))?;
        url.query_pairs_mut().append_pair("arg[]", name);
        let response: RpcResponse = self.client.get(url).send()?.error_for_status()?.json()?;
        response
            .results
            .into_iter()
            .next()
            .with_context(|| format!("AUR package not found: {name}"))
    }

    /// Build a dependency plan without downloading anything. Repository
    /// dependencies are kept separate from AUR builds so they can be handed to
    /// a single privileged transaction first.
    pub fn plan(&self, rei: &Rei, name: &str) -> Result<Plan> {
        validate_name(name)?;
        let target = self.info(name)?;
        let mut plan = Plan::default();
        let mut visited = HashMap::<String, usize>::new();
        let mut stack = Vec::new();
        self.visit(rei, target, &mut plan, &mut visited, &mut stack)?;
        plan.repo_deps.sort();
        plan.repo_deps.dedup();
        plan.missing.sort();
        plan.missing.dedup();
        Ok(plan)
    }

    fn visit(
        &self,
        rei: &Rei,
        meta: AurPackage,
        plan: &mut Plan,
        visited: &mut HashMap<String, usize>,
        stack: &mut Vec<String>,
    ) -> Result<()> {
        let base = meta
            .package_base
            .clone()
            .unwrap_or_else(|| meta.name.clone());

        if let Some(&index) = visited.get(&base) {
            let entry = &mut plan.aur[index];
            if !entry.packages.contains(&meta.name) {
                entry.packages.push(meta.name.clone());
            }
            return Ok(());
        }

        if stack.iter().any(|item| item == &base) {
            let mut chain = stack.clone();
            chain.push(base.clone());
            bail!("dependency cycle: {}", chain.join(" -> "));
        }
        stack.push(base.clone());

        for dep in meta
            .depends
            .iter()
            .chain(meta.make_depends.iter())
            .chain(meta.check_depends.iter())
        {
            if dep_installed(rei, dep) {
                continue;
            }
            let name = dep_name(dep);
            if name.is_empty() {
                continue;
            }
            if dep_available_in_repo(rei, dep) {
                plan.repo_deps.push(name);
                continue;
            }
            match self.info(&name) {
                Ok(dep_meta) => self.visit(rei, dep_meta, plan, visited, stack)?,
                Err(_) => plan.missing.push(name),
            }
        }

        stack.pop();
        let index = plan.aur.len();
        plan.aur.push(BuildEntry {
            base: base.clone(),
            packages: vec![meta.name.clone()],
            meta,
        });
        visited.insert(base, index);
        Ok(())
    }

    /// Clone, review and build one AUR package (or package base) without
    /// installing it. Used by `rei aur build`.
    pub fn build(&self, cfg: &Config, name: &str, opts: &AurOptions) -> Result<Vec<PathBuf>> {
        if ui::is_root() {
            bail!("run AUR builds as your user; makepkg refuses root");
        }
        validate_name(name)?;
        let entry = BuildEntry::from_meta(self.info(name)?);
        let prepared = self.review(cfg, &entry, opts)?;
        let rei = Rei::open(cfg.clone())?;
        self.check_deps(&rei, &prepared.srcinfo, opts.skip_deps)?;
        drop(rei);
        self.build_prepared(&prepared, &entry, opts)
    }

    /// Resolve, review, build and install an AUR package together with the
    /// repository and AUR dependencies it needs. The planning handle is
    /// dropped before any privileged child process runs, so `sudo rei install`
    /// can take the libalpm lock cleanly.
    pub fn install(&self, cfg: &Config, name: &str, opts: &AurOptions) -> Result<()> {
        if ui::is_root() {
            bail!(
                "run 'rei aur install' as your user; it builds with makepkg and elevates for the install"
            );
        }
        validate_name(name)?;

        let plan = if opts.skip_deps {
            Plan {
                aur: vec![BuildEntry::from_meta(self.info(name)?)],
                ..Plan::default()
            }
        } else {
            let rei = Rei::open(cfg.clone())?;
            let plan = self.plan(&rei, name)?;
            drop(rei);
            plan
        };

        print_plan(&plan);
        if !plan.missing.is_empty() {
            ui::warn(&format!(
                "could not resolve dependencies: {}",
                plan.missing.join(" ")
            ));
            if !opts.skip_deps {
                bail!("install or remove them first, or use --skip-deps to try anyway");
            }
        }

        // Review every PKGBUILD before touching the system, so the user can
        // abort the whole plan after seeing a suspicious dependency.
        let mut prepared = Vec::with_capacity(plan.aur.len());
        for entry in &plan.aur {
            prepared.push((entry.clone(), self.review(cfg, entry, opts)?));
        }

        if !opts.skip_deps && !plan.repo_deps.is_empty() {
            ui::section("repository dependencies");
            ui::info(&format!("installing {}", plan.repo_deps.join(" ")));
            check_lock(cfg)?;
            run_sudo_install(&plan.repo_deps, opts.yes, true)?;
        }

        let mut current = Rei::open(cfg.clone())?;
        let total = prepared.len();
        for (index, (entry, prepared)) in prepared.into_iter().enumerate() {
            if !opts.skip_deps {
                self.check_deps(&current, &prepared.srcinfo, false)?;
            }
            // Never hold a libalpm handle while makepkg or a sudo child runs.
            drop(current);
            let packages = self.build_prepared(&prepared, &entry, opts)?;
            check_lock(cfg)?;
            install_local(&packages, opts.yes, index + 1 < total)?;
            current = Rei::open(cfg.clone())?;
        }
        Ok(())
    }

    fn review(&self, cfg: &Config, entry: &BuildEntry, opts: &AurOptions) -> Result<PreparedBuild> {
        let dir = cfg.aur_dir.join(&entry.base);
        let old_pkgbuild = read_optional(&dir.join("PKGBUILD"));
        update_clone(&entry.base, &dir)?;
        let pkgbuild = fs::read_to_string(dir.join("PKGBUILD"))
            .with_context(|| format!("reading {}/PKGBUILD", dir.display()))?;
        if let Some(old) = old_pkgbuild {
            if old != pkgbuild {
                print_diff(&old, &pkgbuild);
            }
        }
        let srcinfo = SrcInfo::load(&dir.join(".SRCINFO"), &entry.packages)?;

        print_meta(&entry.meta);
        let report = safety::analyze(&pkgbuild, &entry.meta);
        report.print();
        if !opts.yes {
            safety::print_pkgbuild(&pkgbuild);
            let label = if entry.packages.len() > 1 {
                format!("{} ({})", entry.base, entry.packages.join(", "))
            } else {
                entry.base.clone()
            };
            if report.has_danger() {
                let typed = ui::prompt_secret(&format!(
                    "High risk. Type the package name ({}) to continue: ",
                    entry.base
                ));
                if typed != entry.base {
                    bail!("aborted");
                }
            } else if !ui::confirm(&format!("Build AUR package {label}?"), false) {
                bail!("aborted");
            }
        } else {
            ui::warn("--yes supplied: PKGBUILD review bypassed");
        }
        Ok(PreparedBuild { dir, srcinfo })
    }

    fn build_prepared(
        &self,
        prepared: &PreparedBuild,
        entry: &BuildEntry,
        opts: &AurOptions,
    ) -> Result<Vec<PathBuf>> {
        ui::section("build");
        let pkgs_dir = prepared.dir.join("pkgs");
        let _ = fs::remove_dir_all(&pkgs_dir);
        fs::create_dir_all(&pkgs_dir)?;
        run_makepkg(&prepared.dir, opts.sandbox)?;
        let packages = filter_packages(find_packages(&pkgs_dir)?, &entry.packages);
        if packages.is_empty() {
            bail!(
                "makepkg produced no package matching {}",
                entry.packages.join(", ")
            );
        }
        for pkg in &packages {
            ui::ok(&format!("built {}", pkg.display()));
        }
        Ok(packages)
    }

    fn check_deps(&self, rei: &Rei, srcinfo: &SrcInfo, skip: bool) -> Result<()> {
        let missing = missing_deps(rei, srcinfo);
        if missing.is_empty() {
            return Ok(());
        }

        let mut repo = Vec::new();
        let mut aur = Vec::new();
        let mut unknown = Vec::new();
        for dep in &missing {
            let name = dep_name(dep);
            if dep_available_in_repo(rei, dep) {
                repo.push(name);
            } else if self.info(&name).is_ok() {
                aur.push(name);
            } else {
                unknown.push(dep.clone());
            }
        }
        repo.sort();
        repo.dedup();
        aur.sort();
        aur.dedup();
        unknown.sort();
        unknown.dedup();

        ui::warn(&format!("missing dependencies: {}", missing.join(" ")));
        if !repo.is_empty() {
            ui::info(&format!(
                "repository packages: sudo rei install {}",
                repo.join(" ")
            ));
        }
        if !aur.is_empty() {
            ui::info(&format!(
                "AUR packages: rei aur install {} (builds them recursively)",
                aur.join(" ")
            ));
        }
        if !unknown.is_empty() {
            ui::warn(&format!("not found in the AUR: {}", unknown.join(" ")));
        }
        if skip {
            ui::warn("--skip-deps supplied; continuing");
            Ok(())
        } else {
            bail!("install the missing dependencies first, or use --skip-deps")
        }
    }
}

fn print_plan(plan: &Plan) {
    ui::section("plan");
    if plan.repo_deps.is_empty() && plan.aur.is_empty() {
        println!("  {}", ui::dim("nothing to build"));
        return;
    }
    if !plan.repo_deps.is_empty() {
        println!(
            "  {} {}",
            ui::label("repositories:", 14),
            plan.repo_deps.join(" ")
        );
    }
    if !plan.aur.is_empty() {
        println!("  {} {} build(s)", ui::label("AUR:", 14), plan.aur.len());
        for entry in &plan.aur {
            let detail = if entry.packages.len() > 1 {
                format!(" ({})", entry.packages.join(", "))
            } else {
                String::new()
            };
            println!("    {}{}", entry.base, detail);
        }
    }
}

fn print_meta(meta: &AurPackage) {
    ui::section("AUR package");
    println!("  {} {}", ui::label("name:", 14), meta.name);
    println!("  {} {}", ui::label("version:", 14), meta.version);
    println!(
        "  {} {}",
        ui::label("maintainer:", 14),
        meta.maintainer.as_deref().unwrap_or("orphan")
    );
    println!("  {} {}", ui::label("votes:", 14), meta.num_votes);
    println!("  {} {:.2}", ui::label("popularity:", 14), meta.popularity);
    println!(
        "  {} {}",
        ui::label("out of date:", 14),
        meta.out_of_date.map(|_| "yes").unwrap_or("no")
    );
}

fn validate_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '_' | '+' | '-'))
    {
        bail!("invalid AUR package name: {name}");
    }
    Ok(())
}

/// Turn an ALPM dependency string into a package name:
/// `foo>=1.2`, `foo: description`, `foo=1.0` -> `foo`.
fn dep_name(dep: &str) -> String {
    let dep = dep.split(':').next().unwrap_or(dep).trim();
    let end = dep.find(['<', '>', '=']).unwrap_or(dep.len());
    dep[..end].trim().to_string()
}

fn dep_installed(rei: &Rei, dep: &str) -> bool {
    if rei.alpm.localdb().pkgs().find_satisfier(dep).is_some() {
        return true;
    }
    group_satisfied(rei, &dep_name(dep))
}

fn dep_available_in_repo(rei: &Rei, dep: &str) -> bool {
    rei.alpm.syncdbs().find_satisfier(dep).is_some() || dep_in_group(rei, &dep_name(dep))
}

fn dep_in_group(rei: &Rei, name: &str) -> bool {
    rei.alpm.syncdbs().iter().any(|db| db.group(name).is_ok())
}

fn group_satisfied(rei: &Rei, name: &str) -> bool {
    for db in rei.alpm.syncdbs().iter() {
        let Ok(group) = db.group(name) else {
            continue;
        };
        return group
            .packages()
            .iter()
            .all(|pkg| rei.alpm.localdb().pkg(pkg.name()).is_ok());
    }
    false
}

fn missing_deps(rei: &Rei, srcinfo: &SrcInfo) -> Vec<String> {
    let mut missing: Vec<String> = srcinfo
        .depends
        .iter()
        .chain(srcinfo.make_depends.iter())
        .chain(srcinfo.check_depends.iter())
        .filter(|dep| !dep_installed(rei, dep))
        .cloned()
        .collect();
    missing.sort();
    missing.dedup();
    missing
}

fn update_clone(name: &str, dir: &Path) -> Result<()> {
    if dir.join(".git").is_dir() {
        let status = Command::new("git")
            .args([
                "-C",
                dir.to_string_lossy().as_ref(),
                "fetch",
                "--depth=1",
                "origin",
                "master",
            ])
            .status()
            .context("running git fetch")?;
        if status.success() {
            let reset = Command::new("git")
                .args([
                    "-C",
                    dir.to_string_lossy().as_ref(),
                    "reset",
                    "--hard",
                    "FETCH_HEAD",
                ])
                .status()
                .context("running git reset")?;
            if reset.success() {
                return Ok(());
            }
        }
        let _ = fs::remove_dir_all(dir);
    }
    fs::create_dir_all(dir)?;
    let url = format!("{AUR_GIT}/{name}.git");
    let status = Command::new("git")
        .args(["clone", "--depth=1", "--single-branch", &url])
        .arg(dir)
        .status()
        .context("running git clone")?;
    if !status.success() {
        bail!("could not clone {url}");
    }
    Ok(())
}

fn run_makepkg(dir: &Path, sandbox: bool) -> Result<()> {
    command_exists("makepkg")?;
    let pkgs = dir.join("pkgs");
    let sources = dir.join("sources");
    let build = dir.join("build");
    let logs = dir.join("logs");
    let home = dir.join("home");
    for d in [&pkgs, &sources, &build, &logs, &home] {
        fs::create_dir_all(d)?;
    }

    let args = ["-f", "--noconfirm", "--nodeps"];
    let mut envs: Vec<(&str, String)> = vec![
        ("PKGDEST", pkgs.to_string_lossy().into_owned()),
        ("SRCDEST", sources.to_string_lossy().into_owned()),
        ("BUILDDIR", build.to_string_lossy().into_owned()),
        ("LOGDEST", logs.to_string_lossy().into_owned()),
        ("TMPDIR", "/tmp".to_string()),
    ];

    if sandbox && command_exists("bwrap").is_ok() {
        ui::info("building inside a bubblewrap sandbox");
        let mut command = Command::new("bwrap");
        command
            .arg("--ro-bind")
            .arg("/")
            .arg("/")
            .arg("--dev")
            .arg("/dev")
            .arg("--proc")
            .arg("/proc")
            .arg("--tmpfs")
            .arg("/tmp")
            .arg("--bind")
            .arg(dir)
            .arg(dir)
            .arg("--chdir")
            .arg(dir)
            .arg("--unshare-pid")
            .arg("--unshare-ipc")
            .arg("--unshare-uts")
            .arg("--share-net")
            .arg("--die-with-parent");
        for (key, value) in &envs {
            command.arg("--setenv").arg(key).arg(value);
        }
        command.arg("--setenv").arg("HOME").arg(&home);
        command.arg("makepkg");
        for arg in args {
            command.arg(arg);
        }
        let status = command.status().context("running bwrap/makepkg")?;
        if status.success() {
            return Ok(());
        }
        ui::warn("sandboxed build failed; retrying without bwrap");
    } else if sandbox {
        ui::warn("bwrap is not available; building without a sandbox");
    }

    envs.push(("HOME", dir.join("home").to_string_lossy().into_owned()));
    let mut command = Command::new("makepkg");
    command.current_dir(dir);
    for (key, value) in &envs {
        command.env(*key, value);
    }
    for arg in args {
        command.arg(arg);
    }
    let status = command.status().context("running makepkg")?;
    if !status.success() {
        bail!("makepkg failed for {}", dir.display());
    }
    Ok(())
}

fn find_packages(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut packages: Vec<PathBuf> = fs::read_dir(dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().contains(".pkg.tar."))
                .unwrap_or(false)
                && !path.to_string_lossy().ends_with(".sig")
        })
        .collect();
    packages.sort();
    if packages.is_empty() {
        bail!("makepkg produced no packages in {}", dir.display());
    }
    Ok(packages)
}

/// Keep only the packages we asked for when a PKGBUILD is a split package.
/// If the package metadata cannot be read, keep everything and let libalpm
/// decide.
fn filter_packages(all: Vec<PathBuf>, wanted: &[String]) -> Vec<PathBuf> {
    if wanted.is_empty() {
        return all;
    }
    let mut selected = Vec::new();
    for path in &all {
        match package_name(path) {
            Some(name) if wanted.iter().any(|want| want == &name) => selected.push(path.clone()),
            None => selected.push(path.clone()),
            _ => {}
        }
    }
    if selected.is_empty() { all } else { selected }
}

fn package_name(path: &Path) -> Option<String> {
    let output = Command::new("bsdtar")
        .arg("-xOf")
        .arg(path)
        .arg(".PKGINFO")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    text.lines().find_map(|line| {
        line.strip_prefix("pkgname = ")
            .map(|v| v.trim().to_string())
    })
}

fn run_sudo_install(packages: &[String], yes: bool, as_deps: bool) -> Result<()> {
    prime_sudo()?;
    let exe = std::env::current_exe().context("finding the rei binary")?;
    let mut command = Command::new(sudo_binary());
    command.arg(exe);
    if yes {
        command.arg("--yes");
    }
    command.arg("install");
    if as_deps {
        command.arg("--asdeps");
    }
    command.args(packages);
    let status = command.status().context("running sudo rei install")?;
    if !status.success() {
        bail!("installing repository dependencies failed");
    }
    Ok(())
}

fn install_local(packages: &[PathBuf], yes: bool, as_deps: bool) -> Result<()> {
    prime_sudo()?;
    let exe = std::env::current_exe().context("finding the rei binary")?;
    let mut command = Command::new(sudo_binary());
    command.arg(exe);
    if yes {
        command.arg("--yes");
    }
    command.arg("_install-local");
    if as_deps {
        command.arg("--asdeps");
    }
    command.args(packages);
    let status = command
        .status()
        .context("running sudo rei _install-local")?;
    if !status.success() {
        bail!(
            "installation failed; run: sudo rei _install-local {}",
            packages
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(" ")
        );
    }
    Ok(())
}

fn check_lock(cfg: &Config) -> Result<()> {
    let lock = cfg.db_path.join("db.lck");
    if lock.exists() {
        bail!(
            "{} exists; another pacman/rei may be running. If not, remove it with: sudo rm {}",
            lock.display(),
            lock.display()
        );
    }
    Ok(())
}

fn sudo_binary() -> PathBuf {
    let fixed = PathBuf::from("/usr/bin/sudo");
    if fixed.is_file() {
        fixed
    } else {
        PathBuf::from("sudo")
    }
}

fn prime_sudo() -> Result<()> {
    let status = Command::new(sudo_binary())
        .arg("-v")
        .status()
        .context("running sudo")?;
    if !status.success() {
        bail!("sudo authentication failed");
    }
    Ok(())
}

fn read_optional(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok()
}

fn print_diff(old: &str, new: &str) {
    ui::section("PKGBUILD changed");
    let diff = TextDiff::from_lines(old, new);
    for change in diff.iter_all_changes() {
        let sign = match change.tag() {
            similar::ChangeTag::Delete => ui::red("-"),
            similar::ChangeTag::Insert => ui::green("+"),
            similar::ChangeTag::Equal => ui::dim(" "),
        };
        print!("{sign}{change}");
    }
    ui::warn("review the new PKGBUILD carefully");
}

fn command_exists(name: &str) -> Result<()> {
    if std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).any(|dir| dir.join(name).is_file()))
        .unwrap_or(false)
    {
        Ok(())
    } else {
        bail!("{name} is not installed")
    }
}

#[derive(Debug, Default)]
struct SrcInfo {
    depends: Vec<String>,
    make_depends: Vec<String>,
    check_depends: Vec<String>,
}

impl SrcInfo {
    /// Read the dependencies that apply to the requested packages. `.SRCINFO`
    /// can describe several split packages; dependencies of a sibling package
    /// we are not installing must not block the build.
    fn load(path: &Path, wanted: &[String]) -> Result<Self> {
        let text =
            fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let mut info = Self::default();
        let mut in_pkgbase = true;
        let mut current_pkg: Option<String> = None;

        for line in text.lines() {
            let line = line.trim();
            if line.starts_with("pkgbase = ") {
                in_pkgbase = true;
                current_pkg = None;
                continue;
            }
            if let Some(rest) = line.strip_prefix("pkgname = ") {
                in_pkgbase = false;
                current_pkg = Some(rest.trim().to_string());
                continue;
            }
            let Some((key, value)) = line.split_once(" = ") else {
                continue;
            };
            let applies = in_pkgbase
                || current_pkg
                    .as_ref()
                    .map(|pkg| wanted.iter().any(|want| want == pkg))
                    .unwrap_or(false);
            if !applies {
                continue;
            }
            let value = value.trim().to_string();
            match key {
                "depends" => info.depends.push(value),
                "makedepends" => info.make_depends.push(value),
                "checkdepends" => info.check_depends.push(value),
                _ => {}
            }
        }
        Ok(info)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsafe_names() {
        assert!(validate_name("../etc").is_err());
        assert!(validate_name("foo/bar").is_err());
        assert!(validate_name("foo").is_ok());
        assert!(validate_name("foo-git").is_ok());
    }

    #[test]
    fn strips_dependency_constraints() {
        assert_eq!(dep_name("foo>=1.2"), "foo");
        assert_eq!(dep_name("foo=1.2-1"), "foo");
        assert_eq!(dep_name("foo<2"), "foo");
        assert_eq!(dep_name("foo: for bar"), "foo");
        assert_eq!(dep_name("foo"), "foo");
    }

    #[test]
    fn srcinfo_filters_split_packages() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".SRCINFO");
        std::fs::write(
            &path,
            "pkgbase = demo\n\tdepends = base-dep\npkgname = demo\n\tdepends = demo-dep\n\
             pkgname = demo-docs\n\tdepends = docs-dep\n",
        )
        .unwrap();
        let info = SrcInfo::load(&path, &["demo".to_string()]).unwrap();
        assert!(info.depends.contains(&"base-dep".to_string()));
        assert!(info.depends.contains(&"demo-dep".to_string()));
        assert!(!info.depends.contains(&"docs-dep".to_string()));
    }
}
