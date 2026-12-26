use aim_core::appimage::inspect_appimage;
use aim_core::model::{AppImageFormat, IconFormat, InstallMode};
use aim_core::ops::{
    InstallOptions, check_app_health, install_appimage, remove_leftovers, scan_maintenance,
    uninstall_app,
};
use aim_core::{AppPaths, Database, load_settings, migrate_v1_if_present};
use backhand::{FilesystemWriter, NodeHeader};
use std::fs::{self, File};
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use tempfile::TempDir;

/// Builds a valid minimal PNG with an IHDR chunk of dimensions `width x height`.
fn make_minimal_png(width: u32, height: u32) -> Vec<u8> {
    let mut png = Vec::new();
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    png.extend_from_slice(&13u32.to_be_bytes()); // IHDR length
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&width.to_be_bytes());
    png.extend_from_slice(&height.to_be_bytes());
    png.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
    png.extend_from_slice(&[0u8; 4]); // placeholder CRC
    png
}

/// Synthesizes a real Type 2 AppImage (64-byte ELF64 header with `AI\x02` magic + real SquashFS payload).
fn build_synthetic_appimage(dir: &Path, filename: &str, name: &str, version: &str) -> PathBuf {
    let mut elf = [0u8; 64];
    elf[0..4].copy_from_slice(b"\x7fELF");
    elf[4] = 2; // 64-bit
    elf[5] = 1; // little-endian
    elf[6] = 1; // ELF version
    elf[8..11].copy_from_slice(b"AI\x02"); // AppImage Type 2 magic
    // Section header offset = 64, 0 sections -> exact ELF end at offset 64.
    elf[40..48].copy_from_slice(&64u64.to_le_bytes());

    let desktop = format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name={name}\n\
         Comment=Synthetic test application\n\
         X-AppImage-Version={version}\n\
         Exec=demo-app %U\n\
         Icon=demo-app\n\
         Categories=Utility;Development;\n"
    );
    let apprun = b"#!/bin/sh\necho hello from synthetic app\n";
    let png_256 = make_minimal_png(256, 256);
    let svg_icon = b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"64\" height=\"64\"></svg>";

    let mut writer = FilesystemWriter::default();
    let header_file = NodeHeader {
        permissions: 0o644,
        uid: 0,
        gid: 0,
        mtime: 0,
    };
    let header_exec = NodeHeader {
        permissions: 0o755,
        uid: 0,
        gid: 0,
        mtime: 0,
    };
    let header_dir = NodeHeader {
        permissions: 0o755,
        uid: 0,
        gid: 0,
        mtime: 0,
    };

    assert!(
        writer
            .push_file(
                Cursor::new(desktop.into_bytes()),
                "demo-app.desktop",
                header_file
            )
            .is_ok()
    );
    assert!(
        writer
            .push_file(Cursor::new(apprun.to_vec()), "AppRun", header_exec)
            .is_ok()
    );
    assert!(
        writer
            .push_file(Cursor::new(png_256), ".DirIcon", header_file)
            .is_ok()
    );
    assert!(writer.push_dir("usr", header_dir).is_ok());
    assert!(writer.push_dir("usr/share", header_dir).is_ok());
    assert!(writer.push_dir("usr/share/icons", header_dir).is_ok());
    assert!(
        writer
            .push_dir("usr/share/icons/hicolor", header_dir)
            .is_ok()
    );
    assert!(
        writer
            .push_dir("usr/share/icons/hicolor/scalable", header_dir)
            .is_ok()
    );
    assert!(
        writer
            .push_dir("usr/share/icons/hicolor/scalable/apps", header_dir)
            .is_ok()
    );
    assert!(
        writer
            .push_file(
                Cursor::new(svg_icon.to_vec()),
                "usr/share/icons/hicolor/scalable/apps/demo-app.svg",
                header_file
            )
            .is_ok()
    );

    let mut squashfs_bytes = Cursor::new(Vec::new());
    assert!(writer.write(&mut squashfs_bytes).is_ok());

    let out_path = dir.join(filename);
    let mut f = match File::create(&out_path) {
        Ok(f) => f,
        Err(e) => panic!("failed to create synthetic appimage: {e}"),
    };
    assert!(f.write_all(&elf).is_ok());
    assert!(f.write_all(&squashfs_bytes.into_inner()).is_ok());
    out_path
}

