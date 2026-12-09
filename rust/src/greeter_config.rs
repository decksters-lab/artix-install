//! Guarded offline Noctalia Greeter configuration for the installed target.
//!
//! The writer merges the Noctalia command into greetd's default session while
//! retaining other TOML settings. An existing file is backed up before the
//! atomic replacement. PAM and init-system activation are deliberately handled
//! by their own distribution-specific stages.
use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::{FileTypeExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, bail};
use toml::{Value, map::Map};

use crate::config::{Filesystem, FirmwareMode, InstallConfig, Partitioning, SwapMode};

const TARGET: &str = "/mnt";
const GREETD_CONFIG: &str = "/mnt/etc/greetd/config.toml";

pub fn configure_greeter(config: &InstallConfig) -> Result<String> {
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
        bail!("greeter configuration requires effective UID 0");
    }
    if config.disk.partitioning != Partitioning::Automatic
        || config.system.firmware != FirmwareMode::Uefi
        || config.disk.root_filesystem != Filesystem::Ext4
        || config.disk.encryption
        || config.disk.swap.mode == SwapMode::Partition
    {
        bail!(
            "greeter configuration currently supports automatic, unencrypted UEFI/ext4 installs without a swap partition"
        );
    }

    verify_installed_target(config)?;

    let etc = Path::new(TARGET).join("etc");
    verify_real_directory(&etc)?;

    let command_path = find_target_executable(&[
        "/mnt/usr/bin/noctalia-greeter-session",
        "/mnt/usr/local/bin/noctalia-greeter-session",
    ])?;
    let helper_path = find_target_executable(&[
        "/mnt/usr/bin/noctalia-greeter-apply-appearance",
        "/mnt/usr/local/bin/noctalia-greeter-apply-appearance",
    ])?;

    let greetd_dir = etc.join("greetd");
    let config_path = Path::new(GREETD_CONFIG);
    ensure_regular_file_or_absent(config_path)?;

    let original = match fs::read_to_string(config_path) {
        Ok(contents) => Some(contents),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error).context("read existing greetd configuration"),
    };
    let (updated, greeter_user) =
        merge_greetd_config(original.as_deref(), &target_path(&command_path)?)?;
    verify_account_exists(&Path::new(TARGET).join("etc/passwd"), &greeter_user)?;
    ensure_real_directory(&greetd_dir)?;

    if original.as_deref() == Some(updated.as_str()) {
        // Still run the upstream setup helper: it is idempotent and ensures the
        // greeter state directory/files are initialized for the configured user.
        run_setup_helper(&helper_path, &greeter_user)?;
        return Ok(format!(
            "Noctalia Greeter is already configured in {GREETD_CONFIG}; its state setup was verified for account '{greeter_user}'. Greetd service activation remains a separate init-system stage."
        ));
    }

    let backup = if original.is_some() {
        Some(backup_file(config_path)?)
    } else {
        None
    };
    let mode =
        fs::metadata(config_path).map_or(0o644, |metadata| metadata.permissions().mode() & 0o777);
    atomic_write(config_path, updated.as_bytes(), mode)?;

    if let Err(error) = run_setup_helper(&helper_path, &greeter_user) {
        match original.as_deref() {
            Some(contents) => atomic_write(config_path, contents.as_bytes(), mode)
                .context("restore previous greetd configuration after Noctalia setup failed")?,
            None => fs::remove_file(config_path)
                .context("remove newly created greetd configuration after Noctalia setup failed")?,
        }
        if let Some(path) = backup {
            return Err(error).with_context(|| {
                format!(
                    "Noctalia state setup failed; previous greetd configuration was restored (backup: {})",
                    path.display()
                )
            });
        }
        return Err(error).context(
            "Noctalia state setup failed; newly created greetd configuration was removed",
        );
    }

    let backup_note = backup
        .map(|path| format!(" Previous configuration backed up to {}.", path.display()))
        .unwrap_or_default();
    Ok(format!(
        "Configured {GREETD_CONFIG} to launch Noctalia Greeter as account '{greeter_user}'. Other TOML settings were retained; comments and formatting may be normalized.{backup_note} Noctalia greeter state was initialized. Greetd service activation remains a separate init-system stage."
    ))
}

fn merge_greetd_config(existing: Option<&str>, command: &str) -> Result<(String, String)> {
    let mut document = match existing {
        Some(contents) => toml::from_str::<Value>(contents)
            .context("existing greetd config.toml is not valid TOML; refusing to replace it")?,
        None => Value::Table(Map::new()),
    };
    let root = document
        .as_table_mut()
        .context("greetd config.toml root must be a TOML table")?;
    let session = root
        .entry("default_session")
        .or_insert_with(|| Value::Table(Map::new()))
        .as_table_mut()
        .context("greetd [default_session] must be a TOML table")?;
    let greeter_user = match session.get("user") {
        Some(value) => value
            .as_str()
            .context("greetd [default_session].user must be a string")?
            .to_owned(),
        None => "greeter".to_owned(),
    };
    if greeter_user.is_empty()
        || greeter_user
            .chars()
            .any(|ch| matches!(ch, '\n' | '\r' | '\0'))
    {
        bail!("greetd greeter account name is empty or contains invalid characters");
    }
    session.insert("command".into(), Value::String(command.to_owned()));
    session.insert("user".into(), Value::String(greeter_user.clone()));
    let rendered = toml::to_string_pretty(&document).context("serialize merged greetd TOML")?;
    Ok((rendered, greeter_user))
}

