//! Guided end-to-end installation.
//!
//! Chains the individually guarded stages in a fixed order so a supported
//! profile can be installed with one command. This module only sequences the
//! stages: every stage still revalidates its own preconditions and refuses on
//! uncertainty, exactly as when run by hand.
//!
//! What the guided flow adds is safety *before* the first destructive step:
//! profiles that a later stage would refuse (for example OpenRC services or an
//! encrypted root) are rejected up front, so the disk is never partitioned only
//! to find out afterwards that the install cannot be finished. The package
//! plan is checked against the enabled sync databases before anything is
//! written.
//!
//! The single confirmation is the exact configured disk path. Partition-path
//! confirmations required by the formatting stages are derived from the live
//! partition table of that confirmed disk.

use std::io::Write;

use anyhow::{Context, Result, bail};

use crate::config::{
    Bootloader, Filesystem, FirmwareMode, InitSystem, InstallConfig, Partitioning, SwapMode,
};
use crate::greeter_install;
use crate::{
    base_install, bootloader, discovery, greeter_config, preflight, service_config, storage,
    system_config, user_config, verify_install,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Preflight,
    CheckPackages,
    PartitionTable,
    FormatRoot,
    PrepareEfi,
    MountTarget,
    InstallBase,
    GenerateFstab,
    ConfigureSystem,
    ConfigureUser,
    InstallGreeter,
    ConfigureGreeter,
    ConfigureServices,
    InstallBootloader,
    VerifyInstall,
}

pub const ALL_STAGES: [Stage; 15] = [
    Stage::Preflight,
    Stage::CheckPackages,
    Stage::PartitionTable,
    Stage::FormatRoot,
    Stage::PrepareEfi,
    Stage::MountTarget,
    Stage::InstallBase,
    Stage::GenerateFstab,
    Stage::ConfigureSystem,
    Stage::ConfigureUser,
    Stage::InstallGreeter,
    Stage::ConfigureGreeter,
    Stage::ConfigureServices,
    Stage::InstallBootloader,
    Stage::VerifyInstall,
];

impl Stage {
    pub fn name(self) -> &'static str {
        match self {
            Self::Preflight => "preflight",
            Self::CheckPackages => "check-packages",
            Self::PartitionTable => "partition-table",
            Self::FormatRoot => "format-root",
            Self::PrepareEfi => "prepare-efi",
            Self::MountTarget => "mount-target",
            Self::GenerateFstab => "generate-fstab",
            Self::InstallBase => "install-base",
            Self::ConfigureSystem => "configure-system",
            Self::ConfigureUser => "configure-user",
            Self::InstallGreeter => "install-greeter",
            Self::ConfigureGreeter => "configure-greeter",
            Self::ConfigureServices => "configure-services",
            Self::InstallBootloader => "install-bootloader",
            Self::VerifyInstall => "verify-install",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Preflight => "check the live environment (read-only)",
            Self::CheckPackages => {
                "verify the package plan against enabled repositories (read-only)"
            }
            Self::PartitionTable => {
                "write the automatic GPT layout to the target disk (DESTRUCTIVE)"
            }
            Self::FormatRoot => "format the root partition as ext4 (DESTRUCTIVE)",
            Self::PrepareEfi => "prepare the EFI system partition",
            Self::MountTarget => "mount the target at /mnt",
            Self::GenerateFstab => "generate a UUID-based fstab",
            Self::InstallBase => "install the package plan with basestrap",
            Self::ConfigureSystem => "write hostname, locale, timezone and keymap",
            Self::ConfigureUser => "create the user (asks for the password interactively)",
            Self::InstallGreeter => {
                "enable Arch extra or CachyOS inside the target and install noctalia-greeter"
            }
            Self::ConfigureGreeter => "configure Noctalia Greeter for greetd",
            Self::ConfigureServices => "enable the selected Dinit services",
            Self::InstallBootloader => "install and configure GRUB for UEFI",
            Self::VerifyInstall => "verify the installed system (read-only)",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        ALL_STAGES
            .iter()
            .copied()
            .find(|stage| stage.name() == name)
    }
}

