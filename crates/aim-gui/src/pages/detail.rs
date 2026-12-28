use crate::state::model::{AppEntry, Busy, Model, UpdateState};
use crate::state::msg::{EnvFocus, JobId, Msg, ProfileEdit, SandboxSwitch, Tx};
use crate::state::view_model::{
    IconSource, app_summary, busy_status, command_preview, display_path, display_version,
    embedded_source, format_bytes, format_date, missing_parts, mode_label, update_status,
};
use crate::widgets::args_row::{ArgsRow, link_error, set_field_error};
use crate::widgets::command_preview::CommandPreview;
use crate::widgets::env_editor::EnvEditor;
use crate::widgets::path_list_editor::PathListEditor;
use crate::widgets::{
    action_row, clamped_page, icon_button, icon_image, note_row, property_row, restore_scroll,
    set_progress, switch_row, wrapped_label,
};
use aim_core::i18n::{t, tf};
use aim_core::model::AppRecord;
use gtk4::gio;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use std::cell::Cell;
use std::rc::Rc;
use uuid::Uuid;

/// Longer notes are cut; the full text is one click away on GitHub.
const MAX_NOTES_CHARS: usize = 8_000;

/// Settings and status of one app.
#[derive(Debug)]
pub struct DetailPage {
    pub id: Uuid,
    pub page: adw::NavigationPage,
    menu: gtk4::MenuButton,
    /// Whether `menu` was built for a busy app.
    menu_busy: bool,
    body: adw::Bin,
    sections: Option<Sections>,
    tx: Tx,
}

#[derive(Debug)]
struct Sections {
    /// The record they were built from, apart from its editable profile.
    record: AppRecord,
    scroller: gtk4::ScrolledWindow,
    launch: gtk4::Button,
    summary: gtk4::Label,
    issue: gtk4::Box,
    issue_text: gtk4::Label,
    repair: gtk4::Button,
    args: ArgsRow,
    env: EnvEditor,
    preview: CommandPreview,
    sandbox: SandboxSection,
    folders: PathListEditor,
    updates: UpdateSection,
    size: adw::ActionRow,
    uninstall: gtk4::Button,
}