fn test_paths(tmp: &TempDir) -> AppPaths {
    let home = tmp.path().join("home");
    AppPaths::from_roots(
        home.clone(),
        &home.join(".config"),
        &home.join(".local/share"),
        &home.join(".cache"),
    )
}

#[test]
fn inspect_install_upgrade_scan_and_uninstall_full_lifecycle() {
    let tmp = match TempDir::new() {
        Ok(t) => t,
        Err(e) => panic!("tempdir failed: {e}"),
    };
    let paths = test_paths(&tmp);
    assert!(paths.ensure_base_dirs().is_ok());
    let db = match Database::open(&paths.database_file) {
        Ok(d) => d,
        Err(e) => panic!("db open failed: {e}"),
    };

    // 1. Inspect synthetic AppImage v1.0.0 without executing it
    let app_v1 = build_synthetic_appimage(tmp.path(), "Demo-1.0.0.AppImage", "Demo App", "1.0.0");
    let meta = match inspect_appimage(&app_v1) {
        Ok(m) => m,
        Err(e) => panic!("inspect failed: {e}"),
    };
    assert_eq!(meta.format, AppImageFormat::Type2ElfSquashFs);
    assert_eq!(meta.squashfs_offset, Some(64));
    assert_eq!(meta.name, "Demo App");
    assert_eq!(meta.slug, "demo-app");
    assert_eq!(meta.version.as_deref(), Some("1.0.0"));
    assert_eq!(meta.comment.as_deref(), Some("Synthetic test application"));
    assert!(
        meta.icons
            .iter()
            .any(|i| i.format == IconFormat::Png && i.size == Some(256))
    );
    assert!(meta.icons.iter().any(|i| i.format == IconFormat::Svg));

    // 2. Install in Library mode
    let opts_lib = InstallOptions::new(InstallMode::Library);
    let res1 = match install_appimage(&paths, &db, &app_v1, &opts_lib, |_| {}) {
        Ok(r) => r,
        Err(e) => panic!("library install failed: {e}"),
    };
    assert!(!res1.was_upgrade);
    assert!(res1.record.install_path.is_file());
    assert!(res1.record.bin_symlink.as_ref().is_some_and(|p| p.exists()));
    assert!(
        res1.record
            .desktop_file
            .as_ref()
            .is_some_and(|p| p.is_file())
    );
    assert_eq!(res1.record.installed_icons.len(), 2);
    assert!(check_app_health(&res1.record).is_ok());

    // Verify original Comment was preserved and managed keys were added
    let Some(desktop_path) = &res1.record.desktop_file else {
        panic!("expected desktop file");
    };
    let desktop_txt = fs::read_to_string(desktop_path).unwrap_or_default();
    assert!(desktop_txt.contains("Comment=Synthetic test application"));
    assert!(desktop_txt.contains("X-AppImageManager-Managed=true"));

    // 3. Customize launch profile, then upgrade to v2.0.0 in ExtractUser mode — ID & profile must survive!
    let mut customized = res1.record.clone();
    customized
        .launch_profile
        .env_vars
        .insert("MY_FLAG".into(), "42".into());
    assert!(db.upsert_app(&customized).is_ok());

    let app_v2 = build_synthetic_appimage(tmp.path(), "Demo-2.0.0.AppImage", "Demo App", "2.0.0");
    let opts_extract = InstallOptions::new(InstallMode::ExtractUser);
    let res2 = match install_appimage(&paths, &db, &app_v2, &opts_extract, |_| {}) {
        Ok(r) => r,
        Err(e) => panic!("extract upgrade failed: {e}"),
    };
    assert!(res2.was_upgrade);
    assert_eq!(res2.previous_version.as_deref(), Some("1.0.0"));
    assert_eq!(res2.record.id, res1.record.id);
    assert_eq!(res2.record.version, "2.0.0");
    assert_eq!(
        res2.record
            .launch_profile
            .env_vars
            .get("MY_FLAG")
            .map(String::as_str),
        Some("42")
    );
    assert!(res2.record.install_path.is_dir());
    assert!(res2.record.install_path.join("AppRun").is_file());
    assert!(res2.record.install_path.join(".aim_managed").is_file());
    // Old library file should have been cleaned up on mode switch
    assert!(!res1.record.install_path.exists());
    // No duplicate rows in DB
    assert_eq!(db.list_apps().map(|v| v.len()).ok(), Some(1));

    // 4. Plant an orphaned managed .desktop file and untracked directory -> scanner must detect & clean them
    let orphan_desktop = paths.user_desktop_dir.join("appimagemanager-ghost.desktop");
    assert!(
        fs::write(
            &orphan_desktop,
            "[Desktop Entry]\nName=Ghost\nX-AppImageManager-Managed=true\n"
        )
        .is_ok()
    );
    let orphan_dir = paths.user_apps_dir.join("ghost-remnant");
    assert!(fs::create_dir_all(&orphan_dir).is_ok());
    assert!(fs::write(orphan_dir.join(".aim_managed"), "old").is_ok());

    let found = match scan_maintenance(&paths, &db) {
        Ok(f) => f,
        Err(e) => panic!("scan failed: {e}"),
    };
    assert_eq!(found.len(), 2);
    let removed = match remove_leftovers(&paths, &db, &found) {
        Ok(n) => n,
        Err(e) => panic!("remove leftovers failed: {e}"),
    };
    assert_eq!(removed, 2);
    assert!(!orphan_desktop.exists());
    assert!(!orphan_dir.exists());

    // 5. Uninstall cleanly
    assert!(uninstall_app(&paths, &db, &res2.record, false).is_ok());
    assert!(!res2.record.install_path.exists());
    assert!(!desktop_path.exists());
    assert!(res2.record.installed_icons.iter().all(|p| !p.exists()));
    assert_eq!(db.list_apps().map(|v| v.len()).ok(), Some(0));
}

