//! Where noctalia-greeter can be installed from.
//!
//! noctalia-greeter is not in the Artix repositories. It is published in Arch
//! [extra] or the CachyOS repository, and neither is enabled on the Artix live
//! environment, so the usual `pacman -Si` check against enabled sync databases
//! cannot answer "can this be installed?" there.
//!
//! This module answers it the way the Bash installer did: a repository that is
//! already enabled is trusted first, then the Arch and CachyOS mirror databases
//! are listed directly. The result is used twice: the read-only package check
//! asks before any destructive step runs, and the install-greeter stage asks
//! again right before it enables the repository inside the target.
//!
//! The network is reached only through the [`RepoProbe`] trait, so the
//! resolution rules are unit-tested with a fake probe.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use crate::config::InstallConfig;
use crate::package_check::{Availability, PackageCheckReport};

pub const PACKAGE: &str = "noctalia-greeter";
pub const EXTRA_DB_URL: &str = "https://geo.mirror.pkgbuild.com/extra/os/x86_64/extra.db";
pub const CACHYOS_DB_URL: &str = "https://mirror.cachyos.org/repo/x86_64/cachyos/cachyos.db";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GreeterRepo {
    Extra,
    Cachyos,
}

impl GreeterRepo {
    pub fn label(self) -> &'static str {
        match self {
            Self::Extra => "Arch [extra]",
            Self::Cachyos => "the CachyOS repository",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    /// `on_mirror` is false when an already-enabled local repository has it.
    Found { repo: GreeterRepo, on_mirror: bool },
    /// Every source was reachable and none has the package.
    NotFound,
    /// A mirror could not be read, so absence cannot be concluded.
    Unreachable,
}

pub trait RepoProbe {
    /// Does an already-enabled repository (`extra/<pkg>`, `cachyos/<pkg>`) have it?
    fn enabled_repository_has(&mut self, target: &str) -> bool;
    /// Package directory listing of a mirror sync database, or `None` if it
    /// could not be downloaded or read.
    fn mirror_listing(&mut self, url: &str) -> Option<String>;
}

/// True when a sync-database listing contains `name` as a package directory
/// (`name-<version>-<release>/`). A digit must follow the name, so
/// `noctalia-greeter-git` does not count as `noctalia-greeter`.
pub fn listing_has_package(listing: &str, name: &str) -> bool {
    let prefix = format!("{name}-");
    listing.lines().any(|line| {
        let line = line.trim();
        let line = line.strip_prefix("./").unwrap_or(line);
        let Some(directory) = line.strip_suffix('/') else {
            return false;
        };
        !directory.contains('/')
            && directory
                .strip_prefix(&prefix)
                .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
    })
}

pub fn resolve(probe: &mut dyn RepoProbe) -> Resolution {
    if probe.enabled_repository_has(&format!("extra/{PACKAGE}")) {
        return Resolution::Found {
            repo: GreeterRepo::Extra,
            on_mirror: false,
        };
    }
    if probe.enabled_repository_has(&format!("cachyos/{PACKAGE}")) {
        return Resolution::Found {
            repo: GreeterRepo::Cachyos,
            on_mirror: false,
        };
    }
    let mut unreachable = false;
    for (url, repo) in [
        (EXTRA_DB_URL, GreeterRepo::Extra),
        (CACHYOS_DB_URL, GreeterRepo::Cachyos),
    ] {
        match probe.mirror_listing(url) {
            Some(listing) if listing_has_package(&listing, PACKAGE) => {
                return Resolution::Found {
                    repo,
                    on_mirror: true,
                };
            }
            Some(_) => {}
            None => unreachable = true,
        }
    }
    if unreachable {
        Resolution::Unreachable
    } else {
        Resolution::NotFound
    }
}

/// Replace the generic local lookup result for noctalia-greeter with the
/// mirror-aware one. Only the live package check calls this; the plain
/// `check_with*` functions stay free of network access for unit tests.
pub fn refine_report(
    config: &InstallConfig,
    report: &mut PackageCheckReport,
    probe: &mut dyn RepoProbe,
) {
    if !config.software.noctalia_greeter {
        return;
    }
    let Some(check) = report.checks.iter_mut().find(|item| item.name == PACKAGE) else {
        return;
    };
    match resolve(probe) {
        Resolution::Found { repo, on_mirror } => {
            check.availability = Availability::Available;
            check.detail = if on_mirror {
                format!(
                    "Found in {} on its mirror. That repository is not enabled here; the install-greeter stage enables it inside the target and installs the package there.",
                    repo.label()
                )
            } else {
                format!(
                    "Found in {}, which is enabled on this system. The install-greeter stage enables it inside the target and installs the package there.",
                    repo.label()
                )
            };
        }
        Resolution::NotFound => {
            check.availability = Availability::Missing;
            check.detail = "Not found in Arch [extra] or the CachyOS repository (enabled databases and both mirrors were checked).".into();
        }
        Resolution::Unreachable => {
            check.availability = Availability::CouldNotCheck;
            check.detail = "Could not read the Arch or CachyOS mirror, so noctalia-greeter availability is unknown. Connect to the network and run the check again.".into();
        }
    }
}

/// Probe backed by `pacman -Si`, `curl` and `bsdtar`, as on the live ISO.
pub struct LiveProbe {
    pacman: PathBuf,
}

impl LiveProbe {
    pub fn new(pacman: &std::path::Path) -> Self {
        Self {
            pacman: pacman.to_path_buf(),
        }
    }
}

impl RepoProbe for LiveProbe {
    fn enabled_repository_has(&mut self, target: &str) -> bool {
        Command::new(&self.pacman)
            .arg("-Si")
            .arg(target)
            .output()
            .is_ok_and(|output| output.status.success())
    }