impl DetailPage {
    pub fn new(id: Uuid, model: &Model, tx: &Tx) -> Self {
        let body = adw::Bin::new();
        let header = adw::HeaderBar::new();
        // The name is already in the page itself.
        header.set_show_title(false);
        let menu = page_menu(id);
        header.pack_end(&menu);
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&body));
        let title = model.app(id).map(|app| app.record.name.clone());
        let page = adw::NavigationPage::builder()
            .title(title.unwrap_or_default())
            .tag("detail")
            .child(&toolbar)
            .build();
        let mut detail = Self {
            id,
            page,
            menu,
            menu_busy: false,
            body,
            sections: None,
            tx: tx.clone(),
        };
        detail.rebuild(model);
        detail
    }

    /// Recreates all widgets from the model and keeps the scroll position.
    pub fn rebuild(&mut self, model: &Model) {
        let Some(app) = model.app(self.id) else {
            return;
        };
        let scroll = self
            .sections
            .as_ref()
            .map_or(0.0, |sections| sections.scroller.vadjustment().value());
        let Some(sections) = Sections::new(app, model, &self.tx) else {
            return;
        };
        self.page.set_title(&app.record.name);
        self.body.set_child(Some(&sections.scroller));
        restore_scroll(&sections.scroller.vadjustment(), scroll);
        self.sections = Some(sections);
        self.sync_status(model);
        self.sync_draft(model);
    }

    pub fn scroll_adjustment(&self) -> Option<gtk4::Adjustment> {
        let sections = self.sections.as_ref()?;
        Some(sections.scroller.vadjustment())
    }

    pub fn sync_status(&mut self, model: &Model) {
        let Some(app) = model.app(self.id) else {
            return;
        };
        let replaced = self
            .sections
            .as_ref()
            .is_some_and(|sections| !same_installation(&sections.record, &app.record));
        if replaced {
            self.rebuild(model);
            return;
        }
        let busy = model.jobs.busy(self.id);
        if self.menu_busy != busy.is_some() {
            self.menu_busy = busy.is_some();
            self.menu
                .set_menu_model(Some(&menu_model(self.id, self.menu_busy)));
        }
        let Some(sections) = &mut self.sections else {
            return;
        };
        sections
            .launch
            .set_sensitive(busy.is_none() && app.is_launchable());
        sections.uninstall.set_sensitive(busy.is_none());
        sections.summary.set_label(&hero_summary(&app.record));
        sections.size.set_subtitle(&size_text(app));

        sections.issue.set_visible(!app.health.is_ok());
        if !app.health.is_ok() {
            let parts = missing_parts(app);
            sections
                .issue_text
                .set_label(&tf("detail_missing", &[("parts", &parts)]));
            sections.repair.set_sensitive(busy.is_none());
            sections.repair.set_label(&t(if app.can_self_repair() {
                "btn_repair"
            } else {
                "btn_repair_from_file"
            }));
        }
        let cancellable = model.jobs.cancellable(self.id);
        sections.updates.sync(app, busy, cancellable);
    }

    pub fn sync_draft(&self, model: &Model) {
        let (Some(sections), Some(draft)) = (&self.sections, model.drafts.get(&self.id)) else {
            return;
        };
        sections.args.sync(draft);
        sections.env.sync(draft);
        sections.preview.sync(&command_preview(model, self.id));
        sections.updates.sync_repo(draft.repo_error());
        let sandbox = &draft.values.sandbox;
        sections
            .sandbox
            .sync(sandbox.enabled, sandbox.allow_home_ro);
        sections
            .folders
            .group
            .set_visible(sandbox.enabled && model.system.has_bwrap);
    }

    pub fn set_env_rows(&mut self, model: &Model, focus: Option<EnvFocus>) {
        if let (Some(sections), Some(draft)) = (&mut self.sections, model.drafts.get(&self.id)) {
            sections.env.set_rows(draft, focus);
        }
    }

    pub fn sync_folders(&mut self, model: &Model) {
        if let Some(sections) = &mut self.sections {
            sections.folders.sync(model);
        }
    }
}

/// Whether both records describe the same files, so that only editable settings differ.
fn same_installation(a: &AppRecord, b: &AppRecord) -> bool {
    a.updated_at == b.updated_at
        && a.install_path == b.install_path
        && a.install_mode == b.install_mode
        && a.version == b.version
}

impl Sections {
    fn new(app: &AppEntry, model: &Model, tx: &Tx) -> Option<Self> {
        let record = &app.record;
        let id = record.id;
        let draft = model.drafts.get(&id)?;
        let content = gtk4::Box::new(gtk4::Orientation::Vertical, 24);

        let (hero, launch, summary) = hero(record, tx);
        content.append(&hero);
        let (issue, issue_text, repair) = issue_banner(id, tx);
        content.append(&issue);
        let updates = UpdateSection::new(record, &draft.values.repo, tx);
        content.append(&updates.offer);

        let edit = |edit: fn(bool) -> ProfileEdit, row: &adw::SwitchRow| {
            let tx = tx.clone();
            row.connect_active_notify(move |row| {
                tx.send(Msg::EditProfile(id, edit(row.is_active())));
            });
        };

        let launching = adw::PreferencesGroup::builder()
            .title(t("detail_launch"))
            .build();
        if record.install_mode.requires_root() {
            launching.set_description(Some(&t("detail_system_note")));
        }
        let args = ArgsRow::new(id, draft, tx);
        launching.add(&args.entry);
        launching.add(&args.error);
        let xcb = switch_row(
            &t("detail_qt_xcb"),
            &t("detail_qt_xcb_desc"),
            draft.values.force_qt_xcb,
        );
        edit(ProfileEdit::ForceQtXcb, &xcb);
        launching.add(&xcb);
        // Extracted apps never use FUSE.
        if !record.install_mode.is_extracted() {
            let extract = switch_row(
                &t("detail_extract_run"),
                &t("detail_extract_run_desc"),
                draft.values.extract_and_run,
            );
            edit(ProfileEdit::ExtractAndRun, &extract);
            launching.add(&extract);
        }
        content.append(&launching);

        let env = EnvEditor::new(id, draft, tx);
        content.append(&env.group);
        let preview = CommandPreview::new(tx);
        content.append(&preview.root);

        let sandbox = SandboxSection::new(record, model, tx);
        content.append(&sandbox.group);
        let folders = PathListEditor::new(id, model, tx);
        content.append(&folders.group);
        content.append(&updates.group);

        let (info, size) = info_group(record, model, tx);
        content.append(&info);
        let uninstall = gtk4::Button::builder()
            .label(t("btn_uninstall_ellipsis"))
            .halign(gtk4::Align::Center)
            .css_classes(["pill", "destructive-action"])
            .build();
        let sender = tx.clone();
        uninstall.connect_clicked(move |_| sender.send(Msg::RequestUninstall(id)));
        content.append(&uninstall);

        Some(Self {
            record: record.clone(),
            scroller: clamped_page(&content, 720),
            launch,
            summary,
            issue,
            issue_text,
            repair,
            args,
            env,
            preview,
            sandbox,
            folders,
            updates,
            size,
            uninstall,
        })
    }
}

