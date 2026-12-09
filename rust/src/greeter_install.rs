//! Install noctalia-greeter into the target system.
//!
//! noctalia-greeter lives in Arch [extra] or the CachyOS repository, not in the
//! Artix repositories, so basestrap cannot install it on the live ISO. Like the
//! Bash installer, this stage enables the needed repository inside the target's
//! own pacman configuration and installs the package from within the target.
//!
//! The pacman.conf edits are pure functions with unit tests. The commands that
//! run `artix-chroot` need a real mounted target and are exercised by a VM run.
//! Any pacman.conf change that does not finish is rolled back to the original.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::config::{Filesystem, FirmwareMode, InstallConfig, Partitioning, SwapMode};
use crate::greeter_source::{self, LiveProbe, Resolution};

const PACMAN_CONF: &str = "/mnt/etc/pacman.conf";
const PACMAN_CONF_BACKUP: &str = "/mnt/etc/pacman.conf.agsi-backup";
const CACHYOS_SERVER: &str = "https://mirror.cachyos.org/repo/x86_64/cachyos";
const GREETER_USER: &str = "greeter";

pub fn has_repo_section(conf: &str, repo: &str) -> bool {
    let header = format!("[{repo}]");
    conf.lines().any(|line| line.trim() == header)
}

fn with_trailing_newline(conf: &str) -> String {
    if conf.ends_with('\n') {
        conf.to_owned()
    } else {
        format!("{conf}\n")
    }
}

/// pacman.conf with Arch [extra] appended, or unchanged if it already has it.
pub fn with_extra_repo(conf: &str) -> String {
    if has_repo_section(conf, "extra") {
        return conf.to_owned();
    }
    format!(
        "{}\n# Arch repos\n[extra]\nInclude = /etc/pacman.d/mirrorlist-arch\n",
        with_trailing_newline(conf)
    )
}

/// Temporary configuration used only to download cachyos-keyring and
/// cachyos-mirrorlist: signature checking is off because the keyring that
/// would verify them is not installed yet. Never left on the system.
pub fn cachyos_bootstrap_conf(conf: &str) -> String {
    let relaxed: Vec<&str> = conf
        .lines()
        .map(|line| {
            if line.trim_start().starts_with("SigLevel") {
                "SigLevel = Never"
            } else {
                line
            }
        })
        .collect();
    format!(
        "{}\n[cachyos]\nServer = {CACHYOS_SERVER}\n",
        with_trailing_newline(&relaxed.join("\n"))
    )
}

/// Final configuration: the original (with its signature policy) plus the
/// CachyOS repository using the mirrorlist the keyring step installed.
pub fn cachyos_final_conf(conf: &str) -> String {
    format!(
        "{}\n[cachyos]\nInclude = /etc/pacman.d/cachyos-mirrorlist\n",
        with_trailing_newline(conf)
    )
}

pub fn install_greeter(config: &InstallConfig) -> Result<String> {
    config.validate().map_err(|issues| {
        anyhow::anyhow!(
            "configuration validation failed:\n- {}",
            issues.join("\n- ")
        )
    })?;
    if !config.software.noctalia_greeter {
        bail!("Noctalia Greeter is not selected; no target files were changed");
    }
    if effective_uid()? != 0 {
        bail!("installing the greeter requires effective UID 0");
    }
    if config.disk.partitioning != Partitioning::Automatic
        || config.system.firmware != FirmwareMode::Uefi
        || config.disk.root_filesystem != Filesystem::Ext4
        || config.disk.encryption
        || config.disk.swap.mode == SwapMode::Partition
    {
        bail!(
            "greeter installation currently supports automatic, unencrypted UEFI/ext4 installs without a swap partition"
        );
    }
    crate::greeter_config::verify_installed_target(config)?;

    let repo = match greeter_source::resolve(&mut LiveProbe::new(Path::new("pacman"))) {
        Resolution::Found { repo, .. } => repo,
        Resolution::NotFound => bail!(
            "noctalia-greeter was not found in Arch [extra] or the CachyOS repository; no target files were changed"
        ),
        Resolution::Unreachable => bail!(
            "could not read the Arch or CachyOS mirror to locate noctalia-greeter; connect to the network and retry. No target files were changed"
        ),
    };

    let original =
        fs::read_to_string(PACMAN_CONF).with_context(|| format!("read {PACMAN_CONF}"))?;
    match repo {
        greeter_source::GreeterRepo::Extra => enable_extra(&original)?,
        greeter_source::GreeterRepo::Cachyos => enable_cachyos(&original)?,
    }

    chroot(&["pacman", "-S", "--noconfirm", greeter_source::PACKAGE])?;
    chroot(&["pacman", "-Q", greeter_source::PACKAGE])
        .context("noctalia-greeter is not installed in the target after pacman finished")?;

    // greetd normally creates the account; create it here if it did not.
    if !chroot_succeeds(&["id", GREETER_USER])? {
        chroot(&[
            "useradd",
            "-r",
            "-M",
            "-G",
            "video,input",
            "-s",
            "/bin/false",
            GREETER_USER,
        ])?;
    }

    Ok(format!(
        "Installed noctalia-greeter from {} inside the target. Run --configure-greeter next.",
        repo.label()
    ))
}

