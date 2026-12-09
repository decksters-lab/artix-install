mod app;
mod base_install;
mod bootloader;
mod config;
mod discovery;
mod greeter_config;
mod greeter_install;
mod greeter_source;
mod guided;
mod package_check;
mod packages;
mod partition;
mod plan;
mod preflight;
mod service_config;
mod storage;
mod system_config;
mod theme;
mod tui;
mod user_config;
mod verify_install;

use std::{fs, io::IsTerminal, path::PathBuf, process::ExitCode};

use anyhow::{Context, Result, bail};
use clap::Parser;
use config::InstallConfig;

#[derive(Debug, Parser)]
#[command(
    name = "agsi",
    version,
    about = "Artix Granular System Installer — an interactive Artix Linux installer"
)]
struct Args {
    /// Load an installation profile from a TOML file.
    #[arg(short, long, value_name = "FILE")]
    config: Option<PathBuf>,
    /// Print the planned actions and exit. This never runs system commands.
    #[arg(long, alias = "dry-run")]
    plan: bool,
    /// Validate the configuration and exit.
    #[arg(long)]
    validate: bool,
    /// Print read-only hardware and block-device discovery, then exit.
    #[arg(long)]
    hardware: bool,
    /// Check the live environment and selected configuration without changing the host.
    #[arg(long)]
    preflight: bool,
    /// Destructively write an automatic partition table (requires --config and --confirm-target).
    #[arg(
        long,
        requires = "config",
        conflicts_with_all = [
            "plan",
            "validate",
            "hardware",
            "preflight",
            "check_packages",
            "write_default",
            "format_root", "prepare_efi", "mount_target", "generate_fstab", "install_base"
        ]
    )]
    apply_partition_table: bool,
    /// Exact target path confirmation required by --apply-partition-table.
    #[arg(long, value_name = "DEVICE", requires = "apply_partition_table")]
    confirm_target: Option<String>,
    /// Format the automatically planned root partition as ext4 (destructive; requires --confirm-partition).
    #[arg(
        long,
        requires = "config",
        conflicts_with_all = [
            "plan",
            "validate",
            "hardware",
            "preflight",
            "check_packages",
            "write_default",
            "apply_partition_table",
            "prepare_efi", "mount_target", "generate_fstab", "install_base"
        ]
    )]
    format_root: bool,
    /// Exact root partition path confirmation required by --format-root.
    #[arg(long, value_name = "PARTITION", requires = "format_root")]
    confirm_partition: Option<String>,
    /// Prepare the automatic UEFI EFI System Partition; blank partitions are formatted, existing FAT is preserved.
    #[arg(
        long,
        requires = "config",
        conflicts_with_all = [
            "plan", "validate", "hardware", "preflight", "check_packages",
            "write_default", "apply_partition_table", "format_root", "mount_target", "generate_fstab", "install_base"
        ]
    )]
    prepare_efi: bool,
    /// Exact EFI partition path confirmation required by --prepare-efi.
    #[arg(long, value_name = "PARTITION", requires = "prepare_efi")]
    confirm_efi: Option<String>,
    /// Mount the verified automatic UEFI/ext4 target at /mnt (requires --confirm-mount).
    #[arg(
        long,
        requires = "config",
        conflicts_with_all = [
            "plan", "validate", "hardware", "preflight", "check_packages",
            "write_default", "apply_partition_table", "format_root", "prepare_efi", "generate_fstab", "install_base"
        ]
    )]
    mount_target: bool,
    /// Exact configured disk path confirmation required by --mount-target.
    #[arg(long, value_name = "DEVICE", requires = "mount_target")]
    confirm_mount: Option<String>,
    /// Generate a UUID-based /etc/fstab for the verified mounted target.
    #[arg(
        long,
        requires = "config",
        conflicts_with_all = [
            "plan", "validate", "hardware", "preflight", "check_packages",
            "write_default", "apply_partition_table", "format_root", "prepare_efi",
            "mount_target"
        ]
    )]
    generate_fstab: bool,
    /// Check planned packages against currently enabled pacman sync databases; does not refresh them.
    #[arg(long)]
    check_packages: bool,
    /// Install the verified base system to /mnt with basestrap (requires --confirm-install).
    #[arg(
        long,
        requires = "config",
        conflicts_with_all = [
            "plan", "validate", "hardware", "preflight", "check_packages",
            "write_default", "apply_partition_table", "format_root", "prepare_efi",
            "mount_target", "generate_fstab"
        ]
    )]
    install_base: bool,
    /// Exact configured whole-disk path confirmation required by --install-base.
    #[arg(long, value_name = "DEVICE", requires = "install_base")]
    confirm_install: Option<String>,
    /// Apply hostname, timezone, locale, and console keymap to the verified installed target.
    #[arg(
        long,
        requires = "config",
        conflicts_with_all = [
            "plan", "validate", "hardware", "preflight", "check_packages", "write_default",
            "apply_partition_table", "format_root", "prepare_efi", "mount_target",
            "generate_fstab", "install_base"
        ]
    )]
    configure_system: bool,
    /// Create the configured target user and set its password interactively.
    #[arg(
        long,
        requires = "config",
        conflicts_with_all = [
            "plan", "validate", "hardware", "preflight", "check_packages", "write_default",
            "apply_partition_table", "format_root", "prepare_efi", "mount_target",
            "generate_fstab", "install_base", "configure_system"
        ]
    )]
    configure_user: bool,
    /// Enable selected Dinit services in the installed target.
    #[arg(
        long,
        requires = "config",
        conflicts_with_all = [
            "plan", "validate", "hardware", "preflight", "check_packages", "write_default",
            "apply_partition_table", "format_root", "prepare_efi", "mount_target",
            "generate_fstab", "install_base", "configure_system", "configure_user"
        ]
    )]
    configure_services: bool,
    /// Configure the installed target's greetd default session for Noctalia Greeter.
    #[arg(
        long,
        requires = "config",
        conflicts_with_all = [
            "plan", "validate", "hardware", "preflight", "check_packages", "write_default",
            "apply_partition_table", "format_root", "prepare_efi", "mount_target",
            "generate_fstab", "install_base", "configure_system", "configure_user",
            "configure_services", "install_bootloader"
        ]
    )]
    configure_greeter: bool,
    /// Enable Arch [extra] or CachyOS inside the target and install noctalia-greeter there.
    #[arg(
        long,
        requires = "config",
        conflicts_with_all = [
            "plan", "validate", "hardware", "preflight", "check_packages", "write_default",
            "apply_partition_table", "format_root", "prepare_efi", "mount_target",
            "generate_fstab", "install_base", "configure_system", "configure_user",
            "configure_services", "configure_greeter", "install_bootloader", "verify_install",
            "guided_install"
        ]
    )]
    install_greeter: bool,
    /// Install and configure GRUB for the verified UEFI target.
    #[arg(
        long,
        requires = "config",
        conflicts_with_all = [
            "plan", "validate", "hardware", "preflight", "check_packages", "write_default",
            "apply_partition_table", "format_root", "prepare_efi", "mount_target",
            "generate_fstab", "install_base", "configure_system", "configure_user",
            "configure_services"
        ]
    )]
    install_bootloader: bool,
    /// Perform read-only verification of the installed target.
    #[arg(
        long,
        requires = "config",
        conflicts_with_all = [
            "plan", "validate", "hardware", "preflight", "check_packages", "write_default",
            "apply_partition_table", "format_root", "prepare_efi", "mount_target",
            "generate_fstab", "install_base", "configure_system", "configure_user",
            "configure_services", "install_bootloader"
        ]
    )]
    verify_install: bool,
    /// Run every supported stage in order on the configured disk (requires --confirm-guided).
    #[arg(
        long,
        requires = "config",
        conflicts_with_all = [
            "plan", "validate", "hardware", "preflight", "check_packages", "write_default",
            "apply_partition_table", "format_root", "prepare_efi", "mount_target",
            "generate_fstab", "install_base", "configure_system", "configure_user",
            "configure_services", "configure_greeter", "install_bootloader", "verify_install"
        ]
    )]
    guided_install: bool,
    /// Exact configured whole-disk path confirmation required by --guided-install.
    #[arg(long, value_name = "DEVICE", requires = "guided_install")]
    confirm_guided: Option<String>,
    /// Continue --guided-install at STAGE instead of the beginning; earlier stages are not repeated.
    #[arg(long, value_name = "STAGE", requires = "guided_install")]
    resume_from: Option<String>,
    /// Write the default configuration to FILE and exit.
    #[arg(long, value_name = "FILE")]
    write_default: Option<PathBuf>,
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let args = Args::parse();
    if args.hardware {
        println!("{}", discovery::discover().report());
        return Ok(());
    }
    if let Some(path) = args.write_default {
        let contents = toml::to_string_pretty(&InstallConfig::default())
            .context("serialize default configuration")?;
        fs::write(&path, contents)
            .with_context(|| format!("write default configuration to {}", path.display()))?;
        println!("Wrote {}", path.display());
        return Ok(());
    }
    let has_explicit_config = args.config.is_some();
    let config = match args.config {
        Some(path) => {
            let source = fs::read_to_string(&path)
                .with_context(|| format!("read configuration {}", path.display()))?;
            toml::from_str::<InstallConfig>(&source)
                .with_context(|| format!("parse configuration {}", path.display()))?
        }
        None => InstallConfig::default(),
    };
    if args.guided_install {
        if !has_explicit_config {
            bail!("--guided-install requires an explicit --config file");
        }
        let confirmation = args.confirm_guided.as_deref().context(
            "--guided-install requires --confirm-guided with the exact configured disk path",
        )?;
        let resume_from = match args.resume_from.as_deref() {
            Some(name) => Some(guided::Stage::from_name(name).with_context(|| {
                format!(
                    "unknown stage `{name}`; valid stages: {}",
                    guided::stage_names()
                )
            })?),
            None => None,
        };
        guided::run_guided(
            &config,
            confirmation,
            resume_from,
            &mut guided::LiveRunner,
            &mut std::io::stdout(),
        )?;
        return Ok(());
    }
    if args.configure_system {
        if !has_explicit_config {
            bail!("--configure-system requires an explicit --config file");
        }
        let result = system_config::configure_system(&config)?;
        println!("{result}");
        return Ok(());
    }
    if args.configure_user {
        if !has_explicit_config {
            bail!("--configure-user requires an explicit --config file");
        }
        let result = user_config::configure_user(&config)?;
        println!("{result}");
        return Ok(());
    }
    if args.configure_services {
        if !has_explicit_config {
            bail!("--configure-services requires an explicit --config file");
        }
        let result = service_config::configure_services(&config)?;
        println!("{result}");
        return Ok(());
    }
    if args.install_greeter {
        if !has_explicit_config {
            bail!("--install-greeter requires an explicit --config file");
        }
        let result = greeter_install::install_greeter(&config)?;
        println!("{result}");
        return Ok(());
    }
    if args.configure_greeter {
        if !has_explicit_config {
            bail!("--configure-greeter requires an explicit --config file");
        }
        let result = greeter_config::configure_greeter(&config)?;
        println!("{result}");
        return Ok(());
    }
    if args.install_bootloader {
        if !has_explicit_config {
            bail!("--install-bootloader requires an explicit --config file");
        }
        let result = bootloader::install_grub_uefi(&config)?;
        println!("{result}");
        return Ok(());
    }
    if args.verify_install {
        if !has_explicit_config {
            bail!("--verify-install requires an explicit --config file");
        }
        let result = verify_install::verify_installation(&config)?;
        println!("{result}");
        return Ok(());
    }
    if args.preflight {
        let hardware = discovery::discover();
        let report = preflight::run(&config, &hardware);
        print!("{}", report.render());
        if !report.is_ready() {
            bail!("live environment preflight failed");
        }
        return Ok(());
    }
    if args.apply_partition_table {
        if !has_explicit_config {
            bail!("--apply-partition-table requires an explicit --config file");
        }
        let confirmation = args
            .confirm_target
            .as_deref()
            .context("--apply-partition-table requires --confirm-target with the exact configured device path")?;
        let environment = discovery::discover();
        let report = preflight::run(&config, &environment);
        print!("{}", report.render());
        if !report.is_ready() {
            bail!("live environment preflight failed; partition table was not changed");
        }
        let result = storage::apply_automatic_partition_table(&config, confirmation)?;
        println!("{result}");
        return Ok(());
    }
    if args.format_root {
        if !has_explicit_config {
            bail!("--format-root requires an explicit --config file");
        }
        let confirmation = args.confirm_partition.as_deref().context(
            "--format-root requires --confirm-partition with the exact root partition path",
        )?;
        let environment = discovery::discover();
        let report = preflight::run(&config, &environment);
        print!("{}", report.render());
        if !report.is_ready() {
            bail!("live environment preflight failed; root filesystem was not formatted");
        }
        let result = storage::format_automatic_root(&config, confirmation)?;
        println!("{result}");
        return Ok(());
    }
    if args.confirm_target.is_some() {
        bail!("--confirm-target is only valid with --apply-partition-table");
    }
    if args.confirm_efi.is_some() && !args.prepare_efi {
        bail!("--confirm-efi is only valid with --prepare-efi");
    }
    if args.confirm_partition.is_some() {
        bail!("--confirm-partition is only valid with --format-root");
    }
    if args.confirm_mount.is_some() && !args.mount_target {
        bail!("--confirm-mount is only valid with --mount-target");
    }
    if args.prepare_efi {
        if !has_explicit_config {
            bail!("--prepare-efi requires an explicit --config file");
        }
        let confirmation = args
            .confirm_efi
            .as_deref()
            .context("--prepare-efi requires --confirm-efi with the exact EFI partition path")?;
        let environment = discovery::discover();
        let report = preflight::run(&config, &environment);
        print!("{}", report.render());
        if !report.is_ready() {
            bail!("live environment preflight failed; EFI partition was not changed");
        }
        let result = storage::prepare_automatic_efi(&config, confirmation)?;
        println!("{result}");
        return Ok(());
    }
    if args.mount_target {
        if !has_explicit_config {
            bail!("--mount-target requires an explicit --config file");
        }
        let confirmation = args.confirm_mount.as_deref().context(
            "--mount-target requires --confirm-mount with the exact configured disk path",
        )?;
        let environment = discovery::discover();
        let report = preflight::run(&config, &environment);
        print!("{}", report.render());
        if !report.is_ready() {
            bail!("live environment preflight failed; target was not mounted");
        }
        let result = storage::mount_automatic_target(&config, confirmation)?;
        println!("{result}");
        return Ok(());
    }
    if args.generate_fstab {
        if !has_explicit_config {
            bail!("--generate-fstab requires an explicit --config file");
        }
        // The target is expected to be mounted for this stage, so the ordinary
        // free-disk preflight would correctly flag it as busy. The fstab executor
        // instead verifies the exact mount sources and filesystem types itself.
        let result = storage::generate_automatic_fstab(&config)?;
        println!("{result}");
        return Ok(());
    }
    if args.install_base {
        if !has_explicit_config {
            bail!("--install-base requires an explicit --config file");
        }
        let confirmation = args.confirm_install.as_deref().context(
            "--install-base requires --confirm-install with the exact configured disk path",
        )?;
        let result = base_install::install_base(&config, confirmation)?;
        println!("{result}");
        return Ok(());
    }
    if args.confirm_install.is_some() {
        bail!("--confirm-install is only valid with --install-base");
    }
    if args.check_packages {
        config.validate().map_err(|issues| {
            anyhow::anyhow!(
                "configuration validation failed:\n- {}",
                issues.join("\n- ")
            )
        })?;
        let report = package_check::check(&config, std::path::Path::new("pacman"))?;
        print!("{}", report.render());
        if report.has_problems() {
            bail!("one or more packages are missing or could not be checked");
        }
        return Ok(());
    }
    if args.plan {
        print!("{}", plan::format_plan(&config));
        return Ok(());
    }
    config.validate().map_err(|issues| {
        anyhow::anyhow!(
            "configuration validation failed:\n- {}",
            issues.join("\n- ")
        )
    })?;
    if args.validate {
        println!("Configuration is valid.");
        if config.disk.target.is_none() {
            println!("No target disk is configured; disk operations remain blocked.");
        }
        return Ok(());
    }
    if !std::io::stdin().is_terminal() {
        bail!("interactive mode needs a terminal; use --plan or --validate in scripts");
    }
    let hardware = discovery::discover();
    tui::run(config, hardware)
}