fn page_menu(id: Uuid) -> gtk4::MenuButton {
    let button = gtk4::MenuButton::builder()
        .icon_name("view-more-symbolic")
        .tooltip_text(t("menu_more"))
        .menu_model(&menu_model(id, false))
        .build();
    crate::widgets::set_accessible_label(&button, &t("menu_more"));
    button
}

/// Like the menu of the cards in the library, it leaves out what a busy app does not allow.
fn menu_model(id: Uuid, busy: bool) -> gio::Menu {
    let target = id.to_string().to_variant();
    let item = |label: &str, action: &str| {
        let item = gio::MenuItem::new(Some(&t(label)), None);
        item.set_action_and_target_value(Some(action), Some(&target));
        item
    };
    let main = gio::Menu::new();
    main.append_item(&item("btn_open_folder", "win.app-folder"));
    if !busy {
        main.append_item(&item("btn_upgrade_from_file", "win.app-upgrade-file"));
        main.append_item(&item("btn_check_update", "win.app-check-update"));
    }
    main.append_item(&item("btn_reset_profile", "win.app-reset-profile"));
    let menu = gio::Menu::new();
    menu.append_section(None, &main);
    if !busy {
        let danger = gio::Menu::new();
        danger.append_item(&item("btn_uninstall_ellipsis", "win.app-uninstall"));
        menu.append_section(None, &danger);
    }
    menu
}

fn hero_summary(record: &AppRecord) -> String {
    let categories: Vec<&str> = record
        .categories
        .iter()
        .map(|category| category.trim())
        .filter(|category| !category.is_empty())
        .take(2)
        .collect();
    if categories.is_empty() {
        app_summary(record)
    } else {
        format!("{} · {}", app_summary(record), categories.join(", "))
    }
}

fn hero(record: &AppRecord, tx: &Tx) -> (gtk4::Box, gtk4::Button, gtk4::Label) {
    let name = wrapped_label(&record.name, &["title-1"]);
    name.set_lines(2);
    name.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    let summary = wrapped_label(&hero_summary(record), &["dim-label", "numeric"]);
    let texts = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(4)
        .hexpand(true)
        .valign(gtk4::Align::Center)
        .build();
    texts.append(&name);
    texts.append(&summary);
    if !record.comment.trim().is_empty() {
        texts.append(&wrapped_label(record.comment.trim(), &[]));
    }

    let launch = gtk4::Button::builder()
        .label(t("btn_launch"))
        .valign(gtk4::Align::Center)
        .css_classes(["pill", "suggested-action"])
        .build();
    let (tx, id) = (tx.clone(), record.id);
    launch.connect_clicked(move |_| tx.send(Msg::Launch(id)));

    let hero = gtk4::Box::new(gtk4::Orientation::Horizontal, 18);
    hero.append(&icon_image(&IconSource::for_app(record), 64));
    hero.append(&texts);
    hero.append(&launch);
    (hero, launch, summary)
}

