use std::fs;
use std::path::{Path, PathBuf};

use alpm::SigLevel;
use anyhow::{Context, Result, bail};
use serde::Deserialize;

#[derive(Clone, Debug)]
pub struct Repo {
    pub name: String,
    pub servers: Vec<String>,
    pub siglevel: Option<SigLevel>,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub root: PathBuf,
    pub db_path: PathBuf,
    pub cache_dirs: Vec<PathBuf>,
    pub gpg_dir: PathBuf,
    pub log_file: PathBuf,
    pub arch: String,
    pub parallel_downloads: u32,
    pub check_space: bool,
    pub default_siglevel: SigLevel,
    pub local_siglevel: SigLevel,
    pub remote_siglevel: SigLevel,
    pub repos: Vec<Repo>,
    pub ignore_pkgs: Vec<String>,
    pub no_upgrade: Vec<String>,
    pub no_extract: Vec<String>,
    pub aur_dir: PathBuf,
    pub aur_sandbox: bool,
    pub color: ColorMode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorMode {
    Auto,
    Always,
    Never,
}

impl ColorMode {
    fn from_str(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(Self::Auto),
            "always" | "on" | "true" => Some(Self::Always),
            "never" | "off" | "false" => Some(Self::Never),
            _ => None,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            root: PathBuf::from("/"),
            db_path: PathBuf::from("/var/lib/pacman"),
            cache_dirs: vec![PathBuf::from("/var/cache/pacman/pkg")],
            gpg_dir: PathBuf::from("/etc/pacman.d/gnupg"),
            log_file: PathBuf::from("/var/log/pacman.log"),
            arch: std::env::consts::ARCH.to_string(),
            parallel_downloads: 5,
            check_space: true,
            default_siglevel: SigLevel::PACKAGE | SigLevel::DATABASE | SigLevel::DATABASE_OPTIONAL,
            local_siglevel: SigLevel::PACKAGE
                | SigLevel::PACKAGE_OPTIONAL
                | SigLevel::DATABASE
                | SigLevel::DATABASE_OPTIONAL,
            remote_siglevel: SigLevel::PACKAGE | SigLevel::DATABASE | SigLevel::DATABASE_OPTIONAL,
            repos: Vec::new(),
            ignore_pkgs: Vec::new(),
            no_upgrade: Vec::new(),
            no_extract: Vec::new(),
            aur_dir: default_aur_dir(),
            aur_sandbox: true,
            color: ColorMode::Auto,
        }
    }
}

fn default_aur_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("rei/aur")
}

pub fn parse_siglevel(value: &str) -> Option<SigLevel> {
    let mut level = SigLevel::NONE;
    let mut any = false;
    for token in value.split_whitespace() {
        any = true;
        match token {
            "Never" => level = SigLevel::NONE,
            "Required" => level |= SigLevel::PACKAGE | SigLevel::DATABASE,
            "Optional" => {
                level |= SigLevel::PACKAGE
                    | SigLevel::PACKAGE_OPTIONAL
                    | SigLevel::DATABASE
                    | SigLevel::DATABASE_OPTIONAL;
            }
            "PackageRequired" => level |= SigLevel::PACKAGE,
            "PackageOptional" => level |= SigLevel::PACKAGE | SigLevel::PACKAGE_OPTIONAL,
            "DatabaseRequired" => level |= SigLevel::DATABASE,
            "DatabaseOptional" => level |= SigLevel::DATABASE | SigLevel::DATABASE_OPTIONAL,
            "TrustAll" => {
                level |= SigLevel::PACKAGE_MARGINAL_OK
                    | SigLevel::PACKAGE_UNKNOWN_OK
                    | SigLevel::DATABASE_MARGINAL_OK
                    | SigLevel::DATABASE_UNKNOWN_OK;
            }
            "TrustedOnly" => {}
            "UseDefault" => level |= SigLevel::USE_DEFAULT,
            _ => {}
        }
    }
    any.then_some(level)
}