fn enable_extra(original: &str) -> Result<()> {
    if has_repo_section(original, "extra") {
        return chroot(&["pacman", "-Sy", "--noconfirm"]);
    }
    backup_pacman_conf(original)?;
    chroot(&[
        "pacman",
        "-S",
        "--noconfirm",
        "--needed",
        "artix-archlinux-support",
    ])?;
    write_pacman_conf(&with_extra_repo(original))?;
    let result = chroot(&["pacman-key", "--populate", "archlinux"])
        .and_then(|()| chroot(&["pacman", "-Sy", "--noconfirm"]));
    if result.is_err() {
        let _ = write_pacman_conf(original);
    }
    result.context("enable Arch [extra] in the target; pacman.conf was restored")
}

fn enable_cachyos(original: &str) -> Result<()> {
    if has_repo_section(original, "cachyos") {
        return chroot(&["pacman", "-Sy", "--noconfirm"]);
    }
    backup_pacman_conf(original)?;
    write_pacman_conf(&cachyos_bootstrap_conf(original))?;
    let bootstrap = chroot(&["pacman", "-Sy", "--noconfirm"]).and_then(|()| {
        chroot(&[
            "pacman",
            "-S",
            "--noconfirm",
            "cachyos-keyring",
            "cachyos-mirrorlist",
        ])
    });
    if let Err(error) = bootstrap {
        write_pacman_conf(original)?;
        return Err(error).context("CachyOS keyring bootstrap failed; pacman.conf was restored");
    }
    write_pacman_conf(&cachyos_final_conf(original))?;
    let finish = chroot(&["pacman-key", "--populate", "cachyos"])
        .and_then(|()| chroot(&["pacman", "-Sy", "--noconfirm"]));
    if finish.is_err() {
        let _ = write_pacman_conf(original);
    }
    finish.context("enable the CachyOS repository in the target; pacman.conf was restored")
}

fn chroot(args: &[&str]) -> Result<()> {
    let status = Command::new("artix-chroot")
        .arg("/mnt")
        .args(args)
        .status()
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                anyhow::anyhow!(
                    "artix-chroot is not installed; run this from the Artix live environment"
                )
            } else {
                anyhow::Error::new(error).context("run artix-chroot")
            }
        })?;
    if !status.success() {
        bail!(
            "`artix-chroot /mnt {}` exited with {status}",
            args.join(" ")
        );
    }
    Ok(())
}

fn chroot_succeeds(args: &[&str]) -> Result<bool> {
    let status = Command::new("artix-chroot")
        .arg("/mnt")
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .context("run artix-chroot")?;
    Ok(status.success())
}

/// Keep the first original once; later runs must not overwrite it.
fn backup_pacman_conf(original: &str) -> Result<()> {
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(PACMAN_CONF_BACKUP)
    {
        Ok(mut file) => {
            file.write_all(original.as_bytes())
                .with_context(|| format!("write {PACMAN_CONF_BACKUP}"))?;
            file.sync_all()
                .with_context(|| format!("sync {PACMAN_CONF_BACKUP}"))
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error).with_context(|| format!("create {PACMAN_CONF_BACKUP}")),
    }
}