pub fn stage_names() -> String {
    ALL_STAGES
        .iter()
        .map(|stage| stage.name())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Stages that apply to this profile, in execution order.
pub fn stages(config: &InstallConfig) -> Vec<Stage> {
    ALL_STAGES
        .iter()
        .copied()
        .filter(|stage| {
            !matches!(stage, Stage::InstallGreeter | Stage::ConfigureGreeter)
                || config.software.noctalia_greeter
        })
        .collect()
}

/// Reasons the guided flow cannot complete this profile. Mirrors the
/// constraints of the individual stages so an unsupported profile is refused
/// before the disk is touched.
pub fn unsupported_reasons(config: &InstallConfig) -> Vec<String> {
    let mut reasons = Vec::new();
    if config.system.init_system != InitSystem::Dinit {
        reasons.push("service activation is implemented for Dinit only".into());
    }
    if config.disk.partitioning != Partitioning::Automatic {
        reasons.push("only automatic partitioning is implemented".into());
    }
    if config.system.firmware != FirmwareMode::Uefi {
        reasons.push("only UEFI installs are implemented".into());
    }
    if config.disk.encryption {
        reasons.push("encrypted root is not implemented".into());
    }
    if config.disk.root_filesystem != Filesystem::Ext4 {
        reasons.push("only an ext4 root is implemented".into());
    }
    if !matches!(config.disk.swap.mode, SwapMode::None | SwapMode::Zram) {
        reasons.push("only no swap or ZRAM is implemented".into());
    }
    if config.software.bootloader != Bootloader::Grub {
        reasons.push("only the GRUB bootloader is implemented".into());
    }
    reasons
}

/// Runs one stage. `disk` is the confirmed configured target disk path.
pub trait StageRunner {
    fn run(&mut self, stage: Stage, config: &InstallConfig, disk: &str) -> Result<String>;
}

pub fn run_guided(
    config: &InstallConfig,
    confirm_disk: &str,
    resume_from: Option<Stage>,
    runner: &mut dyn StageRunner,
    out: &mut dyn Write,
) -> Result<Vec<Stage>> {
    config.validate().map_err(|issues| {
        anyhow::anyhow!(
            "configuration validation failed; nothing was changed:\n- {}",
            issues.join("\n- ")
        )
    })?;
    let reasons = unsupported_reasons(config);
    if !reasons.is_empty() {
        bail!(
            "the guided install does not support this profile yet; nothing was changed:\n- {}",
            reasons.join("\n- ")
        );
    }
    let target = config
        .disk
        .target
        .as_ref()
        .context("select a target disk before running the guided install")?
        .display()
        .to_string();
    if confirm_disk != target {
        bail!(
            "--confirm-guided must exactly match the configured target disk {target}; nothing was changed"
        );
    }

    let planned = stages(config);
    let start = match resume_from {
        Some(stage) => planned
            .iter()
            .position(|candidate| *candidate == stage)
            .with_context(|| {
                format!(
                    "stage `{}` is not part of this profile; nothing was changed",
                    stage.name()
                )
            })?,
        None => 0,
    };
    let to_run = &planned[start..];

    writeln!(out, "GUIDED INSTALL")?;
    if start == 0 {
        writeln!(
            out,
            "This will ERASE {target} and install the configured system. Stages:"
        )?;
    } else {
        writeln!(
            out,
            "Resuming at `{}` on {target}; earlier stages are not repeated. Stages:",
            to_run[0].name()
        )?;
    }
    for (index, stage) in to_run.iter().enumerate() {
        writeln!(
            out,
            "  {:>2}. {:<19} {}",
            index + 1,
            stage.name(),
            stage.description()
        )?;
    }
    writeln!(out)?;

    let mut completed = Vec::new();
    for (index, stage) in to_run.iter().enumerate() {
        writeln!(out, "[{}/{}] {}", index + 1, to_run.len(), stage.name())?;
        match runner.run(*stage, config, &target) {
            Ok(message) => {
                let message = message.trim_end();
                if !message.is_empty() {
                    writeln!(out, "{message}")?;
                }
                writeln!(out)?;
                completed.push(*stage);
            }
            Err(error) => {
                bail!(
                    "stage `{}` failed after {} completed stage(s): {error:#}\nThe target may be partially installed. Fix the problem, then continue with --resume-from {} (earlier stages are not repeated).",
                    stage.name(),
                    completed.len(),
                    stage.name()
                );
            }
        }
    }
    writeln!(
        out,
        "Guided install finished: {} stage(s) completed.",
        completed.len()
    )?;
    Ok(completed)
}

/// Runs the real stages. Each stage keeps its own safety checks.
pub struct LiveRunner;

impl StageRunner for LiveRunner {
    fn run(&mut self, stage: Stage, config: &InstallConfig, disk: &str) -> Result<String> {
        match stage {
            Stage::Preflight => preflight_gate(config),
            Stage::CheckPackages => {
                base_install::ensure_plan_installable(config)?;
                Ok("Package plan verified against the currently enabled sync databases.".into())
            }
            Stage::PartitionTable => {
                preflight_gate(config)?;
                storage::apply_automatic_partition_table(config, disk)
            }
            Stage::FormatRoot => {
                preflight_gate(config)?;
                let (_, root) = storage::automatic_partition_paths(config)?;
                storage::format_automatic_root(config, &root.display().to_string())
            }
            Stage::PrepareEfi => {
                preflight_gate(config)?;
                let (efi, _) = storage::automatic_partition_paths(config)?;
                storage::prepare_automatic_efi(config, &efi.display().to_string())
            }
            Stage::MountTarget => {
                preflight_gate(config)?;
                storage::mount_automatic_target(config, disk)
            }
            Stage::GenerateFstab => storage::generate_automatic_fstab(config),
            Stage::InstallBase => base_install::install_base(config, disk),
            Stage::ConfigureSystem => system_config::configure_system(config),
            Stage::ConfigureUser => user_config::configure_user(config),
            Stage::InstallGreeter => greeter_install::install_greeter(config),
            Stage::ConfigureGreeter => greeter_config::configure_greeter(config),
            Stage::ConfigureServices => service_config::configure_services(config),
            Stage::InstallBootloader => bootloader::install_grub_uefi(config),
            Stage::VerifyInstall => verify_install::verify_installation(config),
        }
    }
}

/// The same live-environment gate the individual destructive commands use.
fn preflight_gate(config: &InstallConfig) -> Result<String> {
    let report = preflight::run(config, &discovery::discover());
    let text = report.render();
    if !report.is_ready() {
        bail!("live environment preflight failed; no disk change was made\n{text}");
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Desktop;
    use std::path::PathBuf;

    const DISK: &str = "/dev/disk/by-id/test-disk";

    struct MockRunner {
        calls: Vec<Stage>,
        disks: Vec<String>,
        fail_at: Option<Stage>,
    }

    impl MockRunner {
        fn new() -> Self {
            Self {
                calls: Vec::new(),
                disks: Vec::new(),
                fail_at: None,
            }
        }
    }

    impl StageRunner for MockRunner {
        fn run(&mut self, stage: Stage, _config: &InstallConfig, disk: &str) -> Result<String> {
            self.calls.push(stage);
            self.disks.push(disk.to_owned());
            if self.fail_at == Some(stage) {
                bail!("simulated failure");
            }
            Ok(format!("{} done", stage.name()))
        }
    }

    fn supported_config() -> InstallConfig {
        let mut config = InstallConfig::default();
        config.disk.target = Some(PathBuf::from(DISK));
        config
    }

    fn run(
        config: &InstallConfig,
        confirm: &str,
        resume: Option<Stage>,
        runner: &mut MockRunner,
    ) -> (Result<Vec<Stage>>, String) {
        let mut out = Vec::new();
        let result = run_guided(config, confirm, resume, runner, &mut out);
        (result, String::from_utf8(out).unwrap())
    }

    /// Stages that must already have run, taken from each stage's own refusal
    /// message, for example "/mnt/etc does not exist; install the base system
    /// with basestrap first" or "run --generate-fstab and --configure-system
    /// before --configure-user". The exhaustive match forces a new stage to
    /// declare its prerequisites before it can be added.
    fn prerequisites(stage: Stage) -> &'static [Stage] {
        use Stage::*;
        match stage {
            Preflight => &[],
            CheckPackages => &[Preflight],
            PartitionTable => &[Preflight, CheckPackages],
            FormatRoot | PrepareEfi => &[PartitionTable],
            MountTarget => &[FormatRoot, PrepareEfi],
            InstallBase => &[MountTarget],
            GenerateFstab => &[InstallBase],
            ConfigureSystem => &[GenerateFstab],
            ConfigureUser | InstallGreeter | ConfigureServices | InstallBootloader => {
                &[ConfigureSystem]
            }
            // The package must be in the target before its helper is configured.
            ConfigureGreeter => &[InstallGreeter],
            VerifyInstall => &[ConfigureUser, ConfigureServices, InstallBootloader],
        }
    }

    #[test]
    fn every_stage_runs_after_all_of_its_prerequisites() {
        for greeter in [false, true] {
            let mut config = supported_config();
            config.software.noctalia_greeter = greeter;
            let order = stages(&config);
            for (index, stage) in order.iter().enumerate() {
                for needed in prerequisites(*stage) {
                    let position = order
                        .iter()
                        .position(|candidate| candidate == needed)
                        .unwrap_or_else(|| {
                            panic!(
                                "{} needs {}, which is not scheduled",
                                stage.name(),
                                needed.name()
                            )
                        });
                    assert!(
                        position < index,
                        "{} must run after {}",
                        stage.name(),
                        needed.name()
                    );
                }
            }
        }
    }

    #[test]
    fn default_profile_with_a_target_is_supported() {
        assert!(unsupported_reasons(&supported_config()).is_empty());
    }

    #[test]
    fn every_stage_name_round_trips_and_is_unique() {
        for stage in ALL_STAGES {
            assert_eq!(Stage::from_name(stage.name()), Some(stage));
        }
        let mut names: Vec<_> = ALL_STAGES.iter().map(|stage| stage.name()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), ALL_STAGES.len());
        assert_eq!(Stage::from_name("install-everything"), None);
    }

    #[test]
    fn stage_order_keeps_destructive_steps_after_read_only_checks() {
        let order = stages(&supported_config());
        let position = |wanted| order.iter().position(|stage| *stage == wanted).unwrap();
        assert_eq!(order.first(), Some(&Stage::Preflight));
        assert!(position(Stage::CheckPackages) < position(Stage::PartitionTable));
        assert!(position(Stage::PartitionTable) < position(Stage::FormatRoot));
        assert!(position(Stage::FormatRoot) < position(Stage::PrepareEfi));
        assert!(position(Stage::PrepareEfi) < position(Stage::MountTarget));
        assert!(position(Stage::MountTarget) < position(Stage::InstallBase));
        // basestrap creates /mnt/etc, which fstab generation requires.
        assert!(position(Stage::InstallBase) < position(Stage::GenerateFstab));
        // Every configure stage refuses to run without the installed fstab.
        assert!(position(Stage::GenerateFstab) < position(Stage::ConfigureSystem));
        assert!(position(Stage::ConfigureSystem) < position(Stage::ConfigureUser));
        assert!(position(Stage::ConfigureServices) < position(Stage::InstallBootloader));
        assert_eq!(order.last(), Some(&Stage::VerifyInstall));
    }

    #[test]
    fn greeter_stage_runs_only_when_selected_and_before_services() {
        let without = stages(&supported_config());
        assert!(!without.contains(&Stage::ConfigureGreeter));
        assert!(!without.contains(&Stage::InstallGreeter));
        assert_eq!(without.len(), ALL_STAGES.len() - 2);

        let mut config = supported_config();
        config.software.desktop_environments = vec![Desktop::Cosmic];
        config.software.noctalia_greeter = true;
        let with = stages(&config);
        let greeter = with
            .iter()
            .position(|stage| *stage == Stage::ConfigureGreeter)
            .unwrap();
        let services = with
            .iter()
            .position(|stage| *stage == Stage::ConfigureServices)
            .unwrap();
        let install = with
            .iter()
            .position(|stage| *stage == Stage::InstallGreeter)
            .unwrap();
        assert!(install < greeter && greeter < services);
        assert_eq!(with.len(), ALL_STAGES.len());
    }

    #[test]
    fn unsupported_profiles_are_named_and_refused_before_any_stage_runs() {
        let mut config = supported_config();
        config.system.init_system = InitSystem::OpenRc;
        config.disk.encryption = true;
        config.disk.root_filesystem = Filesystem::Btrfs;
        config.disk.swap.mode = SwapMode::Partition;
        config.software.bootloader = Bootloader::Limine;
        let reasons = unsupported_reasons(&config);
        assert_eq!(reasons.len(), 5, "{reasons:?}");

        let mut runner = MockRunner::new();
        let (result, output) = run(&config, DISK, None, &mut runner);
        let error = format!("{:#}", result.unwrap_err());
        assert!(error.contains("nothing was changed"));
        assert!(error.contains("Dinit only"));
        assert!(runner.calls.is_empty());
        assert!(output.is_empty());
    }

    #[test]
    fn swapfile_and_both_swap_modes_are_refused() {
        for mode in [SwapMode::Swapfile, SwapMode::Both, SwapMode::Partition] {
            let mut config = supported_config();
            config.disk.swap.mode = mode;
            assert!(!unsupported_reasons(&config).is_empty(), "{mode:?}");
        }
        for mode in [SwapMode::None, SwapMode::Zram] {
            let mut config = supported_config();
            config.disk.swap.mode = mode;
            assert!(unsupported_reasons(&config).is_empty(), "{mode:?}");
        }
    }

    #[test]
    fn confirmation_must_match_the_configured_disk_exactly() {
        for wrong in [
            "",
            "/dev/disk/by-id/test-dis",
            "/dev/disk/by-id/test-disk2",
            "/dev/sda",
        ] {
            let mut runner = MockRunner::new();
            let (result, output) = run(&supported_config(), wrong, None, &mut runner);
            let error = format!("{:#}", result.unwrap_err());
            assert!(error.contains("must exactly match"), "{wrong}: {error}");
            assert!(runner.calls.is_empty());
            assert!(output.is_empty());
        }
    }

    #[test]
    fn missing_target_and_invalid_config_run_nothing() {
        let mut runner = MockRunner::new();
        let (result, _) = run(&InstallConfig::default(), DISK, None, &mut runner);
        assert!(result.is_err());
        assert!(runner.calls.is_empty());

        let mut config = supported_config();
        config.software.desktop_environments = vec![Desktop::Hyprland];
        config.software.artix_theme = true;
        let (result, _) = run(&config, DISK, None, &mut runner);
        assert!(format!("{:#}", result.unwrap_err()).contains("validation failed"));
        assert!(runner.calls.is_empty());
    }

    #[test]
    fn full_run_executes_every_stage_in_order_with_the_confirmed_disk() {
        let config = supported_config();
        let mut runner = MockRunner::new();
        let (result, output) = run(&config, DISK, None, &mut runner);
        assert_eq!(result.unwrap(), stages(&config));
        assert_eq!(runner.calls, stages(&config));
        assert!(runner.disks.iter().all(|disk| disk == DISK));
        assert!(output.contains("ERASE /dev/disk/by-id/test-disk"));
        assert!(output.contains("[1/13] preflight"));
        assert!(output.contains("[13/13] verify-install"));
        assert!(output.contains("Guided install finished: 13 stage(s) completed."));
    }

    #[test]
    fn a_failing_stage_stops_the_run_and_names_how_to_resume() {
        let mut runner = MockRunner::new();
        runner.fail_at = Some(Stage::InstallBase);
        let (result, output) = run(&supported_config(), DISK, None, &mut runner);
        let error = format!("{:#}", result.unwrap_err());
        assert!(error.contains("stage `install-base` failed after 6 completed stage(s)"));
        assert!(error.contains("simulated failure"));
        assert!(error.contains("--resume-from install-base"));
        assert_eq!(runner.calls.last(), Some(&Stage::InstallBase));
        assert!(!runner.calls.contains(&Stage::ConfigureSystem));
        assert!(!output.contains("Guided install finished"));
    }

    #[test]
    fn resume_skips_earlier_stages_and_does_not_claim_to_erase() {
        let mut runner = MockRunner::new();
        let (result, output) = run(
            &supported_config(),
            DISK,
            Some(Stage::ConfigureSystem),
            &mut runner,
        );
        assert_eq!(result.unwrap().len(), 5);
        assert_eq!(runner.calls.first(), Some(&Stage::ConfigureSystem));
        assert!(!runner.calls.contains(&Stage::PartitionTable));
        assert!(!output.contains("will ERASE"));
        assert!(output.contains("Resuming at `configure-system`"));
    }

    #[test]
    fn resuming_at_a_stage_outside_the_profile_is_refused() {
        let mut runner = MockRunner::new();
        let (result, _) = run(
            &supported_config(),
            DISK,
            Some(Stage::ConfigureGreeter),
            &mut runner,
        );
        assert!(format!("{:#}", result.unwrap_err()).contains("not part of this profile"));
        assert!(runner.calls.is_empty());
    }
}