fn issue_banner(id: Uuid, tx: &Tx) -> (gtk4::Box, gtk4::Label, gtk4::Button) {
    let banner = gtk4::Box::builder()
        .spacing(12)
        .css_classes(["card", "notice", "issue"])
        .build();
    let icon = gtk4::Image::from_icon_name("dialog-warning-symbolic");
    icon.add_css_class("error");
    let text = wrapped_label("", &[]);
    text.set_hexpand(true);
    let repair = gtk4::Button::builder().valign(gtk4::Align::Center).build();
    let tx = tx.clone();
    repair.connect_clicked(move |_| tx.send(Msg::Repair(id)));
    banner.append(&icon);
    banner.append(&text);
    banner.append(&repair);
    (banner, text, repair)
}

/// Bubblewrap permissions, in the style of Flatseal.
#[derive(Debug)]
struct SandboxSection {
    group: adw::PreferencesGroup,
    options: Vec<adw::SwitchRow>,
    home_note: adw::ActionRow,
    /// Only for system-wide apps, whose menu shortcut never uses the sandbox.
    menu_note: Option<adw::ActionRow>,
    sandbox_home: String,
}

impl SandboxSection {
    fn new(record: &AppRecord, model: &Model, tx: &Tx) -> Self {
        let id = record.id;
        let config = model
            .drafts
            .get(&id)
            .map(|draft| draft.values.sandbox.clone())
            .unwrap_or_default();
        let group = adw::PreferencesGroup::builder()
            .title(t("detail_sandbox"))
            .description(t("detail_sandbox_desc"))
            .build();
        let available = model.system.has_bwrap;
        let row = |title: &str, subtitle: &str, active: bool, switch: SandboxSwitch| {
            let row = switch_row(&t(title), &t(subtitle), active);
            row.set_sensitive(available);
            let tx = tx.clone();
            row.connect_active_notify(move |row| {
                let edit = ProfileEdit::Sandbox(switch, row.is_active());
                tx.send(Msg::EditProfile(id, edit));
            });
            group.add(&row);
            row
        };
        let enabled = row(
            "sandbox_enable",
            if available {
                "sandbox_enable_desc"
            } else {
                "sandbox_unavailable"
            },
            config.enabled,
            SandboxSwitch::Enabled,
        );
        // Without bwrap an enabled sandbox prevents launching, so it can still be turned off.
        enabled.set_sensitive(available || config.enabled);
        let options = vec![
            row(
                "sandbox_network",
                "sandbox_network_desc",
                config.allow_network,
                SandboxSwitch::Network,
            ),
            row(
                "sandbox_gpu",
                "sandbox_gpu_desc",
                config.allow_gpu,
                SandboxSwitch::Gpu,
            ),
            row(
                "sandbox_audio",
                "sandbox_audio_desc",
                config.allow_audio,
                SandboxSwitch::Audio,
            ),
            row(
                "sandbox_home",
                "sandbox_home_desc",
                config.allow_home_ro,
                SandboxSwitch::HomeReadOnly,
            ),
        ];
        let home_note = note_row("dialog-information-symbolic", "");
        group.add(&home_note);
        let menu_note = record.install_mode.requires_root().then(|| {
            let note = note_row("dialog-warning-symbolic", &t("sandbox_system_note"));
            group.add(&note);
            note
        });
        let sandbox_home = model.paths.sandbox_home(&record.slug);
        Self {
            group,
            options,
            home_note,
            menu_note,
            sandbox_home: display_path(&sandbox_home, &model.paths.home_dir),
        }
    }

    fn sync(&self, enabled: bool, home_visible: bool) {
        for row in &self.options {
            row.set_visible(enabled);
        }
        self.home_note.set_visible(enabled);
        if let Some(note) = &self.menu_note {
            note.set_visible(enabled);
        }
        let note = if home_visible {
            t("sandbox_home_note_ro")
        } else {
            tf("sandbox_home_note", &[("path", &self.sandbox_home)])
        };
        self.home_note.set_title(&note);
    }
}

