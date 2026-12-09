use std::cmp::Ordering;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use alpm::{
    Alpm, AnyEvent, AnyQuestion, Event, Package, PackageOperation, PackageReason, PrepareData,
    Question, TransFlag,
};
use anyhow::{Context, Result, bail};

use crate::config::Config;
use crate::download::{self, Job};
use crate::ui;

pub struct Rei {
    pub alpm: Alpm,
    pub config: Config,
}

#[derive(Clone, Debug)]
pub struct SearchRow {
    pub name: String,
    pub version: String,
    pub repo: String,
    pub description: String,
    pub installed: bool,
}

#[derive(Clone, Debug)]
pub struct InstalledRow {
    pub name: String,
    pub version: String,
    pub size: i64,
    pub install_date: Option<i64>,
    pub reason: &'static str,
}

#[derive(Clone, Debug)]
pub struct PackageDetails {
    pub name: String,
    pub version: String,
    pub repo: String,
    pub description: String,
    pub url: String,
    pub arch: String,
    pub licenses: Vec<String>,
    pub groups: Vec<String>,
    pub depends: Vec<String>,
    pub optdepends: Vec<String>,
    pub provides: Vec<String>,
    pub conflicts: Vec<String>,
    pub replaces: Vec<String>,
    pub size: i64,
    pub isize: i64,
    pub packager: String,
    pub build_date: i64,
    pub install_date: Option<i64>,
    pub reason: String,
    pub installed: bool,
    pub file_count: usize,
}

#[derive(Clone, Debug, Default)]
pub struct TxOptions {
    pub assume_yes: bool,
    pub download_only: bool,
    pub needed: bool,
    pub prefetch: bool,
    pub as_deps: bool,
}

#[derive(Default)]
struct QuestionMode {
    assume_yes: bool,
}

impl Rei {
    pub fn open(config: Config) -> Result<Self> {
        let mut alpm = Alpm::new(
            config.root.to_string_lossy().into_owned(),
            config.db_path.to_string_lossy().into_owned(),
        )
        .context("opening the libalpm database")?;

        alpm.add_architecture(config.arch.as_str())?;
        for dir in &config.cache_dirs {
            alpm.add_cachedir(dir.to_string_lossy().into_owned())?;
        }
        alpm.set_gpgdir(config.gpg_dir.to_string_lossy().into_owned())?;
        alpm.set_logfile(config.log_file.to_string_lossy().into_owned())?;
        alpm.set_check_space(config.check_space);
        alpm.set_default_siglevel(config.default_siglevel)?;
        alpm.set_local_file_siglevel(config.local_siglevel)?;
        alpm.set_remote_file_siglevel(config.remote_siglevel)?;
        alpm.set_parallel_downloads(config.parallel_downloads);
        for pkg in &config.ignore_pkgs {
            alpm.add_ignorepkg(pkg.as_str())?;
        }
        for pkg in &config.no_upgrade {
            alpm.add_noupgrade(pkg.as_str())?;
        }
        for pkg in &config.no_extract {
            alpm.add_noextract(pkg.as_str())?;
        }

        for repo in &config.repos {
            let level = repo.siglevel.unwrap_or(config.default_siglevel);
            let db = alpm
                .register_syncdb_mut(repo.name.as_str(), level)
                .with_context(|| format!("registering repository {}", repo.name))?;
            for server in &repo.servers {
                db.add_server(server.as_str())?;
            }
        }

        alpm.set_event_cb((), event_cb);
        alpm.set_question_cb(QuestionMode::default(), question_cb);

        Ok(Self { alpm, config })
    }

    pub fn repos(&self) -> Vec<(String, usize, usize)> {
        self.alpm
            .syncdbs()
            .iter()
            .map(|db| (db.name().to_string(), db.pkgs().len(), db.servers().len()))
            .collect()
    }