#[test]
fn migrates_v1_json_database_and_settings_losslessly() {
    let tmp = match TempDir::new() {
        Ok(t) => t,
        Err(e) => panic!("tempdir failed: {e}"),
    };
    let paths = test_paths(&tmp);
    assert!(paths.ensure_base_dirs().is_ok());

    let v1_db = serde_json::json!({
        "installed_apps": [
            {
                "id": "11111111-2222-3333-4444-555555555555",
                "name": "Legacy Tool",
                "version": "0.9.5",
                "install_path": "/home/user/.local/share/appimage-manager-library/Legacy.AppImage",
                "executable_path": "/home/user/.local/share/appimage-manager-library/Legacy.AppImage",
                "management_type": "registered",
                "install_mode": "user"
            }
        ]
    });
    assert!(fs::write(&paths.v1_installed_json, v1_db.to_string()).is_ok());

    let v1_settings = serde_json::json!({
        "language": "tr",
        "dark_mode": true,
        "default_install_mode": "system"
    });
    assert!(fs::write(&paths.v1_settings_json, v1_settings.to_string()).is_ok());

    let db = match Database::open(&paths.database_file) {
        Ok(d) => d,
        Err(e) => panic!("db open failed: {e}"),
    };
    let migrated = match migrate_v1_if_present(&paths, &db) {
        Ok(n) => n,
        Err(e) => panic!("migration failed: {e}"),
    };
    assert_eq!(migrated, 1);
    assert!(!paths.v1_installed_json.exists());
    assert!(
        paths
            .v1_installed_json
            .with_extension("json.v1.bak")
            .is_file()
    );

    let apps = db.list_apps().unwrap_or_default();
    assert_eq!(apps.len(), 1);
    assert_eq!(apps[0].name, "Legacy Tool");
    assert_eq!(apps[0].slug, "legacy-tool");

    let settings = match load_settings(&paths.settings_file) {
        Ok(s) => s,
        Err(e) => panic!("load settings failed: {e}"),
    };
    assert_eq!(settings.language, "tr");
    assert_eq!(settings.theme, aim_core::ThemePreference::Dark);
}