/// The offer below the hero and the update source further down.
#[derive(Debug)]
struct UpdateSection {
    id: Uuid,
    offer: gtk4::Box,
    headline: gtk4::Label,
    offer_buttons: gtk4::Box,
    release_page: gtk4::Button,
    cancel: gtk4::Button,
    /// The job that `cancel` takes back.
    cancel_job: Rc<Cell<Option<JobId>>>,
    notes: gtk4::Expander,
    notes_text: gtk4::Label,
    progress: gtk4::ProgressBar,
    group: adw::PreferencesGroup,
    status: adw::ActionRow,
    spinner: gtk4::Spinner,
    check: gtk4::Button,
    repo: adw::EntryRow,
    repo_error: adw::ActionRow,
}

impl UpdateSection {
    fn new(record: &AppRecord, repo_text: &str, tx: &Tx) -> Self {
        let id = record.id;
        let headline = wrapped_label("", &["heading"]);
        headline.set_hexpand(true);
        let update = gtk4::Button::builder()
            .label(t("btn_update"))
            .valign(gtk4::Align::Center)
            .build();
        let sender = tx.clone();
        update.connect_clicked(move |_| sender.send(Msg::ApplyUpdate(id)));
        let release_page = icon_button("adw-external-link-symbolic", &t("btn_release_page"));
        let sender = tx.clone();
        release_page.connect_clicked(move |_| sender.send(Msg::OpenReleasePage(id)));
        let offer_buttons = gtk4::Box::builder().spacing(6).build();
        offer_buttons.append(&release_page);
        offer_buttons.append(&update);
        let top = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
        top.append(&headline);
        top.append(&offer_buttons);
        let cancel = gtk4::Button::builder()
            .label(t("btn_cancel_update"))
            .valign(gtk4::Align::Center)
            .build();
        let cancel_job: Rc<Cell<Option<JobId>>> = Rc::default();
        let (sender, job) = (tx.clone(), cancel_job.clone());
        cancel.connect_clicked(move |_| {
            if let Some(id) = job.get() {
                sender.send(Msg::CancelJob(id));
            }
        });
        top.append(&cancel);

        // Release notes come from the network: plain text only, never markup.
        let notes_text = wrapped_label("", &[]);
        notes_text.set_selectable(true);
        notes_text.set_focusable(false);
        notes_text.set_valign(gtk4::Align::Start);
        let notes_scroller = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(240)
            .margin_top(6)
            .child(&notes_text)
            .build();
        let notes = gtk4::Expander::builder()
            .label(t("update_notes"))
            .child(&notes_scroller)
            .build();
        let progress = gtk4::ProgressBar::new();
        let offer = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(8)
            .css_classes(["card", "notice"])
            .build();
        offer.append(&top);
        offer.append(&notes);
        offer.append(&progress);

        let group = adw::PreferencesGroup::builder()
            .title(t("detail_updates"))
            .build();
        let status = action_row(&t("update_status"), "");
        let spinner = gtk4::Spinner::new();
        status.add_suffix(&spinner);
        let check = gtk4::Button::builder()
            .label(t("btn_check"))
            .valign(gtk4::Align::Center)
            .build();
        let sender = tx.clone();
        check.connect_clicked(move |_| sender.send(Msg::CheckUpdate(id)));
        status.add_suffix(&check);
        group.add(&status);
        if let Some(source) = embedded_source(record) {
            group.add(&property_row(&t("update_embedded"), &source));
        }
        let repo = adw::EntryRow::builder()
            .use_markup(false)
            .title(t("update_repo"))
            .text(repo_text)
            .build();
        let sender = tx.clone();
        repo.connect_changed(move |entry| {
            let edit = ProfileEdit::Repo(entry.text().to_string());
            sender.send(Msg::EditProfile(id, edit));
        });
        group.add(&repo);
        let repo_error = note_row("dialog-warning-symbolic", &t("update_repo_invalid"));
        repo_error.add_css_class("error");
        group.add(&repo_error);
        link_error(&repo, &repo_error);

        Self {
            id,
            offer,
            headline,
            offer_buttons,
            release_page,
            cancel,
            cancel_job,
            notes,
            notes_text,
            progress,
            group,
            status,
            spinner,
            check,
            repo,
            repo_error,
        }
    }