    pub fn search(&self, terms: &[String], limit: usize) -> Vec<SearchRow> {
        if terms.is_empty() {
            return Vec::new();
        }
        let needles: Vec<String> = terms.iter().map(|t| t.to_lowercase()).collect();
        let installed: HashSet<String> = self
            .alpm
            .localdb()
            .pkgs()
            .iter()
            .map(|p| p.name().to_string())
            .collect();
        let mut seen = HashSet::new();
        let mut rows = Vec::new();

        for db in self.alpm.syncdbs().iter() {
            for pkg in db.pkgs().iter() {
                let name = pkg.name().to_string();
                let name_lower = name.to_lowercase();
                let desc = pkg.desc().unwrap_or("").to_string();
                let desc_lower = desc.to_lowercase();
                let provides: Vec<String> = pkg
                    .provides()
                    .iter()
                    .map(|d| d.name().to_lowercase())
                    .collect();
                let groups: Vec<String> = pkg.groups().iter().map(|g| g.to_lowercase()).collect();

                let matches = needles.iter().all(|needle| {
                    name_lower.contains(needle)
                        || desc_lower.contains(needle)
                        || provides.iter().any(|p| p.contains(needle))
                        || groups.iter().any(|g| g.contains(needle))
                });
                if !matches || !seen.insert(name.clone()) {
                    continue;
                }
                rows.push(SearchRow {
                    name,
                    version: pkg.version().to_string(),
                    repo: db.name().to_string(),
                    description: desc,
                    installed: installed.contains(pkg.name()),
                });
            }
        }

        let score = |row: &SearchRow| -> u8 {
            let name = row.name.to_lowercase();
            let first = &needles[0];
            if name == *first {
                0
            } else if name.starts_with(first.as_str()) {
                1
            } else if name.contains(first.as_str()) {
                2
            } else {
                3
            }
        };
        rows.sort_by(|a, b| score(a).cmp(&score(b)).then_with(|| a.name.cmp(&b.name)));
        rows.truncate(limit);
        rows
    }

    pub fn info(&self, name: &str) -> Result<PackageDetails> {
        let pkg = if let Some(pkg) = self.alpm.syncdbs().find_satisfier(name) {
            pkg
        } else if let Ok(pkg) = self.alpm.localdb().pkg(name) {
            pkg
        } else {
            bail!("package not found: {name}");
        };
        let local_pkg = self.alpm.localdb().pkg(pkg.name()).ok();
        let repo = pkg
            .db()
            .map(|db| db.name().to_string())
            .unwrap_or_else(|| "local".to_string());
        let installed = local_pkg.is_some();
        let install_date = local_pkg
            .and_then(|p| p.install_date())
            .or_else(|| pkg.install_date());
        let reason = local_pkg
            .map(|p| format!("{:?}", p.reason()))
            .unwrap_or_else(|| format!("{:?}", pkg.reason()));
        let file_count = local_pkg.map(|p| p.files().files().len()).unwrap_or(0);
        Ok(PackageDetails {
            name: pkg.name().to_string(),
            version: pkg.version().to_string(),
            repo,
            description: pkg.desc().unwrap_or("").to_string(),
            url: pkg.url().unwrap_or("").to_string(),
            arch: pkg.arch().unwrap_or("").to_string(),
            licenses: pkg.licenses().iter().map(str::to_string).collect(),
            groups: pkg.groups().iter().map(str::to_string).collect(),
            depends: pkg.depends().iter().map(|d| d.to_string()).collect(),
            optdepends: pkg.optdepends().iter().map(|d| d.to_string()).collect(),
            provides: pkg.provides().iter().map(|d| d.to_string()).collect(),
            conflicts: pkg.conflicts().iter().map(|d| d.to_string()).collect(),
            replaces: pkg.replaces().iter().map(|d| d.to_string()).collect(),
            size: pkg.size(),
            isize: pkg.isize(),
            packager: pkg.packager().unwrap_or("").to_string(),
            build_date: pkg.build_date(),
            install_date,
            reason,
            installed,
            file_count,
        })
    }

