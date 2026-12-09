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

    pub fn build(
        &self,
        rei: &Rei,
        cfg: &Config,
        name: &str,
        opts: &AurOptions,
    ) -> Result<Vec<PathBuf>> {
        if ui::is_root() {
            bail!("run AUR builds as your user; makepkg refuses root");
        }
        validate_name(name)?;
        let meta = self.info(name)?;
        let dir = cfg.aur_dir.join(name);
        let old_pkgbuild = read_optional(&dir.join("PKGBUILD"));
        update_clone(name, &dir)?;
        let pkgbuild = fs::read_to_string(dir.join("PKGBUILD"))
            .with_context(|| format!("reading {}/PKGBUILD", dir.display()))?;
        if let Some(old) = old_pkgbuild {
            if old != pkgbuild {
                print_diff(&old, &pkgbuild);
            }
        }
        let srcinfo = SrcInfo::load(&dir.join(".SRCINFO"))?;

        print_meta(&meta);
        let report = safety::analyze(&pkgbuild, &meta);
        report.print();
        if !opts.yes {
            safety::print_pkgbuild(&pkgbuild);
            if report.has_danger() {
                let typed = ui::prompt_secret(&format!(
                    "High risk. Type the package name ({name}) to continue: "
                ));
                if typed != name {
                    bail!("aborted");
                }
            } else if !ui::confirm(&format!("Build AUR package {name}?"), false) {
                bail!("aborted");
            }
        } else {
            ui::warn("--yes supplied: PKGBUILD review bypassed");
        }

        check_deps(rei, &srcinfo, opts.skip_deps)?;
        ui::section("build");
        let pkgs_dir = dir.join("pkgs");
        let _ = fs::remove_dir_all(&pkgs_dir);
        fs::create_dir_all(&pkgs_dir)?;
        run_makepkg(&dir, opts.sandbox)?;
        let packages = find_packages(&pkgs_dir)?;
        for pkg in &packages {
            ui::ok(&format!("built {}", pkg.display()));
        }
        Ok(packages)
    }

    pub fn install(&self, rei: &Rei, cfg: &Config, name: &str, opts: &AurOptions) -> Result<()> {
        if ui::is_root() {
            bail!(
                "run 'rei aur install' as your user; it builds with makepkg and elevates for the install"
            );
        }
        let packages = self.build(rei, cfg, name, opts)?;
        let exe = std::env::current_exe().context("finding the rei binary")?;
        ui::section("install");
        let status = Command::new("sudo")
            .arg(exe)
            .arg("_install-local")
            .args(&packages)
            .status()
            .context("running sudo")?;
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

fn print_meta(meta: &AurPackage) {
    ui::section("AUR package");
    println!("  {:<12} {}", ui::dim("name:"), meta.name);
    println!("  {:<12} {}", ui::dim("version:"), meta.version);
    println!(
        "  {:<12} {}",
        ui::dim("maintainer:"),
        meta.maintainer.as_deref().unwrap_or("orphan")
    );
    println!("  {:<12} {}", ui::dim("votes:"), meta.num_votes);
    println!("  {:<12} {:.2}", ui::dim("popularity:"), meta.popularity);
    println!(
        "  {:<12} {}",
        ui::dim("out of date:"),
        meta.out_of_date.map(|_| "yes").unwrap_or("no")
    );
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

fn check_deps(rei: &Rei, srcinfo: &SrcInfo, skip: bool) -> Result<()> {
    let mut missing = Vec::new();
    for dep in srcinfo
        .depends
        .iter()
        .chain(srcinfo.make_depends.iter())
        .chain(srcinfo.check_depends.iter())
    {
        if rei
            .alpm
            .localdb()
            .pkgs()
            .find_satisfier(dep.as_str())
            .is_none()
            && rei.alpm.syncdbs().find_satisfier(dep.as_str()).is_none()
        {
            missing.push(dep.clone());
        }
    }
    missing.sort();
    missing.dedup();
    if missing.is_empty() {
        return Ok(());
    }
    ui::warn(&format!(
        "missing build/runtime dependencies: {}",
        missing.join(" ")
    ));
    ui::info(&format!(
        "install them with: rei install {}",
        missing.join(" ")
    ));
    if skip {
        ui::warn("--skip-deps supplied; continuing");
        Ok(())
    } else {
        bail!("install the missing dependencies first, or use --skip-deps")
    }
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
    fn load(path: &Path) -> Result<Self> {
        let text =
            fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let mut info = Self::default();
        for line in text.lines() {
            let line = line.trim();
            let Some((key, value)) = line.split_once(" = ") else {
                continue;
            };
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
}
