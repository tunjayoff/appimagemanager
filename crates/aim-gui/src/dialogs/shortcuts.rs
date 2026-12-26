use aim_core::i18n::t;
use libadwaita as adw;

/// The replacement for this deprecated window, `adw::ShortcutsDialog`, needs Libadwaita 1.8.
pub fn shortcuts_window(parent: &adw::ApplicationWindow) -> gtk4::ShortcutsWindow {
    let section = gtk4::ShortcutsSection::builder()
        .section_name("main")
        .visible(true)
        .build();
    let groups: [(&str, &[(&str, &str)]); 3] = [
        (
            "nav_apps",
            &[
                ("<Control>o", "btn_choose_appimage"),
                ("<Control>f", "search_placeholder"),
                ("<Control>u", "menu_check_updates"),
                ("<Control>r", "btn_refresh"),
            ],
        ),
        (
            "shortcuts_navigation",
            &[
                ("<Control>1", "nav_apps"),
                ("<Control>2", "nav_maintenance"),
                ("F9 <Control>b", "sidebar_toggle"),
                ("Escape", "shortcuts_back"),
            ],
        ),
        (
            "prefs_general",
            &[
                ("<Control>comma", "menu_preferences"),
                ("<Control>question", "menu_shortcuts"),
                ("<Control>w <Control>q", "shortcuts_close"),
            ],
        ),
    ];
    for (title, shortcuts) in groups {
        let group = gtk4::ShortcutsGroup::builder().title(t(title)).build();
        for (accelerator, label) in shortcuts {
            let shortcut = gtk4::ShortcutsShortcut::builder()
                .accelerator(*accelerator)
                .title(t(label))
                .build();
            group.add_shortcut(&shortcut);
        }
        section.add_group(&group);
    }
    let window = gtk4::ShortcutsWindow::builder()
        .transient_for(parent)
        .modal(true)
        .build();
    window.add_section(&section);
    window
}