fn write_pacman_conf(contents: &str) -> Result<()> {
    let path = Path::new(PACMAN_CONF);
    let parent = path
        .parent()
        .context("pacman.conf has no parent directory")?;
    let temporary = parent.join(format!(".agsi-pacman.conf-{}.tmp", std::process::id()));
    let result = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o644)
            .open(&temporary)
            .with_context(|| format!("create {}", temporary.display()))?;
        file.write_all(contents.as_bytes())
            .context("write temporary pacman.conf")?;
        file.sync_all().context("sync temporary pacman.conf")?;
        fs::rename(&temporary, path).with_context(|| format!("install {PACMAN_CONF}"))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn effective_uid() -> Result<u32> {
    let status = fs::read_to_string("/proc/self/status")
        .context("read /proc/self/status to verify effective UID")?;
    status
        .lines()
        .find(|line| line.starts_with("Uid:"))
        .and_then(|line| line.split_whitespace().nth(2))
        .context("effective UID is missing from /proc/self/status")?
        .parse::<u32>()
        .context("effective UID is not numeric")
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONF: &str = "[options]\nSigLevel = Required DatabaseOptional\nArchitecture = auto\n\n[system]\nInclude = /etc/pacman.d/mirrorlist\n";

    #[test]
    fn repo_sections_are_matched_exactly() {
        assert!(has_repo_section(CONF, "system"));
        assert!(!has_repo_section(CONF, "extra"));
        assert!(!has_repo_section("#[extra]\n", "extra"));
        assert!(has_repo_section("  [extra]  \n", "extra"));
    }

    #[test]
    fn extra_is_appended_once_with_the_arch_mirrorlist() {
        let enabled = with_extra_repo(CONF);
        assert!(enabled.starts_with(CONF));
        assert!(
            enabled.ends_with("\n# Arch repos\n[extra]\nInclude = /etc/pacman.d/mirrorlist-arch\n")
        );
        assert_eq!(with_extra_repo(&enabled), enabled);
        assert_eq!(enabled.matches("[extra]").count(), 1);
    }

    #[test]
    fn extra_is_appended_correctly_when_the_file_lacks_a_final_newline() {
        let enabled = with_extra_repo("[options]\nArchitecture = auto");
        assert!(enabled.contains("Architecture = auto\n\n# Arch repos\n[extra]\n"));
    }

    #[test]
    fn cachyos_bootstrap_disables_every_siglevel_and_adds_the_server() {
        let conf =
            format!("{CONF}\n[world]\nSigLevel = Optional\nInclude = /etc/pacman.d/mirrorlist\n");
        let bootstrap = cachyos_bootstrap_conf(&conf);
        assert_eq!(bootstrap.matches("SigLevel = Never").count(), 2);
        assert!(!bootstrap.contains("Required DatabaseOptional"));
        assert!(!bootstrap.contains("SigLevel = Optional"));
        assert!(
            bootstrap.ends_with(
                "\n[cachyos]\nServer = https://mirror.cachyos.org/repo/x86_64/cachyos\n"
            )
        );
        assert!(bootstrap.contains("Architecture = auto"));
    }

    #[test]
    fn cachyos_final_keeps_the_original_signature_policy_and_uses_the_mirrorlist() {
        let fin = cachyos_final_conf(CONF);
        assert!(fin.starts_with(CONF));
        assert!(fin.contains("SigLevel = Required DatabaseOptional"));
        assert!(!fin.contains("SigLevel = Never"));
        assert!(fin.ends_with("\n[cachyos]\nInclude = /etc/pacman.d/cachyos-mirrorlist\n"));
        assert!(!fin.contains("Server ="));
    }

    #[test]
    fn commented_siglevel_lines_are_left_alone() {
        let bootstrap = cachyos_bootstrap_conf("#SigLevel = Never\nSigLevel = Required\n");
        assert!(bootstrap.starts_with("#SigLevel = Never\nSigLevel = Never\n"));
    }
}
