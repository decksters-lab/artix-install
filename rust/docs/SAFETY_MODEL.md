# Safety model

The Rust installer is being built in guarded stages alongside the existing Bash installer. The Bash installer remains the supported path until the Rust implementation reaches feature parity and passes disposable-VM testing.

## Implemented executor stages

- `--apply-partition-table` writes only the automatic partition layout after an exact `--confirm-target` path confirmation. It rechecks device identity, reads the partition table back, and verifies the resulting partitions.
- `--format-root` formats only the planned ext4 root partition after an exact `--confirm-partition` confirmation. It rechecks the disk, partition table, and partition safety immediately before formatting.
- `--prepare-efi` preserves an existing FAT EFI filesystem. It formats only a blank EFI partition, after checking both `blkid` and `wipefs`, and requires exact `--confirm-efi` confirmation.
- `--mount-target` mounts the verified ext4 root at `/mnt` and FAT EFI at `/mnt/boot`, after exact `--confirm-mount` confirmation. It verifies the actual kernel mount table and rolls back mounts created by the operation if verification fails.
- `--install-base` installs the selected package plan with Artix `basestrap` only after checking the live Artix environment, effective root privileges, exact whole-disk confirmation, GPT partition layout, EFI/root filesystem types, exact `/mnt` and `/mnt/boot` mount sources, target cleanliness, and current package availability. It repeats the target and mount checks immediately before basestrap. It does not run a chroot or configure the installed system.
- `--generate-fstab` requires those exact filesystems to be mounted at the expected paths and the base system to have created `/mnt/etc`. It asks Artix `fstabgen -U` for UUID-based entries, validates exactly one ext4 root and one vfat EFI entry, refuses to replace an existing fstab, writes atomically, and verifies the result with `findmnt --verify`.
- `--configure-system` verifies the mounted target before writing hostname, locale, timezone, console keymap, X11 keyboard layout, hosts, and localtime settings.
- `--configure-user` creates the configured target account, prompts for its password through the target `passwd`, and configures the selected doas/sudo wheel policy.
- `--install-greeter` runs only against the verified installed target. It resolves noctalia-greeter in Arch [extra] or CachyOS (enabled repositories first, then the mirror databases), changes only the target's `/mnt/etc/pacman.conf` after keeping a backup, installs the package with `artix-chroot`, and restores `pacman.conf` if a repository step fails. It has unit tests for the pacman.conf edits and the resolution rules; the chroot commands themselves have not been run on a real target.
- `--configure-greeter` merges the Noctalia session into the target greetd configuration, retains the configured greeter account and other TOML settings, backs up an existing file, writes atomically, and runs the upstream Noctalia state-setup helper. It restores the prior greetd config if state initialization fails.
- `--configure-services` supports Dinit only. It verifies required service files and enables selected core/network/user service links, plus greetd for COSMIC or Noctalia Greeter. It does not run `dinitctl` against the live environment.

The storage and basestrap executors currently support only automatic, unencrypted UEFI with an ext4 root and no swap partition. Manual partitioning, dual-boot, encryption, Btrfs, BIOS executor paths, and active swap configuration are not implemented. The base installer can install the configured package set, but it is not yet a complete system installation.

## Not implemented yet

- Network configuration and broader post-base integration beyond the current hostname/locale/timezone/keymap and user/privilege stages.
- Swap setup (swap partition, swapfile, zram and zswap) and OpenRC/runit/s6 service activation.
- Bootloader installation/configuration, initramfs generation, and first-boot validation.
- VM validation of the guided one-action installation (`--guided-install`), which chains the stages above for unencrypted automatic UEFI/ext4 Dinit profiles with GRUB but has not been run on a real disk.

Do not treat the current Rust prototype as a replacement for the Bash installer.

## Safety guarantees and constraints

- An unset `disk.target` is the default. Storage operations require an explicit configuration.
- Destructive storage operations require the exact target path confirmation for that operation.
- Disk discovery rejects mounted devices, active swap, read-only devices, active holders, and incomplete safety inspection. The live medium and ambiguous targets must not be selected.
- Disk identity and partition layout are rechecked before writes. Post-write partition tables and filesystem types are read back and verified.
- Existing EFI filesystems are never formatted by `--prepare-efi`; only a demonstrably blank EFI partition can be formatted.
- The mount stage does not format filesystems. It checks filesystem types, refuses occupied mountpoints, verifies actual mount sources, and rolls back its own mounts on failure.
- The base-install stage refuses a non-pristine target root, unresolved package sources, unavailable required packages, unexpected target mounts, and any layout outside its explicitly supported automatic UEFI/ext4/no-swap-partition scope.
- The fstab stage uses UUIDs, requires exactly one ext4 root entry and one vfat `/boot` entry, and will not overwrite an existing file.
- `--configure-greeter` runs only against the verified installed target. It refuses symlinked/non-regular greetd paths, validates existing TOML, preserves other parsed settings and the existing greeter account, backs up an existing config before replacement, writes atomically, and restores the original greetd config if Noctalia state initialization fails. It does not edit PAM or enable a service; the Dinit service stage verifies the configured Noctalia session before enabling greetd.
- User-supplied data is passed as process arguments, not interpolated into shell commands.
- Passwords and LUKS passphrases are never serialized into TOML or logs.
- `--plan`, `--validate`, `--hardware`, and `--check-packages` are read-only. Package checks query only currently enabled sync databases and do not refresh them.

## Required before replacing the Bash installer

1. Complete and VM-test the existing base-system installation stage, then implement chroot configuration, bootloader setup, and init-specific service activation.
2. Port every supported Bash feature or clearly remove unsupported options from the Rust UI.
3. Add transaction checkpoints and recovery behavior for every stage that can leave a partially installed target.
4. Test success and failure paths on disposable VMs for every supported firmware, init, filesystem, and desktop combination.
5. Verify that the installed system boots and that networking, user login, desktop session, and services work.
6. Keep the Bash installer untouched until parity and release criteria are met.

Any unattended installation must require a fully specified device identity and an explicit destructive-operation opt-in. It must never bypass the same safety checks used by the interactive workflow.
