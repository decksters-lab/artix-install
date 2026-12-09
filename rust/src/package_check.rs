//! Read-only checks against the currently enabled pacman sync databases.
//! This never refreshes databases or installs packages.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, SystemTime},
};

use anyhow::{Context, Result, bail};

use crate::{
    config::{InstallConfig, Kernel},
    packages::{self, PackageSource},
};

const MAX_DATABASE_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Availability {
    Available,
    Missing,
    Deferred,
    CouldNotCheck,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatabaseStatus {
    Ready,
    Missing,
    Stale,
    Unverified,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatabaseCheck {
    pub repository: String,
    pub path: Option<PathBuf>,
    pub status: DatabaseStatus,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageCheck {
    pub name: String,
    pub source: PackageSource,
    pub availability: Availability,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageCheckReport {
    pub databases: Vec<DatabaseCheck>,
    pub checks: Vec<PackageCheck>,
}

impl PackageCheckReport {
    pub fn has_problems(&self) -> bool {
        self.databases
            .iter()
            .any(|database| database.status != DatabaseStatus::Ready)
            || self.checks.iter().any(|check| {
                matches!(
                    check.availability,
                    Availability::Missing | Availability::CouldNotCheck
                )
            })
    }

    pub fn render(&self) -> String {
        let mut output = String::from(
            "ARTIX GRANULAR SYSTEM INSTALLER — READ-ONLY PACKAGE AVAILABILITY CHECK\n===================================================\n\nSYNC DATABASE HEALTH\n--------------------\n",
        );

        for database in &self.databases {
            let status = match database.status {
                DatabaseStatus::Ready => "READY",
                DatabaseStatus::Missing => "MISSING",
                DatabaseStatus::Stale => "STALE",
                DatabaseStatus::Unverified => "UNVERIFIED",
            };
            let path = database
                .path
                .as_ref()
                .map(|path| format!(" ({})", path.display()))
                .unwrap_or_default();
            output.push_str(&format!(
                "[{status}] {}{path} — {}\n",
                database.repository, database.detail
            ));
        }

        let healthy = self
            .databases
            .iter()
            .filter(|item| item.status == DatabaseStatus::Ready)
            .count();
        let missing_db = self
            .databases
            .iter()
            .filter(|item| item.status == DatabaseStatus::Missing)
            .count();
        let stale = self
            .databases
            .iter()
            .filter(|item| item.status == DatabaseStatus::Stale)
            .count();
        let unverified_db = self
            .databases
            .iter()
            .filter(|item| item.status == DatabaseStatus::Unverified)
            .count();

        output.push_str(&format!(
            "Database summary: {healthy} ready, {missing_db} missing, {stale} stale, {unverified_db} unverified.\n\nPLANNED PACKAGE AVAILABILITY\n----------------------------\n"
        ));

        for check in &self.checks {
            let status = match check.availability {
                Availability::Available => "AVAILABLE",
                Availability::Missing => "NOT FOUND",
                Availability::Deferred => "DEFERRED",
                Availability::CouldNotCheck => "UNVERIFIED",
            };
            output.push_str(&format!(
                "[{status}] {} ({}) — {}\n",
                check.name, check.source, check.detail
            ));
        }
        let available = self
            .checks
            .iter()
            .filter(|check| check.availability == Availability::Available)
            .count();
        let missing = self
            .checks
            .iter()
            .filter(|check| check.availability == Availability::Missing)
            .count();
        let deferred = self
            .checks
            .iter()
            .filter(|check| check.availability == Availability::Deferred)
            .count();
        let unverified = self
            .checks
            .iter()
            .filter(|check| check.availability == Availability::CouldNotCheck)
            .count();
        output.push_str(&format!(
            "\nSummary: {available} available, {missing} not found, {deferred} deferred, {unverified} unverified.\n"
        ));
        output.push_str(
            "Database health was inspected using pacman-conf and filesystem metadata. Only currently enabled repositories were queried. No database refresh or package installation was performed.\n",
        );
        output
    }
}

fn repository_target(name: &str, source: PackageSource) -> String {
    match source {
        PackageSource::ArchExtra => format!("extra/{name}"),
        PackageSource::ArtixGalaxy => format!("galaxy/{name}"),
        _ => name.to_owned(),
    }
}

fn package_source(name: &str) -> PackageSource {
    match name {
        "zramen" | "zramen-dinit" | "zramen-openrc" | "zramen-runit" | "zramen-s6" => {
            PackageSource::ArtixGalaxy
        }
        _ if crate::theme::GALAXY_PACKAGES.contains(&name) => PackageSource::ArtixGalaxy,
        _ => PackageSource::Artix,
    }
}

fn is_missing_error(stderr: &str, package: &str) -> bool {
    let message = stderr.to_ascii_lowercase();
    message.contains("target not found")
        || message.contains(&format!("package '{package}' was not found"))
        || message.contains(&format!("group '{package}' was not found"))
}

pub fn check(config: &InstallConfig, pacman: &Path) -> Result<PackageCheckReport> {
    let databases = inspect_sync_databases();
    let mut report = check_with_databases(
        config,
        |target| {
            Command::new(pacman)
                .arg("-Si")
                .arg(target)
                .output()
                .with_context(|| format!("run {} -Si {target}", pacman.display()))
        },
        databases,
    )?;
    // noctalia-greeter is installed from Arch [extra] or CachyOS inside the
    // target, so enabled-database lookup on the live ISO cannot judge it.
    crate::greeter_source::refine_report(
        config,
        &mut report,
        &mut crate::greeter_source::LiveProbe::new(pacman),
    );
    Ok(report)
}

#[cfg(test)]
fn check_with<F>(config: &InstallConfig, query: F) -> Result<PackageCheckReport>
where
    F: FnMut(&str) -> Result<std::process::Output>,
{
    // Synthetic healthy database: unit tests do not depend on host pacman state.
    check_with_databases(
        config,
        query,
        vec![DatabaseCheck {
            repository: "test repository".into(),
            path: None,
            status: DatabaseStatus::Ready,
            detail: "Synthetic database status for package-check tests.".into(),
        }],
    )
}

fn check_with_databases<F>(
    config: &InstallConfig,
    mut query: F,
    databases: Vec<DatabaseCheck>,
) -> Result<PackageCheckReport>
where
    F: FnMut(&str) -> Result<std::process::Output>,
{
    let plan = packages::build_package_plan(config);
    let mut packages = BTreeMap::<String, (PackageSource, bool)>::new();

    for name in plan
        .base_packages
        .iter()
        .copied()
        .chain(plan.kernel_packages.iter().map(String::as_str))
        .chain(plan.microcode_packages.iter().copied())
        .chain(plan.gpu_packages.iter().copied())
        .chain(plan.init_packages.iter().copied())
        .chain(plan.user_service_packages.iter().copied())
        .chain(plan.storage_packages.iter().copied())
        .chain(plan.bootloader_packages.iter().copied())
        .chain(plan.network_packages.iter().copied())
        .chain(plan.xorg_packages.iter().copied())
        .chain(plan.audio_packages.iter().copied())
        .chain(plan.privilege_packages.iter().copied())
    {
        let external_kernel = (config.software.kernels.contains(&Kernel::LinuxLqx)
            && name.starts_with("linux-lqx"))
            || (config.software.kernels.contains(&Kernel::LinuxCachyos) && name == "linux-cachyos");
        if !external_kernel {
            packages
                .entry(name.to_owned())
                .or_insert((package_source(name), false));
        }
    }

    for recipe in &plan.desktop_recipes {
        for name in &recipe.packages {
            packages
                .entry((*name).to_owned())
                .or_insert((recipe.source, false));
        }
    }

    for name in &plan.greeter_packages {
        packages.insert(
            (*name).to_owned(),
            (
                if *name == "noctalia-greeter" {
                    PackageSource::ArchExtra
                } else {
                    PackageSource::EnabledRepositories
                },
                false,
            ),
        );
    }

    for name in &plan.theme_packages {
        packages
            .entry((*name).to_owned())
            .or_insert((package_source(name), false));
    }

    for name in &plan.optional_service_packages {
        packages
            .entry((*name).to_owned())
            .or_insert((PackageSource::Artix, true));
    }

    let mut checks = Vec::with_capacity(packages.len());
    for (name, (source, optional)) in packages {
        if matches!(
            source,
            PackageSource::ExternalBuild | PackageSource::LiveRepositoryChoice
        ) {
            checks.push(PackageCheck {
                name,
                source,
                availability: Availability::Deferred,
                detail: "This recipe requires an external build or an explicit repository choice."
                    .into(),
            });
            continue;
        }

        // Artix publishes base as an installable meta-package;
        // -Sg only searches group metadata and incorrectly reports them missing.
        let target = repository_target(&name, source);
        let result = query(&target)?;
        if result.status.success() {
            checks.push(PackageCheck {
                name,
                source,
                availability: Availability::Available,
                detail: "Found in the currently enabled sync databases.".into(),
            });
        } else {
            let stderr = String::from_utf8_lossy(&result.stderr);
            let missing = is_missing_error(&stderr, &name);
            checks.push(PackageCheck {
                name,
                source,
                availability: if missing && optional {
                    Availability::Deferred
                } else if missing {
                    Availability::Missing
                } else {
                    Availability::CouldNotCheck
                },
                detail: if missing && optional {
                    "Optional init-specific service package is not available; the service may need manual setup.".into()
                } else if missing {
                    "Not found in enabled sync databases; the repository may need enabling or its sync database may need refreshing.".into()
                } else if stderr.trim().is_empty() {
                    format!("pacman exited with status {}.", result.status)
                } else {
                    stderr.trim().to_owned()
                },
            });
        }
    }

    for (name, source) in [
        ("linux-lqx", PackageSource::LiveRepositoryChoice),
        ("linux-lqx-headers", PackageSource::LiveRepositoryChoice),
        ("linux-cachyos", PackageSource::LiveRepositoryChoice),
    ] {
        let selected = match name {
            "linux-lqx" | "linux-lqx-headers" => {
                config.software.kernels.contains(&Kernel::LinuxLqx)
            }
            _ => config.software.kernels.contains(&Kernel::LinuxCachyos),
        };
        if selected {
            checks.push(PackageCheck {
                name: name.into(),
                source,
                availability: Availability::Deferred,
                detail: "Requires its external repository and signing-key setup before it can be checked.".into(),
            });
        }
    }

    checks.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(PackageCheckReport { databases, checks })
}

fn pacman_conf_output(arguments: &[&str]) -> Result<String> {
    let output = Command::new("pacman-conf")
        .args(arguments)
        .output()
        .context("run pacman-conf to inspect pacman configuration")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "pacman-conf {} exited with status {}: {}",
            arguments.join(" "),
            output.status,
            stderr.trim()
        );
    }

    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn inspect_sync_databases() -> Vec<DatabaseCheck> {
    let repository_output = match pacman_conf_output(&["--repo-list"]) {
        Ok(output) => output,
        Err(error) => {
            return vec![DatabaseCheck {
                repository: "repository configuration".into(),
                path: None,
                status: DatabaseStatus::Unverified,
                detail: format!("Could not read enabled repositories: {error:#}"),
            }];
        }
    };

    let repositories: Vec<&str> = repository_output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();

    if repositories.is_empty() {
        return vec![DatabaseCheck {
            repository: "repository configuration".into(),
            path: None,
            status: DatabaseStatus::Missing,
            detail: "pacman reports no enabled sync repositories.".into(),
        }];
    }

    let database_path = match pacman_conf_output(&["DBPath"]) {
        Ok(path) if !path.is_empty() => PathBuf::from(path),
        Ok(_) => {
            return repositories
                .into_iter()
                .map(|repository| DatabaseCheck {
                    repository: repository.into(),
                    path: None,
                    status: DatabaseStatus::Unverified,
                    detail: "pacman-conf returned an empty DBPath.".into(),
                })
                .collect();
        }
        Err(error) => {
            return repositories
                .into_iter()
                .map(|repository| DatabaseCheck {
                    repository: repository.into(),
                    path: None,
                    status: DatabaseStatus::Unverified,
                    detail: format!("Could not read pacman's DBPath: {error:#}"),
                })
                .collect();
        }
    };

    let now = SystemTime::now();
    repositories
        .into_iter()
        .map(|repository| {
            let path = database_path.join("sync").join(format!("{repository}.db"));
            inspect_database(repository, path, now)
        })
        .collect()
}

fn inspect_database(repository: &str, path: PathBuf, now: SystemTime) -> DatabaseCheck {
    let (status, detail) = match fs::metadata(&path) {
        Ok(metadata) if metadata.len() == 0 => (
            DatabaseStatus::Unverified,
            "The sync database file is empty.".into(),
        ),
        Ok(metadata) => match metadata.modified() {
            Ok(modified) => {
                let age = now.duration_since(modified).unwrap_or(Duration::ZERO);
                let status = database_status_for_age(age);
                let detail = if status == DatabaseStatus::Stale {
                    format!(
                        "Last modified approximately {} ago; older than the seven-day freshness threshold. Refresh it manually before installation.",
                        format_age(age)
                    )
                } else {
                    format!(
                        "Sync database exists and was modified approximately {} ago.",
                        format_age(age)
                    )
                };
                (status, detail)
            }
            Err(error) => (
                DatabaseStatus::Unverified,
                format!("Could not read the database modification time: {error}"),
            ),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (
            DatabaseStatus::Missing,
            "Sync database file does not exist. Synchronize repositories manually before installation.".into(),
        ),
        Err(error) => (
            DatabaseStatus::Unverified,
            format!("Could not inspect the sync database file: {error}"),
        ),
    };

    DatabaseCheck {
        repository: repository.into(),
        path: Some(path),
        status,
        detail,
    }
}

fn database_status_for_age(age: Duration) -> DatabaseStatus {
    if age > MAX_DATABASE_AGE {
        DatabaseStatus::Stale
    } else {
        DatabaseStatus::Ready
    }
}

fn format_age(age: Duration) -> String {
    let days = age.as_secs() / 86_400;
    let hours = (age.as_secs() % 86_400) / 3_600;
    if days > 0 {
        format!("{days} days, {hours} hours")
    } else {
        format!("{hours} hours")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::{Bootloader, Desktop, Filesystem, UserServices},
        packages::build_package_plan,
    };
    use std::os::unix::process::ExitStatusExt;

    fn mock_pacman(config: &InstallConfig) -> Result<PackageCheckReport> {
        check_with(config, |target| {
            let package = target.rsplit('/').next().unwrap_or(target);
            let available = package == "base";
            Ok(std::process::Output {
                status: std::process::ExitStatus::from_raw(if available { 0 } else { 1 << 8 }),
                stdout: Vec::new(),
                stderr: if available {
                    b"Name : base\n".to_vec()
                } else {
                    format!("error: package '{package}' was not found\n").into_bytes()
                },
            })
        })
    }

    #[test]
    fn doas_selection_uses_the_artix_package_name() {
        let mut config = InstallConfig::default();
        config.system.privilege_escalation = crate::config::PrivilegeEscalation::Doas;
        assert!(
            build_package_plan(&config)
                .privilege_packages
                .contains(&"opendoas")
        );
    }

    #[test]
    fn repository_specific_recipes_query_the_declared_repository() {
        assert_eq!(
            repository_target("qtile", PackageSource::ArchExtra),
            "extra/qtile"
        );
        assert_eq!(
            repository_target("cosmic-session", PackageSource::ArtixGalaxy),
            "galaxy/cosmic-session"
        );
        assert_eq!(repository_target("grub", PackageSource::Artix), "grub");
        assert_eq!(
            repository_target("noctalia-greeter", PackageSource::ArchExtra),
            "extra/noctalia-greeter"
        );
        assert_eq!(package_source("zramen"), PackageSource::ArtixGalaxy);
        assert_eq!(
            repository_target("zramen-dinit", package_source("zramen-dinit")),
            "galaxy/zramen-dinit"
        );
    }

    #[test]
    fn distinguishes_missing_packages_from_missing_sync_databases() {
        assert!(is_missing_error("error: target not found: foo", "foo"));
        assert!(is_missing_error(
            "error: package 'foo' was not found",
            "foo"
        ));
        assert!(!is_missing_error(
            "error: database 'extra' was not found",
            "foo"
        ));
    }

    #[test]
    fn flags_sync_databases_older_than_seven_days_as_stale() {
        assert_eq!(
            database_status_for_age(MAX_DATABASE_AGE),
            DatabaseStatus::Ready
        );
        assert_eq!(
            database_status_for_age(MAX_DATABASE_AGE + Duration::from_secs(1)),
            DatabaseStatus::Stale
        );
    }

    #[test]
    fn database_health_problems_block_the_package_report() {
        for status in [
            DatabaseStatus::Missing,
            DatabaseStatus::Stale,
            DatabaseStatus::Unverified,
        ] {
            let report = PackageCheckReport {
                databases: vec![DatabaseCheck {
                    repository: "test".into(),
                    path: None,
                    status,
                    detail: "test".into(),
                }],
                checks: Vec::new(),
            };
            assert!(report.has_problems(), "{status:?} should block readiness");
        }
    }

    #[test]
    fn healthy_database_does_not_block_the_package_report() {
        let report = PackageCheckReport {
            databases: vec![DatabaseCheck {
                repository: "test".into(),
                path: None,
                status: DatabaseStatus::Ready,
                detail: "test".into(),
            }],
            checks: Vec::new(),
        };
        assert!(!report.has_problems());
    }

    #[test]
    fn checks_current_repository_packages_without_installing_them() {
        let mut config = InstallConfig::default();
        config.software.desktop_environments.clear();
        config.software.kernels = vec![Kernel::Linux];
        let report = mock_pacman(&config).unwrap();
        assert!(
            report.checks.iter().any(|item| {
                item.name == "base" && item.availability == Availability::Available
            })
        );
        assert!(!report.checks.iter().any(|item| item.name == "base-devel"));
        assert!(report.checks.iter().any(|item| item.name == "autoconf"));
        assert!(report.has_problems());
    }

    #[test]
    fn noctalia_greeter_is_checked_in_arch_extra_and_greetd_in_enabled_repositories() {
        let mut config = InstallConfig::default();
        config.software.noctalia_greeter = true;
        let report = check_with(&config, |_target| {
            Ok(std::process::Output {
                status: std::process::ExitStatus::from_raw(0),
                stdout: b"Name : package\n".to_vec(),
                stderr: Vec::new(),
            })
        })
        .unwrap();
        for name in ["greetd", "noctalia-greeter", "greetd-dinit"] {
            let check = report.checks.iter().find(|item| item.name == name).unwrap();
            assert_eq!(
                check.source,
                if name == "noctalia-greeter" {
                    PackageSource::ArchExtra
                } else {
                    PackageSource::EnabledRepositories
                }
            );
            assert_eq!(check.availability, Availability::Available);
        }
    }

    #[test]
    fn unavailable_noctalia_greeter_blocks_the_package_report() {
        let mut config = InstallConfig::default();
        config.software.noctalia_greeter = true;
        let report = mock_pacman(&config).unwrap();
        assert!(report.checks.iter().any(|item| {
            item.name == "noctalia-greeter" && item.availability == Availability::Missing
        }));
        assert!(report.has_problems());
    }

    #[test]
    fn cosmic_and_noctalia_use_enabled_repository_lookup_for_greetd() {
        let mut config = InstallConfig::default();
        config.software.desktop_environments.push(Desktop::Cosmic);
        config.software.noctalia_greeter = true;
        let report = check_with(&config, |_target| {
            Ok(std::process::Output {
                status: std::process::ExitStatus::from_raw(0),
                stdout: b"Name : package\n".to_vec(),
                stderr: Vec::new(),
            })
        })
        .unwrap();
        let greetd = report
            .checks
            .iter()
            .find(|item| item.name == "greetd")
            .unwrap();
        let cosmic_greeter = report
            .checks
            .iter()
            .find(|item| item.name == "cosmic-greeter")
            .unwrap();
        assert_eq!(greetd.source, PackageSource::EnabledRepositories);
        assert_eq!(cosmic_greeter.source, PackageSource::ArtixGalaxy);
        let noctalia = report
            .checks
            .iter()
            .find(|item| item.name == "noctalia-greeter")
            .unwrap();
        assert_eq!(noctalia.source, PackageSource::ArchExtra);
    }

    #[test]
    fn selected_user_service_packages_are_included_in_availability_checks() {
        let mut config = InstallConfig::default();
        config.system.user_services = UserServices::Turnstile;
        let report = mock_pacman(&config).unwrap();
        assert!(report.checks.iter().any(|item| item.name == "turnstile"));
        assert!(
            report
                .checks
                .iter()
                .any(|item| item.name == "turnstile-dinit")
        );
    }

    #[test]
    fn artix_theme_packages_are_checked_and_presets_use_galaxy() {
        let mut config = InstallConfig::default();
        config.software.desktop_environments.push(Desktop::Plasma);
        config.software.artix_theme = true;
        let report = mock_pacman(&config).unwrap();
        for name in [
            "artix-backgrounds",
            "artix-desktop-presets",
            "artix-qt-presets",
            "artix-plasma-splash",
            "artix-sddm-theme",
        ] {
            assert!(
                report.checks.iter().any(|item| item.name == name),
                "{name} should be checked"
            );
        }
        assert_eq!(
            repository_target("artix-qt-presets", package_source("artix-qt-presets")),
            "galaxy/artix-qt-presets"
        );
        assert_eq!(package_source("artix-backgrounds"), PackageSource::Artix);

        config.software.artix_theme = false;
        let report = mock_pacman(&config).unwrap();
        assert!(
            !report
                .checks
                .iter()
                .any(|item| item.name.starts_with("artix-"))
        );
    }

    #[test]
    fn missing_optional_audio_service_packages_are_deferred() {
        let mut config = InstallConfig::default();
        config.software.desktop_environments.push(Desktop::Cosmalia);
        let report = mock_pacman(&config).unwrap();
        assert!(report.checks.iter().any(|item| {
            item.name == "pipewire-dinit" && item.availability == Availability::Deferred
        }));
    }

    #[test]
    fn storage_and_bootloader_prerequisites_are_checked() {
        let mut config = InstallConfig::default();
        config.disk.root_filesystem = Filesystem::Btrfs;
        config.disk.encryption = true;
        config.software.bootloader = Bootloader::Limine;
        let report = mock_pacman(&config).unwrap();
        for expected in [
            "btrfs-progs",
            "cryptsetup",
            "dosfstools",
            "limine",
            "efibootmgr",
            "limine-mkinitcpio-hook",
        ] {
            assert!(
                report.checks.iter().any(|item| item.name == expected),
                "missing check for {expected}"
            );
        }
    }

    #[test]
    fn external_kernel_repositories_are_deferred_not_misreported_missing() {
        let mut config = InstallConfig::default();
        config.software.kernels = vec![Kernel::LinuxLqx];
        let report = mock_pacman(&config).unwrap();
        assert!(report.checks.iter().any(|item| {
            item.name == "linux-lqx" && item.availability == Availability::Deferred
        }));
        assert!(report.checks.iter().any(|item| {
            item.name == "linux-lqx-headers" && item.availability == Availability::Deferred
        }));
    }
}