    pub fn list_installed(&self) -> Vec<InstalledRow> {
        let mut rows: Vec<InstalledRow> = self
            .alpm
            .localdb()
            .pkgs()
            .iter()
            .map(|pkg| InstalledRow {
                name: pkg.name().to_string(),
                version: pkg.version().to_string(),
                size: pkg.isize(),
                install_date: pkg.install_date(),
                reason: match pkg.reason() {
                    PackageReason::Explicit => "explicit",
                    PackageReason::Depend => "dependency",
                },
            })
            .collect();
        rows.sort_by(|a, b| a.name.cmp(&b.name));
        rows
    }

    pub fn files(&self, name: &str) -> Result<Vec<String>> {
        let pkg = self
            .alpm
            .localdb()
            .pkg(name)
            .with_context(|| format!("package not installed: {name}"))?;
        Ok(pkg
            .files()
            .files()
            .iter()
            .map(|f| String::from_utf8_lossy(f.name()).to_string())
            .collect())
    }

    pub fn owns(&self, path: &str) -> Result<Option<String>> {
        let needle = path.trim_start_matches('/');
        for pkg in self.alpm.localdb().pkgs().iter() {
            if pkg.files().contains(needle).is_some() {
                return Ok(Some(pkg.name().to_string()));
            }
        }
        Ok(None)
    }

    pub fn orphans(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .alpm
            .localdb()
            .pkgs()
            .iter()
            .filter(|pkg| {
                pkg.reason() == PackageReason::Depend && pkg.required_by().iter().next().is_none()
            })
            .map(|pkg| pkg.name().to_string())
            .collect();
        out.sort();
        out
    }

    pub fn sync(&mut self) -> Result<()> {
        ui::section("repositories");
        for (name, packages, mirrors) in self.repos() {
            println!(
                "  {:<12} {:>6} packages  {} mirror{}",
                name,
                packages,
                mirrors,
                if mirrors == 1 { "" } else { "s" }
            );
        }
        // Always force a full database refresh (pacman -Syy semantics).
        match self.alpm.syncdbs_mut().update(true) {
            Ok(true) => ui::ok("repository databases updated"),
            Ok(false) => ui::ok("repository databases already up to date"),
            Err(err) => bail!("repository sync failed: {err}"),
        }
        Ok(())
    }

    pub fn install(&mut self, targets: &[String], opts: &TxOptions) -> Result<()> {
        if targets.is_empty() {
            bail!("no packages given");
        }
        let mut flags = if opts.download_only {
            TransFlag::DOWNLOAD_ONLY
        } else if opts.needed {
            TransFlag::NEEDED
        } else {
            TransFlag::NONE
        };
        if opts.as_deps {
            flags |= TransFlag::ALL_DEPS;
        }
        self.alpm.trans_init(flags)?;

        for target in targets {
            if target.contains('/') && Path::new(target).is_file() {
                let loaded = self
                    .alpm
                    .pkg_load(target.as_str(), true, self.config.local_siglevel)
                    .with_context(|| format!("loading {target}"))?;
                self.alpm
                    .trans_add_pkg(loaded)
                    .map_err(|err| anyhow::anyhow!("{err:?}"))?;
                continue;
            }
            if let Some(pkg) = self.alpm.syncdbs().find_satisfier(target.as_str()) {
                self.alpm
                    .trans_add_pkg(pkg)
                    .map_err(|err| anyhow::anyhow!("{err:?}"))?;
                continue;
            }
            let group = self
                .alpm
                .find_group_pkgs(self.alpm.syncdbs(), target.as_str());
            let names: Vec<String> = group.iter().map(|pkg| pkg.name().to_string()).collect();
            drop(group);
            if names.is_empty() {
                let _ = self.alpm.trans_release();
                bail!("target not found: {target}");
            }
            for name in names {
                if let Some(pkg) = self.alpm.syncdbs().find_satisfier(name.as_str()) {
                    self.alpm
                        .trans_add_pkg(pkg)
                        .map_err(|err| anyhow::anyhow!("{err:?}"))?;
                }
            }
        }

        self.finish_transaction(opts)
    }

