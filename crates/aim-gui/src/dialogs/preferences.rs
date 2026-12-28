use crate::state::model::Model;
use crate::state::msg::{Msg, Tx};
use crate::state::view_model::display_path;
use crate::widgets::{action_row, icon_button, switch_row};
use aim_core::i18n::{Language, t};
use aim_core::model::{DefaultInstallMode, ThemePreference};
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

const LANGUAGES: [&str; 3] = ["auto", "en", "tr"];
const THEMES: [ThemePreference; 3] = [
    ThemePreference::System,
    ThemePreference::Light,
    ThemePreference::Dark,
];
const MODES: [DefaultInstallMode; 4] = [
    DefaultInstallMode::Library,
    DefaultInstallMode::ExtractUser,
    DefaultInstallMode::ExtractSystem,
    DefaultInstallMode::RegisterInPlace,
];

#[derive(Debug)]
pub struct PreferencesDialog {
    pub dialog: adw::PreferencesDialog,
    content: Content,
    tx: Tx,
}

#[derive(Debug)]
struct Content {
    page: adw::PreferencesPage,
    language: adw::ComboRow,
    watch_folder: adw::ActionRow,
    reset_folder: gtk4::Button,
}

impl PreferencesDialog {
    pub fn new(model: &Model, tx: &Tx) -> Self {
        let dialog = adw::PreferencesDialog::builder()
            .title(t("menu_preferences"))
            .search_enabled(false)
            .build();
        let content = Content::new(model, tx);
        dialog.add(&content.page);
        let sender = tx.clone();
        dialog.connect_closed(move |_| sender.send(Msg::PreferencesClosed));
        Self {
            dialog,
            content,
            tx: tx.clone(),
        }
    }

    /// Rebuilds the open dialog in the new language and keeps the focus on the language row.
    pub fn retranslate(&mut self, model: &Model) {
        self.rebuild(model);
        self.dialog.set_title(&t("menu_preferences"));
        // The row accepts the focus only once it is on screen.
        let language = self.content.language.clone();
        glib::idle_add_local_once(move || {
            language.grab_focus();
        });
    }

    /// Recreates all rows, some of which depend on the installed system tools.
    pub fn rebuild(&mut self, model: &Model) {
        self.dialog.remove(&self.content.page);
        self.content = Content::new(model, &self.tx);
        self.dialog.add(&self.content.page);
    }

    pub fn sync(&self, model: &Model) {
        self.content.sync(model);
    }
}

impl Content {
    fn new(model: &Model, tx: &Tx) -> Self {
        let settings = &model.settings;
        let page = adw::PreferencesPage::new();

        let general = group(&page, "prefs_general");
        let names = [
            t("prefs_lang_auto"),
            Language::En.display_name().to_owned(),
            Language::Tr.display_name().to_owned(),
        ];
        let current = index_of(&LANGUAGES, &settings.language.as_str());
        let language = combo_row(&general, "prefs_language", &names, current, tx, |index| {
            LANGUAGES
                .get(index)
                .map(|code| Msg::SetLanguage((*code).to_owned()))
        });
        let names = [
            t("prefs_theme_system"),
            t("prefs_theme_light"),
            t("prefs_theme_dark"),
        ];
        let current = index_of(&THEMES, &settings.theme);
        combo_row(&general, "prefs_theme", &names, current, tx, |index| {
            THEMES.get(index).copied().map(Msg::SetTheme)
        });

        let install = group(&page, "prefs_install");
        let names = [
            t("mode_library_title"),
            t("mode_extract_user_title"),
            t("mode_extract_system_title"),
            t("mode_register_title"),
        ];
        let current = index_of(&MODES, &settings.default_install_mode);
        let mode = combo_row(
            &install,
            "prefs_default_mode",
            &names,
            current,
            tx,
            |index| MODES.get(index).copied().map(Msg::SetDefaultMode),
        );
        mode.set_subtitle(&t("prefs_default_mode_desc"));
        let has_bwrap = model.system.has_bwrap;
        let sandbox = toggle(
            &install,
            "prefs_default_sandbox",
            if has_bwrap {
                "prefs_default_sandbox_desc"
            } else {
                "sandbox_unavailable"
            },
            settings.default_sandbox,
            tx,
            Msg::SetDefaultSandbox,
        );
        sandbox.set_sensitive(has_bwrap);

        let automation = group(&page, "prefs_automation");
        toggle(
            &automation,
            "prefs_auto_updates",
            "prefs_auto_updates_desc",
            settings.auto_check_updates,
            tx,
            Msg::SetAutoUpdates,
        );
        toggle(
            &automation,
            "prefs_watch",
            "prefs_watch_desc",
            settings.watch_folder_enabled,
            tx,
            Msg::SetWatchEnabled,
        );
        let watch_folder = action_row(&t("prefs_watch_folder"), "");
        let reset_folder = icon_button("edit-undo-symbolic", &t("prefs_watch_folder_reset"));
        let sender = tx.clone();
        reset_folder.connect_clicked(move |_| sender.send(Msg::SetWatchFolder(None)));
        let choose = gtk4::Button::builder()
            .label(t("btn_change"))
            .valign(gtk4::Align::Center)
            .build();
        let sender = tx.clone();
        choose.connect_clicked(move |_| sender.send(Msg::PickWatchFolder));
        watch_folder.add_suffix(&reset_folder);
        watch_folder.add_suffix(&choose);
        automation.add(&watch_folder);

        let this = Self {
            page,
            language,
            watch_folder,
            reset_folder,
        };
        this.sync(model);
        this
    }

    fn sync(&self, model: &Model) {
        let folder = display_path(&model.watch_dir(), &model.paths.home_dir);
        self.watch_folder.set_subtitle(&folder);
        self.watch_folder
            .set_sensitive(model.settings.watch_folder_enabled);
        self.reset_folder
            .set_visible(model.settings.watch_folder_path.is_some());
    }
}

fn group(page: &adw::PreferencesPage, title: &str) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title(t(title)).build();
    page.add(&group);
    group
}

fn combo_row(
    group: &adw::PreferencesGroup,
    title: &str,
    options: &[String],
    selected: u32,
    tx: &Tx,
    msg: fn(usize) -> Option<Msg>,
) -> adw::ComboRow {
    let options: Vec<&str> = options.iter().map(String::as_str).collect();
    let row = adw::ComboRow::builder()
        .use_markup(false)
        .title(t(title))
        .model(&gtk4::StringList::new(&options))
        .selected(selected)
        .build();
    let tx = tx.clone();
    row.connect_selected_notify(move |row| {
        if let Some(msg) = usize::try_from(row.selected()).ok().and_then(msg) {
            tx.send(msg);
        }
    });
    group.add(&row);
    row
}

fn toggle(
    group: &adw::PreferencesGroup,
    title: &str,
    subtitle: &str,
    active: bool,
    tx: &Tx,
    msg: fn(bool) -> Msg,
) -> adw::SwitchRow {
    let row = switch_row(&t(title), &t(subtitle), active);
    let tx = tx.clone();
    row.connect_active_notify(move |row| tx.send(msg(row.is_active())));
    group.add(&row);
    row
}

fn index_of<T: PartialEq>(options: &[T], value: &T) -> u32 {
    (0..)
        .zip(options)
        .find(|(_, option)| *option == value)
        .map_or(0, |(index, _)| index)
}