fn expand_path(value: &str, root: &Path) -> PathBuf {
    let path = PathBuf::from(value);
    if path.is_absolute() {
        path
    } else {
        root.join(path)
    }
}

fn expand_server(server: &str, repo: &str, arch: &str) -> String {
    server
        .replace("$repo", repo)
        .replace("${repo}", repo)
        .replace("$arch", arch)
        .replace("${arch}", arch)
}

#[derive(Deserialize, Default)]
struct ReiFile {
    downloads: Option<DownloadsFile>,
    aur: Option<AurFile>,
    ui: Option<UiFile>,
}

#[derive(Deserialize)]
struct DownloadsFile {
    parallel: Option<u32>,
}

#[derive(Deserialize)]
struct AurFile {
    dir: Option<String>,
    sandbox: Option<bool>,
}

#[derive(Deserialize)]
struct UiFile {
    color: Option<String>,
}

impl Config {
    pub fn load() -> Result<Self> {
        let path = std::env::var_os("REI_PACMAN_CONF")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/etc/pacman.conf"));
        let mut config = Self::load_from(&path)?;
        config.load_user_config()?;
        Ok(config)
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        if !path.is_file() {
            bail!("pacman config not found: {}", path.display());
        }
        let text =
            fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let base_dir = path.parent().unwrap_or(Path::new("/etc"));
        let mut config = Self::default();
        let mut current: Option<usize> = None; // index into config.repos

        for (line_no, raw) in text.lines().enumerate() {
            let line = raw.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                let section = line[1..line.len() - 1].trim().to_string();
                if section != "options" {
                    config.repos.push(Repo {
                        name: section,
                        servers: Vec::new(),
                        siglevel: None,
                    });
                    current = Some(config.repos.len() - 1);
                } else {
                    current = None;
                }
                continue;
            }
            let (key, value) = match line.split_once('=') {
                Some((k, v)) => (k.trim(), v.trim()),
                None => (line, ""),
            };
            match key {
                "Include" => {
                    let include = expand_path(value, base_dir);
                    let text = fs::read_to_string(&include)
                        .with_context(|| format!("reading {}", include.display()))?;
                    for entry in text.lines() {
                        let entry = entry.split('#').next().unwrap_or("").trim();
                        if let Some((k, v)) = entry.split_once('=') {
                            if k.trim() == "Server" {
                                if let Some(idx) = current {
                                    let repo = &mut config.repos[idx];
                                    let url = expand_server(v.trim(), &repo.name, &config.arch);
                                    push_unique(&mut repo.servers, url);
                                }
                            }
                        }
                    }
                }
                "Server" => {
                    if let Some(idx) = current {
                        let repo = &mut config.repos[idx];
                        let url = expand_server(value, &repo.name, &config.arch);
                        push_unique(&mut repo.servers, url);
                    }
                }
                "SigLevel" => {
                    let parsed = parse_siglevel(value);
                    if let Some(idx) = current {
                        if let Some(level) = parsed {
                            config.repos[idx].siglevel = Some(level);
                        }
                    } else if let Some(level) = parsed {
                        config.default_siglevel = level;
                    }
                }
                "LocalFileSigLevel" => {
                    if let Some(level) = parse_siglevel(value) {
                        config.local_siglevel = level;
                    }
                }
                "RemoteFileSigLevel" => {
                    if let Some(level) = parse_siglevel(value) {
                        config.remote_siglevel = level;
                    }
                }
                "RootDir" => config.root = PathBuf::from(value),
                "DBPath" => config.db_path = PathBuf::from(value),
                "CacheDir" => {
                    let path = PathBuf::from(value);
                    if !config.cache_dirs.contains(&path) {
                        config.cache_dirs.push(path);
                    }
                }
                "GPGDir" => config.gpg_dir = PathBuf::from(value),
                "LogFile" => config.log_file = PathBuf::from(value),
                "Architecture" => {
                    if value != "auto" && !value.is_empty() {
                        config.arch = value.split_whitespace().next().unwrap().to_string();
                    }
                }
                "ParallelDownloads" => {
                    if let Ok(n) = value.parse::<u32>() {
                        config.parallel_downloads = n.max(1);
                    }
                }
                "CheckSpace" => config.check_space = true,
                "IgnorePkg" => extend_words(&mut config.ignore_pkgs, value),
                "NoUpgrade" => extend_words(&mut config.no_upgrade, value),
                "NoExtract" => extend_words(&mut config.no_extract, value),
                _ => {
                    let _ = line_no;
                }
            }
        }