    fn sync_repo(&self, invalid: bool) {
        set_field_error(&self.repo, invalid);
        self.repo_error.set_visible(invalid);
    }

    fn sync(&self, app: &AppEntry, busy: Option<Busy>, cancellable: Option<JobId>) {
        debug_assert_eq!(app.record.id, self.id);
        let checking = app.update == UpdateState::Checking;
        self.spinner.set_spinning(checking);
        self.spinner.set_visible(checking);
        self.check.set_sensitive(!checking && busy.is_none());
        self.status.set_subtitle(&update_status(app));
        let details = app.check_error.as_ref().map(ToString::to_string);
        self.status.set_tooltip_text(details.as_deref());

        let candidate = app.candidate();
        self.offer
            .set_visible(candidate.is_some() || busy.is_some());
        self.offer_buttons.set_visible(busy.is_none());
        // Once files are being replaced, the button stays but does nothing.
        self.cancel.set_visible(busy.is_some());
        self.cancel.set_sensitive(cancellable.is_some());
        self.cancel_job.set(cancellable);
        self.progress.set_visible(busy.is_some());
        self.notes.set_visible(false);
        if let Some(busy) = busy {
            let (mut text, fraction) = busy_status(busy);
            if let Some(fraction) = fraction {
                text = format!("{text} · {:.0}%", fraction * 100.0);
            }
            self.headline.set_label(&text);
            set_progress(&self.progress, fraction);
        } else if let Some(candidate) = candidate {
            let size = candidate.asset_size.map(format_bytes);
            let mut text = tf("update_ready", &[("version", &candidate.latest_version)]);
            if let Some(size) = size {
                text = format!("{text} · {size}");
            }
            self.headline.set_label(&text);
            self.release_page
                .set_visible(candidate.release_url.is_some());
            if let Some(notes) = candidate.release_notes.as_deref().map(str::trim)
                && !notes.is_empty()
            {
                let mut text: String = notes.chars().take(MAX_NOTES_CHARS).collect();
                if text.len() < notes.len() {
                    text.push('…');
                }
                self.notes_text.set_text(&text);
                self.notes.set_visible(true);
            }
        }
    }
}

fn size_text(app: &AppEntry) -> String {
    format_bytes(
        app.disk_usage
            .filter(|size| *size > 0)
            .unwrap_or(app.record.file_size),
    )
}

fn info_group(
    record: &AppRecord,
    model: &Model,
    tx: &Tx,
) -> (adw::PreferencesGroup, adw::ActionRow) {
    let group = adw::PreferencesGroup::new();
    let expander = adw::ExpanderRow::builder()
        .use_markup(false)
        .title(t("detail_info"))
        .build();
    let home = &model.paths.home_dir;
    let unknown = t("version_unknown");
    let version = display_version(&record.version).unwrap_or(&unknown);
    expander.add_row(&property_row(&t("detail_version"), version));
    expander.add_row(&property_row(
        &t("detail_mode"),
        &mode_label(&record.install_mode),
    ));
    expander.add_row(&property_row(
        &t("detail_location"),
        &display_path(&record.install_path, home),
    ));
    let size = property_row(&t("detail_size"), "");
    expander.add_row(&size);
    expander.add_row(&property_row(
        &t("detail_installed_at"),
        &format_date(record.installed_at),
    ));
    expander.add_row(&property_row(
        &t("detail_updated_at"),
        &format_date(record.updated_at),
    ));
    if let Some(sha) = &record.source_sha256 {
        expander.add_row(&checksum_row(sha, tx));
    }
    group.add(&expander);
    (group, size)
}

/// The SHA-256 of the AppImage with a copy button.
pub fn checksum_row(sha: &str, tx: &Tx) -> adw::ActionRow {
    let row = property_row("SHA-256", sha);
    row.add_css_class("monospace-value");
    let copy = icon_button("edit-copy-symbolic", &t("btn_copy_sha256"));
    let (tx, sha) = (tx.clone(), sha.to_owned());
    copy.connect_clicked(move |_| tx.send(Msg::CopyText(sha.clone())));
    row.add_suffix(&copy);
    row
}