    pub fn remove(&mut self, targets: &[String], opts: &TxOptions) -> Result<()> {
        if targets.is_empty() {
            bail!("no packages given");
        }
        self.alpm.trans_init(TransFlag::RECURSE)?;
        for target in targets {
            match self.alpm.localdb().pkg(target.as_str()) {
                Ok(pkg) => self.alpm.trans_remove_pkg(pkg)?,
                Err(_) => {
                    let _ = self.alpm.trans_release();
                    bail!("package not installed: {target}");
                }
            }
        }
        self.finish_transaction(opts)
    }

    pub fn sysupgrade(&mut self, opts: &TxOptions) -> Result<()> {
        let flags = if opts.download_only {
            TransFlag::DOWNLOAD_ONLY
        } else {
            TransFlag::NONE
        };
        self.alpm.trans_init(flags)?;
        self.alpm.sync_sysupgrade(false)?;
        self.finish_transaction(opts)
    }

    pub fn install_local(&mut self, paths: &[PathBuf], opts: &TxOptions) -> Result<()> {
        if paths.is_empty() {
            bail!("no package files given");
        }
        let mut flags = TransFlag::NEEDED;
        if opts.as_deps {
            flags |= TransFlag::ALL_DEPS;
        }
        self.alpm.trans_init(flags)?;
        for path in paths {
            let loaded = self
                .alpm
                .pkg_load(
                    path.to_string_lossy().into_owned(),
                    true,
                    self.config.local_siglevel,
                )
                .with_context(|| format!("loading {}", path.display()))?;
            self.alpm
                .trans_add_pkg(loaded)
                .map_err(|err| anyhow::anyhow!("{err:?}"))?;
        }
        self.finish_transaction(opts)
    }

