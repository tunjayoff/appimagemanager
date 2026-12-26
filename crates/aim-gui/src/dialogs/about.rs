use crate::widgets::app_icon_name;
use aim_core::i18n::t;
use aim_core::model::{APP_NAME, APP_VERSION, SystemDiagnostics};
use libadwaita as adw;

const WEBSITE: &str = "https://github.com/tunjayoff/appimagemanager";

pub fn about_dialog(system: &SystemDiagnostics) -> adw::AboutDialog {
    adw::AboutDialog::builder()
        .application_name(APP_NAME)
        .application_icon(app_icon_name())
        .version(APP_VERSION)
        .developer_name("Tuncay Eşsiz")
        .developers(["Tuncay Eşsiz"])
        .comments(t("app_tagline"))
        .license_type(gtk4::License::MitX11)
        .copyright("© 2025–2026 Tuncay Eşsiz")
        .website(WEBSITE)
        .issue_url(format!("{WEBSITE}/issues"))
        .debug_info(debug_info(system))
        .debug_info_filename("appimagemanager-debug-info.txt")
        .build()
}

/// Diagnostics for bug reports, in English regardless of the UI language.
fn debug_info(system: &SystemDiagnostics) -> String {
    let yes_no = |available| if available { "yes" } else { "no" };
    let version = |major, minor, micro| format!("{major}.{minor}.{micro}");
    [
        ("AppImage Manager", APP_VERSION.to_owned()),
        ("OS", system.os_pretty_name.clone()),
        ("Kernel", system.kernel.clone()),
        ("Architecture", system.arch.clone()),
        ("Session", system.session_type.clone()),
        ("Desktop", system.desktop_env.clone()),
        (
            "GTK",
            version(
                gtk4::major_version(),
                gtk4::minor_version(),
                gtk4::micro_version(),
            ),
        ),
        (
            "Libadwaita",
            version(
                adw::major_version(),
                adw::minor_version(),
                adw::micro_version(),
            ),
        ),
        ("FUSE 2", yes_no(system.has_fuse2).to_owned()),
        ("FUSE 3", yes_no(system.has_fuse3).to_owned()),
        ("Bubblewrap", yes_no(system.has_bwrap).to_owned()),
        ("pkexec", yes_no(system.has_pkexec).to_owned()),
        (
            "update-desktop-database",
            yes_no(system.has_update_desktop_db).to_owned(),
        ),
        (
            "gtk-update-icon-cache",
            yes_no(system.has_icon_cache_tool).to_owned(),
        ),
    ]
    .map(|(name, value)| format!("{name}: {value}\n"))
    .concat()
}
