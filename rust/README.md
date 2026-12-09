# Artix Granular System Installer

*Rust + Ratatui prototype*

A Rust + Ratatui reimplementation track for [decksters-lab/artix-install](https://github.com/decksters-lab/artix-install).

> **Status: experimental installer prototype.** The Rust binary has guarded storage stages for automatic partitioning, ext4 root formatting, safe EFI preparation, target mounting, UUID-based fstab generation, Artix basestrap installation, an initial post-install system-identity stage, and a guarded target-user stage that creates the configured account, prompts for its password interactively, and configures the selected doas/sudo wheel policy. Offline Dinit service activation is implemented for core, network, selected user services, greetd, and ZRAM through Artix's zramen packages. Noctalia Greeter has a guarded greetd configuration stage with backup/rollback and state initialization. OpenRC/runit/s6 activation, non-GRUB bootloaders, BIOS boot, and VM validation of the complete guided installation remain pending. GRUB installation is currently UEFI-only, and a read-only `--verify-install` stage checks the completed configuration. Neither GRUB installation nor the final verifier has yet been VM-tested; a successful reboot test remains required. Keep using the existing `artix-install.sh` for real installs until the Rust port reaches feature parity and passes disposable-VM testing.

## Build

Requires Rust 1.88 or newer.

```sh
cargo fmt --all
cargo build --release
cargo test
cargo run
```

## Run modes

```sh
cargo run -- --plan
cargo run -- --validate --config configs/gaming-dinit.toml
cargo run -- --config configs/wayland-hyprland.toml --plan
cargo run -- --write-default agsi.toml
cargo run -- --hardware
cargo run -- --config agsi.toml --configure-system
cargo run -- --config agsi.toml --configure-user
cargo run -- --config agsi.toml --install-greeter
cargo run -- --config agsi.toml --configure-greeter
cargo run -- --config agsi.toml --configure-services
cargo run -- --config agsi.toml --install-bootloader
cargo run -- --config agsi.toml --verify-install
cargo run -- --config agsi.toml --guided-install --confirm-guided /dev/disk/by-id/EXAMPLE
cargo run -- --config agsi.toml --guided-install --confirm-guided /dev/disk/by-id/EXAMPLE --resume-from configure-system
```

`--guided-install` runs the stages above in order: preflight, package check, partition table, root format, EFI, mount, basestrap, fstab, system, user, greeter install and greeter configuration (only when selected), services, GRUB, verify. It is limited to what the individual stages support (automatic UEFI/ext4, no encryption, no swap or ZRAM, Dinit, GRUB) and refuses any other profile before it touches the disk. The only confirmation is the exact configured disk path; the partition-path confirmations of the formatting stages are derived from that disk's live partition table. If a stage fails the run stops and names the `--resume-from` stage to continue from; earlier stages are not repeated. Each stage still enforces its own checks. The flow has unit tests with a mock runner but has not been run on a real disk or in a VM.

Inside the TUI:

- `↑` / `↓`: select a setting
- `←` / `→`: cycle a setting, or move the cursor in the desktop/kernel multi-selects
- `Space` / `Enter`: toggle the highlighted desktop or kernel
- `p`: preview the generated plan
- `s`: save `./agsi.toml`
- `?`: help
- `d`: open the read-only hardware/disk inventory
- `m`: open the partition manager / layout preview
- On the partition screen: `R` assigns root, `E` assigns EFI, `W` assigns swap (when swap mode is `partition`)
- `q` / `Esc`: quit

## Current configuration coverage

The schema is based on the current shell wizard and covers:

- Init systems: dinit, OpenRC, runit and s6.
- Firmware and boot: UEFI/BIOS, GRUB2, Limine and rEFInd (BIOS is GRUB-only).
- Storage: automatic/manual/dual-boot layout planning; ext4, Btrfs, XFS, F2FS, JFS and NILFS2 root filesystems; optional manual additional mountpoints; LUKS2 intent; zram, swap partition, swapfile, combined zram+swapfile, swap size and zswap intent; configurable Btrfs subvolume/compression plans.
- Locale, timezone, keyboard layout, hostname and username. Passwords/passphrases are deliberately not part of saved profiles; `--configure-user` prompts through `passwd` inside the target.
- Privilege escalation: doas, sudo, or both. Selecting both includes both packages in the install plan; `--configure-user` configures the selected wheel access policy without a passwordless pacman exception.
- User services are init-specific: Dinit offers `userspawn-dinit` or `turnstile-dinit`; OpenRC offers native per-user services (OpenRC 0.62+, with XDG_RUNTIME_DIR and PAM session auto-start configured) or `turnstile-openrc`; runit offers `userspawn-runit`; s6 can install `userspawn`, but the user must configure and enable its s6 service integration manually. The planner does not install or configure a generic Turnstile service across init systems.
- Multi-select desktop/window-manager choices: Plasma, XFCE, Cinnamon, MATE, LXQt, Moksha, COSMIC, Hyprland, Niri, Wayfire, labwc, Sway, SwayFX, Umbriel, MangoWM, Cosmalia, i3, Openbox, Fluxbox and Qtile.
- Multi-select kernels: linux, linux-lts, linux-zen, linux-lqx and linux-cachyos. `linux` is retained as a guaranteed fallback.
- CPU/GPU selection: Intel, AMD, other/VM; Intel, AMD, NVIDIA, hybrid Intel+NVIDIA or VM/basic Mesa.
- Network: dhcpcd, iwd or NetworkManager; optional multilib; optional noctalia-greeter. noctalia-greeter is not in the Artix repositories, so it is not part of basestrap: the package check locates it in Arch [extra] or CachyOS (an enabled repository first, then the mirror databases) before any disk change, and `--install-greeter` enables that repository inside the target's own pacman.conf and installs it there, restoring pacman.conf if a step fails. `--install-greeter` runs before `--configure-greeter`.
- Appearance: the base (plain upstream) look, or the optional Artix theme and wallpapers for MATE, XFCE, LXQt, Plasma and Cinnamon. The theme adds `artix-backgrounds`, `artix-desktop-presets`, `artix-gtk-presets` and/or `artix-qt-presets` depending on the selected desktops, plus `artix-plasma-splash` and `artix-sddm-theme` for Plasma (the SDDM theme is skipped when noctalia-greeter replaces SDDM). The presets ship per-user defaults in `/etc/skel`, so they are installed by basestrap before `--configure-user` creates the account. `artix-desktop-presets` also pulls in `artix-dark-theme` and `artix-icons` as dependencies. Selecting the theme without one of those desktops is a validation error.

Base development tools are installed as an explicit package list rather than the `base-devel` group. Artix's group includes `sudo` as a dependency, so expanding it explicitly prevents a doas-only selection from silently installing sudo. The privilege choice then adds only `opendoas`, only `sudo`, or both as selected. Some choices are conditional in the existing installer. Cosmalia is dinit-only and follows [grigio/cosmalia-session-dinit](https://github.com/grigio/cosmalia-session-dinit): its launcher runs `cosmic-comp --no-xwayland` and starts Noctalia as the shell. The upstream package manifest does not list a separate `cosmic-osd` component, so the installer treats XWayland as disabled and does not add a standalone COSMIC OSD package. SwayFX conflicts with Sway and Umbriel. MangoWM, Umbriel and SwayFX still require their live repository-choice checks. Noctalia Greeter is selected independently of desktop/WM choices, including COSMIC and Bare installs; its `greetd` and init integration packages are checked against enabled repositories. The guarded basestrap stage may use Artix [galaxy] recipes such as COSMIC only when every qualified package check succeeds. The package checker is read-only and does not add repositories or build AUR packages, so Noctalia Greeter installation is blocked until its package is available from an enabled repository. The plan preview now includes structured package recipes ported from the shell installer, including init-specific base packages, selected kernel/header packages, CPU microcode, GPU drivers, network and privilege packages, conditional Xorg and PipeWire groups, and desktop package sets. Recipes identify Artix, Arch [extra], Artix [galaxy], currently enabled repositories, live repository-choice, or external-PKGBUILD sources instead of pretending every package is in the default Artix repositories. The plan itself is static; `--check-packages` separately queries enabled sync databases without refreshing them, and `--install-base` installs only after required packages are verified.

## Read-only hardware discovery

The `--hardware` mode and the TUI's `d` screen read Linux `/sys`, `/proc` and udev metadata without spawning commands or opening block devices for writing. The inventory includes detected firmware mode, memory, CPU identity, PCI display controllers, network interfaces, whole block devices, their partitions, filesystem metadata where udev has it, and mountpoints.

Disk selection is deliberately conservative: a device is not selectable when it or any child partition is mounted or active swap, when it or a child partition is read-only, or when the disk or any child partition has active holders. eMMC boot/RPMB regions are excluded. If mount, swap or device-state data cannot be inspected, selection fails closed. Removable drives are shown but visibly marked. Selecting a device only stores its path in the TOML plan; it does not partition, format, mount or otherwise modify it. Device inventory is a snapshot and must be rechecked before any future destructive workflow.

## Partition manager (planning only)

Press `m` to open the partition manager. Automatic mode previews the GPT/MBR layout, EFI/root/swap partition order, LUKS2 mapping, Btrfs subvolumes and swap setup. Manual mode assigns already-existing partitions to root, EFI and (optionally) swap roles with `R`, `E` and `W`; the selected root partition is formatted as the chosen root filesystem. EFI formatting follows the explicit preserve/format policy, and additional mountpoints have per-mount format flags. To reach it, select a target in the `d` disk inventory, change the partitioning setting to Manual or Dual-boot, then press `m`. Changing the target disk clears previous manual partition assignments. Dual-boot mode assigns an existing root and EFI partition and hard-locks EFI policy to preserve. Preserved EFI assignments are accepted in the TUI only when discovery verifies the filesystem is FAT32/vfat. Partition-role assignment rechecks the parent disk's safety state even when the target was loaded from a TOML profile. Additional mountpoints must be normalized absolute paths and cannot collide with the planned EFI mount or Btrfs-managed subvolume mounts.

Manual mode does **not** launch cfdisk or create/resize partitions yet; prepare the partition table separately before assigning the existing partitions in this prototype. The planner is a pure description generator. It has no partitioning, formatting, cryptsetup, mount, mkswap or swapon executor. For custom TOML profiles, manual and dual-boot partition paths must still be independently checked against the selected physical disk; the live topology revalidation module is not implemented. `--plan` prints configuration issues alongside a blocked preview, while `--validate` returns an error for invalid profiles.

Btrfs layouts are configurable as flat, standard (`@`, `@home`, `@log`, `@cache`) or snapshots (`@`, `@home`, `@log`, `@cache`, `@snapshots`). Btrfs swapfile plans use a dedicated `@swap` subvolume (or a flat-root swap file) and call out the NOCOW requirement. Compression can be none, zstd or lzo. These are previews only, not executed filesystem operations.

## Safety model

The storage and basestrap executors are deliberately narrow and guarded. Automatic partitioning, root formatting, EFI preparation, mounting, fstab generation, and base installation each revalidate their target and stop on uncertainty. Existing EFI filesystems and existing fstab files are preserved. The current executable path supports only unencrypted automatic UEFI/ext4 installs without a disk swap partition; ZRAM is supported for Dinit verification. `--configure-system` verifies the configured disk's mounted root and EFI sources before writing hostname, locale, timezone, console keymap, X11 keyboard layout, and hosts files. `--configure-user` creates the configured account, prompts for its password through the target's `passwd`, and configures the selected doas/sudo wheel policy. `--configure-greeter` verifies the mounted target, merges `noctalia-greeter-session` into `/etc/greetd/config.toml`, retains the configured greeter account and other TOML settings (comments/formatting may be normalized), backs up an existing file, and runs the upstream Noctalia state-setup helper inside the target. `--configure-services` currently supports Dinit only and enables the selected core/network/user service links, plus greetd for COSMIC or Noctalia Greeter, under `/etc/dinit.d/boot.d`; it verifies the Noctalia greetd command before enabling that service, and when ZRAM is selected it configures Artix's `zramen` package, sets the profile's maximum size, and enables the `zramen` Dinit service for first boot. It does not run `dinitctl` against the live environment. OpenRC/runit/s6 service activation remains unimplemented. `--install-bootloader` currently installs GRUB for UEFI only, generates the GRUB menu, preserves an existing fallback EFI loader, and attempts NVRAM registration when efivarfs is available. Limine, rEFInd, BIOS GRUB, and an actual reboot/boot-success test remain unimplemented. `--verify-install` is read-only and checks the target's mounts, fstab UUIDs, system identity, user/password/privilege policy, Dinit links (including zramen and its selected settings when ZRAM is configured), kernel/initramfs, and GRUB UEFI files; it does not reboot or claim that firmware successfully booted the target.

Read [`docs/SAFETY_MODEL.md`](docs/SAFETY_MODEL.md) for the exact guarantees, limitations, and remaining release requirements.

## Porting approach

The Rust app lives beside, not instead of, `artix-install.sh`. Port the existing install logic in stages: read-only hardware discovery, package/init compatibility mapping, deterministic plan generation, storage and encryption tests, and only then a command executor. See [`docs/PORTING_PLAN.md`](docs/PORTING_PLAN.md).