        // The first CacheDir line appends rather than replaces; drop the default
        // if the config specified one.
        if config.cache_dirs.len() > 1 && config.cache_dirs[0] == Path::new("/var/cache/pacman/pkg")
        {
            config.cache_dirs.remove(0);
        }
        if config.repos.is_empty() {
            bail!("no repositories configured in {}", path.display());
        }
        Ok(config)
    }

    fn load_user_config(&mut self) -> Result<()> {
        let mut files = vec![PathBuf::from("/etc/rei/rei.conf")];
        if let Some(dir) = dirs::config_dir() {
            files.push(dir.join("rei/rei.conf"));
        }
        for file in files {
            if !file.is_file() {
                continue;
            }
            let text =
                fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?;
            let parsed: ReiFile =
                toml::from_str(&text).with_context(|| format!("parsing {}", file.display()))?;
            if let Some(downloads) = parsed.downloads {
                if let Some(n) = downloads.parallel {
                    self.parallel_downloads = n.max(1);
                }
            }
            if let Some(aur) = parsed.aur {
                if let Some(dir) = aur.dir {
                    self.aur_dir = expand_tilde(&dir);
                }
                if let Some(sandbox) = aur.sandbox {
                    self.aur_sandbox = sandbox;
                }
            }
            if let Some(ui) = parsed.ui {
                if let Some(color) = ui.color.and_then(|c| ColorMode::from_str(&c)) {
                    self.color = color;
                }
            }
        }
        Ok(())
    }
}

fn push_unique(list: &mut Vec<String>, value: String) {
    if !list.contains(&value) {
        list.push(value);
    }
}

fn extend_words(list: &mut Vec<String>, value: &str) {
    for word in value.split_whitespace() {
        if !list.iter().any(|v| v == word) {
            list.push(word.to_string());
        }
    }
}

fn expand_tilde(value: &str) -> PathBuf {
    if let Some(rest) = value.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn parses_repos_and_mirrors() {
        let dir = tempfile::tempdir().unwrap();
        let mirror = dir.path().join("mirrorlist");
        let mut f = fs::File::create(&mirror).unwrap();
        writeln!(f, "Server = https://example.invalid/$repo/os/$arch").unwrap();
        let conf = dir.path().join("pacman.conf");
        fs::write(
            &conf,
            format!(
                "[options]\nDBPath = /var/lib/pacman\nParallelDownloads = 8\n\
                 [world]\nInclude = {}\nSigLevel = Required DatabaseOptional\n",
                mirror.display()
            ),
        )
        .unwrap();
        let c = Config::load_from(&conf).unwrap();
        assert_eq!(c.parallel_downloads, 8);
        assert_eq!(c.repos.len(), 1);
        assert_eq!(c.repos[0].name, "world");
        assert_eq!(
            c.repos[0].servers[0],
            format!("https://example.invalid/world/os/{}", c.arch)
        );
        assert!(c.repos[0].siglevel.is_some());
    }

    #[test]
    fn siglevel_words() {
        let level = parse_siglevel("Required DatabaseOptional").unwrap();
        assert!(level.contains(SigLevel::PACKAGE));
        assert!(level.contains(SigLevel::DATABASE_OPTIONAL));
        assert_eq!(parse_siglevel("Never"), Some(SigLevel::NONE));
    }
}