fn target_path(path: &Path) -> Result<String> {
    path.strip_prefix(TARGET)
        .context("Noctalia executable path is outside the installed target")
        .map(|relative| format!("/{}", relative.display()))
}

fn find_target_executable(candidates: &[&str]) -> Result<PathBuf> {
    for candidate in candidates {
        let path = Path::new(candidate);
        match fs::metadata(path) {
            Ok(metadata) if metadata.is_file() && metadata.permissions().mode() & 0o111 != 0 => {
                return Ok(path.to_path_buf());
            }
            Ok(_) => continue,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("inspect {}", path.display()));
            }
        }
    }
    bail!(
        "required Noctalia executable is missing from the target; install noctalia-greeter before configuring it (checked: {})",
        candidates.join(", ")
    )
}

fn verify_account_exists(passwd: &Path, username: &str) -> Result<()> {
    let contents = fs::read_to_string(passwd).context("read installed /etc/passwd")?;
    if contents
        .lines()
        .filter_map(|line| line.split(':').next())
        .any(|name| name == username)
    {
        Ok(())
    } else {
        bail!(
            "greetd greeter account '{username}' does not exist in the installed target; refusing to write the configuration"
        )
    }
}

fn run_setup_helper(helper: &Path, greeter_user: &str) -> Result<()> {
    let inside_path = target_path(helper)?;
    let output = Command::new("chroot")
        .arg(TARGET)
        .arg("/usr/bin/env")
        .arg(format!("GREETER_USER={greeter_user}"))
        .arg(&inside_path)
        .arg("--setup-system")
        .output()
        .context("run noctalia-greeter-apply-appearance --setup-system inside the target")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let detail = match (stderr.trim().is_empty(), stdout.trim().is_empty()) {
            (false, false) => format!("{}\n{}", stderr.trim(), stdout.trim()),
            (false, true) => stderr.trim().to_owned(),
            (true, false) => stdout.trim().to_owned(),
            (true, true) => "no diagnostic output".to_owned(),
        };
        bail!(
            "Noctalia greeter state setup failed (status {}): {detail}",
            output.status
        );
    }
    Ok(())
}

pub(crate) fn verify_installed_target(config: &InstallConfig) -> Result<()> {
    let disk = config
        .disk
        .target
        .as_deref()
        .context("select a target disk before configuring the greeter")?;
    let table = Command::new("sfdisk")
        .arg("--dump")
        .arg(disk)
        .output()
        .context("sfdisk is required to verify the installed target")?;
    if !table.status.success() {
        bail!("could not read the configured target partition table");
    }
    let table =
        String::from_utf8(table.stdout).context("sfdisk returned non-UTF-8 partition data")?;
    if table
        .lines()
        .find_map(|line| line.trim().strip_prefix("label:"))
        .map(str::trim)
        != Some("gpt")
    {
        bail!("configured target does not have the expected GPT partition table");
    }
    let partitions: Vec<PathBuf> = table
        .lines()
        .filter(|line| line.trim_start().starts_with("/dev/"))
        .filter_map(|line| {
            line.split_once(':')
                .map(|(path, _)| PathBuf::from(path.trim()))
        })
        .collect();
    if partitions.len() != 2 {
        bail!(
            "configured target has {} partitions; expected exactly two",
            partitions.len()
        );
    }
    let efi = fs::canonicalize(&partitions[0]).context("resolve target EFI partition")?;
    let root = fs::canonicalize(&partitions[1]).context("resolve target root partition")?;
    for (device, label) in [(&efi, "EFI"), (&root, "root")] {
        if !fs::metadata(device)
            .with_context(|| format!("inspect {label} partition {}", device.display()))?
            .file_type()
            .is_block_device()
        {
            bail!(
                "{label} partition {} is not a block device",
                device.display()
            );
        }
    }
    verify_mount("/mnt", &root)?;
    verify_mount("/mnt/boot", &efi)?;
    let etc = Path::new(TARGET).join("etc");
    verify_real_directory(&etc)?;
    if !etc.join("fstab").is_file() || !etc.join("hostname").is_file() {
        bail!("run --generate-fstab and --configure-system before configuring the greeter");
    }
    Ok(())
}

