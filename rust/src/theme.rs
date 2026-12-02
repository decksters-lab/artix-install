//! Optional Artix theme and wallpaper selection.
//!
//! Artix ships its look as packages in the `artix-branding` group instead of
//! baking it into the desktop packages. A user who opts in gets the matching
//! presets for the desktops they selected; everyone else keeps the plain
//! upstream desktop ("base" look).
//!
//! The presets install their per-user defaults into `/etc/skel`, so they are
//! part of basestrap and the account created afterwards inherits them. Nothing
//! here copies files by hand.
//!
//! The package set below is deliberately small. `artix-desktop-presets`
//! depends on `artix-dark-theme`, `artix-backgrounds` and `artix-icons`, so
//! those arrive as dependencies, and the GTK and Qt preset packages depend on
//! `artix-desktop-presets` in turn. Plasma additionally gets its splash screen,
//! and the SDDM theme when SDDM is the login manager. Base-system branding
//! (`artix-branding-base`, which nothing here depends on) and the GRUB theme are
//! not installed.

use crate::config::Desktop;

pub const BACKGROUNDS: &str = "artix-backgrounds";
pub const DESKTOP_PRESETS: &str = "artix-desktop-presets";
pub const GTK_PRESETS: &str = "artix-gtk-presets";
pub const QT_PRESETS: &str = "artix-qt-presets";
pub const PLASMA_SPLASH: &str = "artix-plasma-splash";
pub const SDDM_THEME: &str = "artix-sddm-theme";

/// Theme packages published in Artix [galaxy]. Everything else here is in [world].
pub const GALAXY_PACKAGES: &[&str] = &[
    DESKTOP_PRESETS,
    GTK_PRESETS,
    QT_PRESETS,
    PLASMA_SPLASH,
    SDDM_THEME,
];

/// Desktops for which Artix publishes theme presets.
pub fn has_artix_theme(desktop: Desktop) -> bool {
    uses_gtk_presets(desktop) || uses_qt_presets(desktop)
}

fn uses_gtk_presets(desktop: Desktop) -> bool {
    matches!(desktop, Desktop::Xfce | Desktop::Cinnamon | Desktop::Mate)
}

fn uses_qt_presets(desktop: Desktop) -> bool {
    matches!(desktop, Desktop::Plasma | Desktop::Lxqt)
}

/// Packages to install for the selected desktops, or nothing when none of them
/// has an Artix theme. SDDM is only used for Plasma, and only when
/// noctalia-greeter has not replaced it as the login screen.
pub fn packages(desktops: &[Desktop], noctalia_greeter: bool) -> Vec<&'static str> {
    if !desktops.iter().copied().any(has_artix_theme) {
        return Vec::new();
    }
    let mut packages = vec![BACKGROUNDS, DESKTOP_PRESETS];
    if desktops.iter().copied().any(uses_gtk_presets) {
        packages.push(GTK_PRESETS);
    }
    if desktops.iter().copied().any(uses_qt_presets) {
        packages.push(QT_PRESETS);
    }
    if desktops.contains(&Desktop::Plasma) {
        packages.push(PLASMA_SPLASH);
        if !noctalia_greeter {
            packages.push(SDDM_THEME);
        }
    }
    packages
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exactly_the_gtk_and_qt_preset_desktops_have_a_theme() {
        let themed = [
            Desktop::Plasma,
            Desktop::Xfce,
            Desktop::Cinnamon,
            Desktop::Mate,
            Desktop::Lxqt,
        ];
        for desktop in themed {
            assert!(has_artix_theme(desktop), "{desktop} should be themed");
        }
        for desktop in [
            Desktop::Moksha,
            Desktop::Cosmic,
            Desktop::Hyprland,
            Desktop::Niri,
            Desktop::SwayFx,
            Desktop::Labwc,
            Desktop::Cosmalia,
            Desktop::Umbriel,
            Desktop::MangoWm,
            Desktop::I3,
        ] {
            assert!(!has_artix_theme(desktop), "{desktop} should not be themed");
        }
    }

    #[test]
    fn plasma_gets_qt_presets_splash_and_sddm_theme() {
        assert_eq!(
            packages(&[Desktop::Plasma], false),
            [
                BACKGROUNDS,
                DESKTOP_PRESETS,
                QT_PRESETS,
                PLASMA_SPLASH,
                SDDM_THEME
            ]
        );
    }

    #[test]
    fn noctalia_greeter_replaces_sddm_so_its_theme_is_skipped() {
        let list = packages(&[Desktop::Plasma], true);
        assert!(list.contains(&PLASMA_SPLASH));
        assert!(!list.contains(&SDDM_THEME));
    }

    #[test]
    fn gtk_desktops_only_get_gtk_presets() {
        let list = packages(&[Desktop::Xfce, Desktop::Mate, Desktop::Cinnamon], false);
        assert_eq!(list, [BACKGROUNDS, DESKTOP_PRESETS, GTK_PRESETS]);
    }

    #[test]
    fn lxqt_gets_qt_presets_without_plasma_extras() {
        let list = packages(&[Desktop::Lxqt], false);
        assert_eq!(list, [BACKGROUNDS, DESKTOP_PRESETS, QT_PRESETS]);
    }

    #[test]
    fn mixed_selection_gets_both_preset_families_once() {
        let list = packages(&[Desktop::Plasma, Desktop::Xfce], false);
        assert_eq!(
            list.iter().filter(|name| **name == DESKTOP_PRESETS).count(),
            1
        );
        assert!(list.contains(&GTK_PRESETS) && list.contains(&QT_PRESETS));
    }

    #[test]
    fn unthemed_selections_get_nothing_even_with_a_themed_desktop_absent() {
        assert!(packages(&[], false).is_empty());
        assert!(packages(&[Desktop::Cosmic, Desktop::Hyprland], false).is_empty());
    }

    #[test]
    fn only_backgrounds_come_from_world() {
        assert!(!GALAXY_PACKAGES.contains(&BACKGROUNDS));
        for name in [
            DESKTOP_PRESETS,
            GTK_PRESETS,
            QT_PRESETS,
            PLASMA_SPLASH,
            SDDM_THEME,
        ] {
            assert!(GALAXY_PACKAGES.contains(&name));
        }
    }
}