    pub fn clean(&self) -> Result<u64> {
        let mut freed = 0u64;
        for dir in &self.config.cache_dirs {
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.contains(".pkg.tar.") || name.ends_with(".sig") {
                    if let Ok(meta) = entry.metadata() {
                        freed += meta.len();
                    }
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
        Ok(freed)
    }

    pub fn cache_size(&self) -> u64 {
        let mut size = 0u64;
        for dir in &self.config.cache_dirs {
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                if let Ok(meta) = entry.metadata() {
                    size += meta.len();
                }
            }
        }
        size
    }

    fn finish_transaction(&mut self, opts: &TxOptions) -> Result<()> {
        self.alpm.set_question_cb(
            QuestionMode {
                assume_yes: opts.assume_yes,
            },
            question_cb,
        );

        if let Err(err) = self.alpm.trans_prepare() {
            let message = format!("could not prepare transaction: {err}");
            print_prepare_error(&err);
            return Err(anyhow::anyhow!(message));
        }

        if self.alpm.trans_add().is_empty() && self.alpm.trans_remove().is_empty() {
            ui::ok("nothing to do");
            let _ = self.alpm.trans_release();
            return Ok(());
        }

        let (adds, removes, download) = self.print_transaction();
        if !opts.assume_yes && !opts.download_only && ui::is_interactive() {
            println!(
                "\n  {} to add, {} to remove, {} to download",
                adds,
                removes,
                ui::human_size(download)
            );
            if !ui::confirm("Proceed with the transaction?", true) {
                let _ = self.alpm.trans_release();
                bail!("aborted");
            }
        }

        if opts.prefetch {
            let jobs = self.download_jobs();
            if !jobs.is_empty() {
                if let Err(err) = download::prefetch(&self.config, &jobs) {
                    ui::warn(&format!("prefetch: {err}"));
                }
            }
        }

        let result = self.alpm.trans_commit().inspect_err(|err| {
            print_commit_error(err);
        });
        let _ = self.alpm.trans_release();
        result?;
        Ok(())
    }

    fn print_transaction(&self) -> (usize, usize, i64) {
        ui::section("transaction");
        let mut adds = 0;
        let mut removes = 0;
        let mut download = 0i64;

        for pkg in self.alpm.trans_add().iter() {
            adds += 1;
            download += pkg.download_size().max(0);
            let local = self.alpm.localdb().pkg(pkg.name()).ok();
            let (operation, version) = match local {
                None => ("install", pkg.version().to_string()),
                Some(old) if old.version() == pkg.version() => {
                    ("reinstall", pkg.version().to_string())
                }
                Some(old) => {
                    let operation = if pkg.version().vercmp(old.version()) == Ordering::Less {
                        "downgrade"
                    } else {
                        "upgrade"
                    };
                    (operation, format!("{} -> {}", old.version(), pkg.version()))
                }
            };
            println!("  {:<10} {:<32} {}", operation, pkg.name(), version);
        }

        for pkg in self.alpm.trans_remove().iter() {
            removes += 1;
            println!("  {:<10} {:<32} {}", "remove", pkg.name(), pkg.version());
        }

        (adds, removes, download)
    }

    fn download_jobs(&self) -> Vec<Job> {
        let cache = self
            .config
            .cache_dirs
            .first()
            .cloned()
            .unwrap_or_else(|| PathBuf::from("/var/cache/pacman/pkg"));
        let mut jobs = Vec::new();
        for pkg in self.alpm.trans_add().iter() {
            let Some(filename) = pkg.filename() else {
                continue;
            };
            let Some(db) = pkg.db() else {
                continue;
            };
            let servers: Vec<String> = db.servers().iter().map(str::to_string).collect();
            if servers.is_empty() {
                continue;
            }
            jobs.push(Job {
                name: pkg.name().to_string(),
                filename: filename.to_string(),
                servers,
                sha256: pkg.sha256sum().map(str::to_string),
                size: pkg.size(),
                path: cache.join(filename),
            });
        }
        jobs
    }
}

fn event_cb(event: AnyEvent, _: &mut ()) {
    match event.event() {
        Event::TransactionStart => ui::section("transaction"),
        Event::TransactionDone => ui::ok("transaction complete"),
        Event::PackageOperationStart(op) => match op.operation() {
            PackageOperation::Install(pkg) => {
                ui::info(&format!("installing {} {}", pkg.name(), pkg.version()))
            }
            PackageOperation::Upgrade(new, old) => ui::info(&format!(
                "upgrading {} {} -> {}",
                new.name(),
                old.version(),
                new.version()
            )),
            PackageOperation::Reinstall(new, old) => {
                ui::info(&format!("reinstalling {} {}", new.name(), old.version()))
            }
            PackageOperation::Downgrade(new, old) => ui::info(&format!(
                "downgrading {} {} -> {}",
                new.name(),
                old.version(),
                new.version()
            )),
            PackageOperation::Remove(pkg) => ui::info(&format!("removing {}", pkg.name())),
        },
        Event::ScriptletInfo(info) => println!("{}", ui::dim(info.line().trim_end())),
        Event::PacnewCreated(event) => ui::warn(&format!("new config file: {}", event.file())),
        Event::PacsaveCreated(event) => ui::warn(&format!("saved old config: {}", event.file())),
        Event::HookRunStart(event) => {
            if let Some(desc) = event.desc() {
                ui::info(&format!("hook: {desc}"));
            }
        }
        Event::DatabaseMissing(event) => ui::warn(&format!("database missing: {}", event.dbname())),
        Event::RetrieveStart => ui::info("retrieving repository databases"),
        Event::RetrieveFailed => ui::warn("repository database retrieval failed"),
        Event::OptDepRemoval(event) => ui::info(&format!(
            "{} is an optional dependency for {}",
            event.optdep(),
            event.pkg().name()
        )),
        _ => {}
    }
}

fn question_cb(mut question: AnyQuestion, mode: &mut QuestionMode) {
    let answer;
    {
        let mut q = question.question();
        match &mut q {
            Question::Replace(replace) => {
                let old = replace.oldpkg();
                let new = replace.newpkg();
                let text = format!(
                    "replace {} with {} from {}?",
                    old.name(),
                    new.name(),
                    replace.newdb().name()
                );
                answer = mode.assume_yes || ui::confirm(&text, true);
                replace.set_replace(answer);
            }
            Question::Conflict(conflict) => {
                let text = format!("remove conflicting package? {conflict:?}");
                answer = mode.assume_yes || ui::confirm(&text, false);
                conflict.set_remove(answer);
            }
            Question::RemovePkgs(remove) => {
                let names: Vec<&str> = remove.packages().iter().map(|pkg| pkg.name()).collect();
                let text = format!("remove packages: {}?", names.join(", "));
                answer = mode.assume_yes || ui::confirm(&text, false);
                remove.set_skip(!answer);
            }
            Question::Corrupted(corrupted) => {
                let text = format!("remove corrupted package {}?", corrupted.filepath());
                answer = mode.assume_yes || ui::confirm(&text, false);
                corrupted.set_remove(answer);
            }
            Question::ImportKey(key) => {
                let text = format!("import PGP key {} ({})?", key.fingerprint(), key.uid());
                answer = mode.assume_yes || ui::confirm(&text, true);
                key.set_import(answer);
            }
            Question::InstallIgnorepkg(ignored) => {
                let text = format!(
                    "{} is marked as ignored; install anyway?",
                    ignored.pkg().name()
                );
                answer = mode.assume_yes || ui::confirm(&text, false);
                ignored.set_install(answer);
            }
            Question::SelectProvider(provider) => {
                let providers: Vec<String> = provider
                    .providers()
                    .iter()
                    .map(|pkg| format!("{} {}", pkg.name(), pkg.version()))
                    .collect();
                ui::info(&format!("select a provider for {}:", provider.depend()));
                for (index, item) in providers.iter().enumerate() {
                    println!("  {}) {item}", index + 1);
                }
                let index = if mode.assume_yes {
                    0
                } else {
                    ui::prompt("Choice [1]: ")
                        .parse::<usize>()
                        .ok()
                        .and_then(|n| n.checked_sub(1))
                        .unwrap_or(0)
                };
                provider.set_index(index.min(providers.len().saturating_sub(1)) as i32);
                answer = true;
            }
        }
    }
    question.set_answer(answer);
}

fn print_prepare_error(err: &alpm::PrepareError) {
    ui::error(&format!("could not prepare transaction: {err}"));
    match err.data() {
        Some(PrepareData::UnsatisfiedDeps(list)) => {
            for dep in list.iter() {
                ui::warn(&format!("{} requires {}", dep.target(), dep.depend()));
            }
        }
        Some(PrepareData::ConflictingDeps(list)) => {
            for conflict in list.iter() {
                ui::warn(&format!("conflict: {conflict:?}"));
            }
        }
        Some(PrepareData::PkgInvalidArch(list)) => {
            for pkg in list.iter() {
                ui::warn(&format!("invalid architecture: {pkg:?}"));
            }
        }
        None => {}
    }
}

fn print_commit_error(err: &alpm::CommitError) {
    ui::error(&format!("transaction failed: {err}"));
    if let Some(data) = err.data() {
        match data {
            alpm::CommitData::FileConflict(list) => {
                for conflict in list.iter() {
                    ui::warn(&format!("file conflict: {conflict:?}"));
                }
            }
            alpm::CommitData::PkgInvalid(list) => {
                for pkg in list.iter() {
                    ui::warn(&format!("invalid package: {pkg}"));
                }
            }
        }
    }
}

#[allow(dead_code)]
fn package_name(pkg: &Package) -> &str {
    pkg.name()
}