    fn mirror_listing(&mut self, url: &str) -> Option<String> {
        let download = Command::new("curl")
            .args(["-fsSL", "--max-time", "90", url])
            .output()
            .ok()?;
        if !download.status.success() || download.stdout.is_empty() {
            return None;
        }
        let mut list = Command::new("bsdtar")
            .args(["-tf", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut stdin = list.stdin.take()?;
        let writer = std::thread::spawn(move || {
            let _ = stdin.write_all(&download.stdout);
        });
        let output = list.wait_with_output().ok()?;
        let _ = writer.join();
        if !output.status.success() {
            return None;
        }
        String::from_utf8(output.stdout).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package_check::PackageCheck;
    use crate::packages::PackageSource;

    #[derive(Default)]
    struct FakeProbe {
        enabled: Vec<&'static str>,
        extra: Option<&'static str>,
        cachyos: Option<&'static str>,
        asked: Vec<String>,
    }

    impl RepoProbe for FakeProbe {
        fn enabled_repository_has(&mut self, target: &str) -> bool {
            self.asked.push(target.to_owned());
            self.enabled.contains(&target)
        }

        fn mirror_listing(&mut self, url: &str) -> Option<String> {
            self.asked.push(url.to_owned());
            match url {
                EXTRA_DB_URL => self.extra.map(str::to_owned),
                CACHYOS_DB_URL => self.cachyos.map(str::to_owned),
                _ => None,
            }
        }
    }

    const WITH_GREETER: &str = "./bash-5.3-1/\n./bash-5.3-1/desc\n./noctalia-greeter-0.4.2-1/\n./noctalia-greeter-0.4.2-1/desc\n";
    const WITHOUT_GREETER: &str =
        "./bash-5.3-1/\n./noctalia-greeter-git-0.4.2-1/\n./noctalia-shell-1.0-1/\n";

    #[test]
    fn listing_match_needs_a_version_after_the_name() {
        assert!(listing_has_package(WITH_GREETER, PACKAGE));
        assert!(!listing_has_package(WITHOUT_GREETER, PACKAGE));
        assert!(!listing_has_package("", PACKAGE));
    }

    #[test]
    fn listing_match_accepts_unprefixed_directory_entries_and_ignores_files() {
        assert!(listing_has_package("noctalia-greeter-1.0-1/\n", PACKAGE));
        assert!(!listing_has_package(
            "noctalia-greeter-1.0-1/desc\n",
            PACKAGE
        ));
        assert!(!listing_has_package(
            "other/noctalia-greeter-1.0-1/\n",
            PACKAGE
        ));
    }

    #[test]
    fn an_enabled_extra_repository_wins_without_touching_the_network() {
        let mut probe = FakeProbe {
            enabled: vec!["extra/noctalia-greeter", "cachyos/noctalia-greeter"],
            ..FakeProbe::default()
        };
        assert_eq!(
            resolve(&mut probe),
            Resolution::Found {
                repo: GreeterRepo::Extra,
                on_mirror: false
            }
        );
        assert_eq!(probe.asked, ["extra/noctalia-greeter"]);
    }

    #[test]
    fn an_enabled_cachyos_repository_is_used_when_extra_lacks_it() {
        let mut probe = FakeProbe {
            enabled: vec!["cachyos/noctalia-greeter"],
            ..FakeProbe::default()
        };
        assert_eq!(
            resolve(&mut probe),
            Resolution::Found {
                repo: GreeterRepo::Cachyos,
                on_mirror: false
            }
        );
    }

    #[test]
    fn mirrors_are_read_in_extra_then_cachyos_order() {
        let mut probe = FakeProbe {
            extra: Some(WITH_GREETER),
            cachyos: Some(WITH_GREETER),
            ..FakeProbe::default()
        };
        assert_eq!(
            resolve(&mut probe),
            Resolution::Found {
                repo: GreeterRepo::Extra,
                on_mirror: true
            }
        );
        assert!(!probe.asked.contains(&CACHYOS_DB_URL.to_owned()));

        let mut probe = FakeProbe {
            extra: Some(WITHOUT_GREETER),
            cachyos: Some(WITH_GREETER),
            ..FakeProbe::default()
        };
        assert_eq!(
            resolve(&mut probe),
            Resolution::Found {
                repo: GreeterRepo::Cachyos,
                on_mirror: true
            }
        );
    }

    #[test]
    fn absence_is_only_concluded_when_both_mirrors_were_readable() {
        let mut probe = FakeProbe {
            extra: Some(WITHOUT_GREETER),
            cachyos: Some(WITHOUT_GREETER),
            ..FakeProbe::default()
        };
        assert_eq!(resolve(&mut probe), Resolution::NotFound);

        let mut probe = FakeProbe {
            extra: Some(WITHOUT_GREETER),
            cachyos: None,
            ..FakeProbe::default()
        };
        assert_eq!(resolve(&mut probe), Resolution::Unreachable);

        let mut probe = FakeProbe::default();
        assert_eq!(resolve(&mut probe), Resolution::Unreachable);
    }

    #[test]
    fn a_reachable_mirror_with_the_package_beats_an_unreachable_one() {
        let mut probe = FakeProbe {
            extra: None,
            cachyos: Some(WITH_GREETER),
            ..FakeProbe::default()
        };
        assert_eq!(
            resolve(&mut probe),
            Resolution::Found {
                repo: GreeterRepo::Cachyos,
                on_mirror: true
            }
        );
    }

    fn report_with_greeter(availability: Availability) -> PackageCheckReport {
        PackageCheckReport {
            databases: Vec::new(),
            checks: vec![
                PackageCheck {
                    name: "greetd".into(),
                    source: PackageSource::EnabledRepositories,
                    availability: Availability::Available,
                    detail: "ok".into(),
                },
                PackageCheck {
                    name: PACKAGE.into(),
                    source: PackageSource::ArchExtra,
                    availability,
                    detail: "pacman said no".into(),
                },
            ],
        }
    }

    fn selected() -> InstallConfig {
        let mut config = InstallConfig::default();
        config.software.noctalia_greeter = true;
        config
    }

    fn greeter(report: &PackageCheckReport) -> &crate::package_check::PackageCheck {
        report
            .checks
            .iter()
            .find(|item| item.name == PACKAGE)
            .unwrap()
    }

    #[test]
    fn refining_turns_a_live_iso_miss_into_available_when_a_mirror_has_it() {
        let mut report = report_with_greeter(Availability::Missing);
        let mut probe = FakeProbe {
            extra: Some(WITH_GREETER),
            ..FakeProbe::default()
        };
        refine_report(&selected(), &mut report, &mut probe);
        assert_eq!(greeter(&report).availability, Availability::Available);
        assert!(greeter(&report).detail.contains("Arch [extra]"));
        assert!(greeter(&report).detail.contains("inside the target"));
        assert!(!report.has_problems());
    }

    #[test]
    fn refining_reports_missing_and_unreachable_as_blocking_problems() {
        let mut report = report_with_greeter(Availability::Available);
        let mut probe = FakeProbe {
            extra: Some(WITHOUT_GREETER),
            cachyos: Some(WITHOUT_GREETER),
            ..FakeProbe::default()
        };
        refine_report(&selected(), &mut report, &mut probe);
        assert_eq!(greeter(&report).availability, Availability::Missing);
        assert!(report.has_problems());

        let mut report = report_with_greeter(Availability::Available);
        refine_report(&selected(), &mut report, &mut FakeProbe::default());
        assert_eq!(greeter(&report).availability, Availability::CouldNotCheck);
        assert!(report.has_problems());
    }

    #[test]
    fn refining_does_nothing_unless_the_greeter_is_selected() {
        let mut report = report_with_greeter(Availability::Missing);
        let mut probe = FakeProbe {
            extra: Some(WITH_GREETER),
            ..FakeProbe::default()
        };
        refine_report(&InstallConfig::default(), &mut report, &mut probe);
        assert_eq!(greeter(&report).availability, Availability::Missing);
        assert!(probe.asked.is_empty());
    }
}