fn verify_mount(mountpoint: &str, expected: &Path) -> Result<()> {
    let output = Command::new("findmnt")
        .args([
            "--noheadings",
            "--raw",
            "--output",
            "SOURCE",
            "--target",
            mountpoint,
        ])
        .output()
        .with_context(|| format!("findmnt is required to verify {mountpoint}"))?;
    if !output.status.success() {
        bail!("{mountpoint} is not mounted");
    }
    let source = String::from_utf8(output.stdout).context("findmnt returned non-UTF-8 source")?;
    let actual = fs::canonicalize(source.trim())
        .with_context(|| format!("resolve mounted source for {mountpoint}"))?;
    if actual != expected {
        bail!(
            "{mountpoint} is mounted from {}, not the expected {}",
            actual.display(),
            expected.display()
        );
    }
    Ok(())
}

fn verify_real_directory(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("inspect directory {}", path.display()))?;
    if !metadata.file_type().is_dir() {
        bail!("{} is not a real directory", path.display());
    }
    Ok(())
}

fn ensure_real_directory(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_dir() => Ok(()),
        Ok(_) => bail!("{} exists but is not a real directory", path.display()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir(path).with_context(|| format!("create {}", path.display()))
        }
        Err(error) => Err(error).with_context(|| format!("inspect {}", path.display())),
    }
}

fn ensure_regular_file_or_absent(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(()),
        Ok(_) => bail!(
            "{} exists but is not a regular file; refusing to replace it",
            path.display()
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("inspect {}", path.display())),
    }
}

fn backup_file(path: &Path) -> Result<PathBuf> {
    let parent = path
        .parent()
        .context("greetd config has no parent directory")?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .context("system clock is before Unix epoch")?
        .as_nanos();
    let backup = parent.join(format!(
        "config.toml.agsi-backup-{stamp}-{}",
        std::process::id()
    ));
    let contents = fs::read(path).context("read original greetd config for backup")?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&backup)
        .with_context(|| format!("create backup {}", backup.display()))?;
    output
        .write_all(&contents)
        .context("write original greetd config backup")?;
    output.sync_all().context("sync greetd config backup")?;
    fs::File::open(parent)?
        .sync_all()
        .context("sync greetd config backup directory")?;
    Ok(backup)
}

fn atomic_write(path: &Path, contents: &[u8], mode: u32) -> Result<()> {
    let parent = path.parent().context("configuration path has no parent")?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .context("system clock is before Unix epoch")?
        .as_nanos();
    let temporary = parent.join(format!(
        ".agsi-config.toml-{}-{stamp}.tmp",
        std::process::id()
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&temporary)
        .with_context(|| format!("create temporary configuration {}", temporary.display()))?;
    if let Err(error) = (|| -> Result<()> {
        file.write_all(contents)
            .context("write temporary greetd configuration")?;
        file.sync_all()
            .context("sync temporary greetd configuration")?;
        fs::rename(&temporary, path).with_context(|| format!("install {}", path.display()))?;
        fs::File::open(parent)?
            .sync_all()
            .context("sync greetd configuration directory")?;
        Ok(())
    })() {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    Ok(())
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

    #[test]
    fn creates_minimal_default_session_when_config_is_missing() {
        let (rendered, user) =
            merge_greetd_config(None, "/usr/bin/noctalia-greeter-session").unwrap();
        let parsed: Value = toml::from_str(&rendered).unwrap();
        let session = parsed["default_session"].as_table().unwrap();
        assert_eq!(user, "greeter");
        assert_eq!(
            session["command"].as_str(),
            Some("/usr/bin/noctalia-greeter-session")
        );
        assert_eq!(session["user"].as_str(), Some("greeter"));
    }

    #[test]
    fn updates_cosmic_greetd_command_and_preserves_other_settings() {
        let original = r#"
[terminal]
vt = 1

[default_session]
command = "cosmic-greeter"
user = "cosmic-greeter"

[initial_session]
command = "cosmic-session"
user = "alice"
"#;
        let (rendered, user) =
            merge_greetd_config(Some(original), "/usr/bin/noctalia-greeter-session").unwrap();
        let parsed: Value = toml::from_str(&rendered).unwrap();
        assert_eq!(user, "cosmic-greeter");
        assert_eq!(parsed["terminal"]["vt"].as_integer(), Some(1));
        assert_eq!(
            parsed["initial_session"]["command"].as_str(),
            Some("cosmic-session")
        );
        assert_eq!(
            parsed["default_session"]["command"].as_str(),
            Some("/usr/bin/noctalia-greeter-session")
        );
        assert_eq!(
            parsed["default_session"]["user"].as_str(),
            Some("cosmic-greeter")
        );
    }

    #[test]
    fn rejects_invalid_toml_and_wrong_default_session_shape() {
        assert!(
            merge_greetd_config(
                Some("[default_session\n"),
                "/usr/bin/noctalia-greeter-session"
            )
            .is_err()
        );
        assert!(
            merge_greetd_config(
                Some("default_session = 'not a table'"),
                "/usr/bin/noctalia-greeter-session"
            )
            .is_err()
        );
    }

    #[test]
    fn rejects_non_string_greeter_user() {
        assert!(
            merge_greetd_config(
                Some("[default_session]\nuser = 42\n"),
                "/usr/bin/noctalia-greeter-session"
            )
            .is_err()
        );
    }
}
