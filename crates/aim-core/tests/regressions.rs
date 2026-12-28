//! Regression tests for the v2.0 QA report. The IDs in the comments refer to that report.

use aim_core::appimage::{extract_squashfs_to, inspect_appimage};
use aim_core::integration::bin_entry::build_wrapper_script;
use aim_core::integration::desktop::{manager_exec_command, update_desktop_exec_in_place};
use aim_core::integration::launcher::{build_launch_plan, launch_app};
use aim_core::model::{AppRecord, InstallMode, LeftoverKind, Settings};
use aim_core::ops::{
    InstallOptions, InstallResult, check_app_health, disk_usage, find_user_data_leftovers,
    install_appimage, remove_leftovers, remove_stale_downloads, scan_maintenance, uninstall_app,
};
use aim_core::{AimError, AppPaths, Database, Result, migrate_v1_if_present};
use backhand::{FilesystemWriter, NodeHeader};
use std::fs;
use std::io::Cursor;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use tempfile::TempDir;

/// Unwraps with a readable message; the workspace lints forbid `unwrap` and `expect`.
fn ok<T, E: std::fmt::Display>(result: std::result::Result<T, E>) -> T {
    match result {
        Ok(value) => value,
        Err(e) => panic!("unexpected error: {e}"),
    }
}

fn write(path: &Path, content: &str) {
    if let Some(dir) = path.parent() {
        ok(fs::create_dir_all(dir));
    }
    ok(fs::write(path, content));
}

fn read(path: &Path) -> String {
    ok(fs::read_to_string(path))
}

fn mode_of(path: &Path) -> u32 {
    ok(fs::metadata(path)).permissions().mode() & 0o7777
}

/// A real Type 2 AppImage: minimal ELF header followed by a SquashFS image.
struct Fixture {
    desktop: String,
    fs: FilesystemWriter<'static, 'static, 'static>,
}

impl Fixture {
    fn new(name: &str, version: &str) -> Self {
        let desktop = format!(
            "[Desktop Entry]\nType=Application\nName={name}\nX-AppImage-Version={version}\nExec=demo %U\n"
        );
        Self {
            desktop,
            fs: FilesystemWriter::default(),
        }
        .file("AppRun", 0o755, "#!/bin/sh\necho hello\n")
    }

    fn desktop(mut self, content: &str) -> Self {
        content.clone_into(&mut self.desktop);
        self
    }

    fn header(permissions: u16) -> NodeHeader {
        NodeHeader {
            permissions,
            ..NodeHeader::default()
        }
    }

    fn file(mut self, path: &str, mode: u16, content: &str) -> Self {
        let data = Cursor::new(content.as_bytes().to_vec());
        ok(self.fs.push_file(data, path, Self::header(mode)));
        self
    }

    fn dir(mut self, path: &str, mode: u16) -> Self {
        ok(self.fs.push_dir(path, Self::header(mode)));
        self
    }

    fn link(mut self, path: &str, target: &str) -> Self {
        ok(self.fs.push_symlink(target, path, Self::header(0o777)));
        self
    }

    fn build(mut self, path: &Path) -> PathBuf {
        let data = Cursor::new(self.desktop.into_bytes());
        ok(self.fs.push_file(data, "demo.desktop", Self::header(0o644)));
        let mut image = Cursor::new(Vec::new());
        ok(self.fs.write(&mut image));

        let mut bytes = vec![0u8; 64];
        bytes[..4].copy_from_slice(b"\x7fELF");
        bytes[4..7].copy_from_slice(&[2, 1, 1]);
        bytes[8..11].copy_from_slice(b"AI\x02");
        bytes[40..48].copy_from_slice(&64u64.to_le_bytes());
        bytes.extend(image.into_inner());
        if let Some(dir) = path.parent() {
            ok(fs::create_dir_all(dir));
        }
        ok(fs::write(path, bytes));
        path.to_path_buf()
    }
}

struct Env {
    tmp: TempDir,
    paths: AppPaths,
    db: Database,
}

impl Env {
    fn new() -> Self {
        let tmp = ok(TempDir::new());
        let home = tmp.path().join("home");
        let paths = AppPaths::from_roots(
            home.clone(),
            &home.join(".config"),
            &home.join(".local/share"),
            &home.join(".cache"),
        );
        ok(paths.ensure_base_dirs());
        let db = ok(Database::open(&paths.database_file));
        Self { tmp, paths, db }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.tmp.path().join(rel)
    }

    fn install_with(&self, file: &Path, options: &InstallOptions) -> Result<InstallResult> {
        install_appimage(&self.paths, &self.db, file, options, |_| {})
    }

    fn install(&self, file: &Path, mode: InstallMode) -> Result<AppRecord> {
        self.install_with(file, &InstallOptions::new(mode))
            .map(|res| res.record)
    }

    fn apps(&self) -> Vec<AppRecord> {
        ok(self.db.list_apps())
    }

    /// Registers `script` as an app, to test process behaviour without an ELF runtime.
    fn script_app(&self, slug: &str, script: &str) -> AppRecord {
        let install_dir = self.paths.user_apps_dir.join(slug);
        let exec = install_dir.join("AppRun");
        write(&exec, script);
        ok(fs::set_permissions(
            &exec,
            fs::Permissions::from_mode(0o755),
        ));
        let image = Fixture::new(slug, "1").build(&self.path("template.AppImage"));
        let mut app = ok(self.install(&image, InstallMode::Library));
        app.install_mode = InstallMode::ExtractUser;
        app.install_path = install_dir;
        app.executable_path = exec;
        app.bin_symlink = None;
        app
    }
}

fn wait_for(path: &Path, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if path.exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

fn exec_lines(desktop: &str) -> Vec<&str> {
    desktop
        .lines()
        .filter_map(|line| line.strip_prefix("Exec="))
        .collect()
}

// --- C3 ---------------------------------------------------------------------------------------

#[test]
fn c3_updating_a_registered_app_replaces_the_file_in_place() {
    let env = Env::new();
    let registered = Fixture::new("Demo App", "1").build(&env.path("My Apps/Demo.AppImage"));
    ok(fs::set_permissions(
        &registered,
        fs::Permissions::from_mode(0o700),
    ));
    let before = ok(env.install(&registered, InstallMode::RegisterInPlace));

    let download = env.paths.cache_dir.join("downloads/Demo-2.AppImage");
    Fixture::new("Demo App", "2").build(&download);
    let new_bytes = ok(fs::read(&download));
    let after = ok(env.install_with(&download, &InstallOptions::for_upgrade(&before))).record;
    ok(fs::remove_file(&download));

    assert_eq!(after.id, before.id);
    assert_eq!(after.version, "2");
    assert_eq!(after.install_path, before.install_path);
    assert_eq!(ok(fs::read(&registered)), new_bytes);
    assert_eq!(mode_of(&registered) & 0o111, 0o111);
    let link = after.bin_symlink.clone().unwrap_or_default();
    assert_eq!(ok(fs::canonicalize(link)), after.install_path);
    // No staging directory is left next to the user's file.
    assert_eq!(ok(fs::read_dir(env.path("My Apps"))).count(), 1);
}

#[test]
fn c3_cached_downloads_replace_in_place_even_without_a_target() {
    let env = Env::new();
    let registered = Fixture::new("Demo", "1").build(&env.path("Demo.AppImage"));
    ok(env.install(&registered, InstallMode::RegisterInPlace));
    let download = env.paths.cache_dir.join("downloads/Demo.AppImage");
    Fixture::new("Demo", "2").build(&download);
    let after = ok(env.install(&download, InstallMode::RegisterInPlace));
    assert_eq!(after.install_path, ok(fs::canonicalize(&registered)));
    assert_eq!(
        ok(inspect_appimage(&registered)).version.as_deref(),
        Some("2")
    );
}

#[test]
fn c3_registering_another_file_leaves_the_first_one_alone() {
    let env = Env::new();
    let first = Fixture::new("Demo", "1").build(&env.path("Demo-1.AppImage"));
    let second = Fixture::new("Demo", "2").build(&env.path("Demo-2.AppImage"));
    ok(env.install(&first, InstallMode::RegisterInPlace));
    let after = ok(env.install(&second, InstallMode::RegisterInPlace));
    assert_eq!(after.install_path, ok(fs::canonicalize(&second)));
    assert_eq!(ok(inspect_appimage(&first)).version.as_deref(), Some("1"));
}

// --- C4, C5, H1 -------------------------------------------------------------------------------

#[test]
fn c4_app_survives_writing_to_stderr_after_the_launcher_returned() {
    let env = Env::new();
    let done = env.path("done");
    let app = env.script_app(
        "chatty",
        &format!(
            "#!/bin/sh\nsleep 0.7\nfor i in 1 2 3; do echo \"log $i\" >&2 || exit 1; done\ntouch '{}'\n",
            done.display()
        ),
    );
    ok(launch_app(&app, &env.paths, &[]));
    assert!(!done.exists(), "the launcher must return first");
    assert!(
        wait_for(&done, Duration::from_secs(10)),
        "the app died on its first write to stderr"
    );
    assert_eq!(
        read(&env.paths.launch_log("chatty")),
        "log 1\nlog 2\nlog 3\n"
    );
}

#[test]
fn immediate_failures_still_report_stderr() {
    let env = Env::new();
    let app = env.script_app("broken", "#!/bin/sh\necho 'no fuse here' >&2\nexit 3\n");
    let Err(e) = launch_app(&app, &env.paths, &[]) else {
        panic!("launch must fail");
    };
    let message = e.to_string();
    assert!(message.contains("no fuse here"), "{message}");
    assert!(message.contains("Hint:"), "{message}");
}

fn bwrap_works() -> bool {
    let works = Command::new("bwrap")
        .args([
            "--ro-bind",
            "/",
            "/",
            "--unshare-pid",
            "--proc",
            "/proc",
            "true",
        ])
        .status()
        .is_ok_and(|s| s.success());
    if !works {
        eprintln!("skipped: bwrap is missing or not permitted here");
    }
    works
}

#[test]
fn c5_h1_sandboxed_app_outlives_its_launcher_thread_and_keeps_its_settings() {
    if !bwrap_works() {
        return;
    }
    let env = Env::new();
    write(&env.paths.home_dir.join("secret"), "private");
    let mut app = env.script_app(
        "boxed",
        "#!/bin/sh\n[ -e \"$HOME/secret\" ] && exit 1\nsleep 1.2\necho \"$APPDIR\" > \"$HOME/settings\"\n",
    );
    app.launch_profile.sandbox.enabled = true;

    // `--die-with-parent` fires when the spawning thread ends, not only the process.
    let paths = env.paths.clone();
    let launched = std::thread::spawn({
        let app = app.clone();
        move || launch_app(&app, &paths, &[])
    });
    ok(launched
        .join()
        .unwrap_or_else(|_| panic!("launcher panicked")));

    let settings = env.paths.sandbox_home("boxed").join("settings");
    assert!(
        wait_for(&settings, Duration::from_secs(10)),
        "sandboxed app was killed: {}",
        read(&env.paths.launch_log("boxed"))
    );
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(read(&settings).trim(), app.install_path.to_string_lossy());
    assert!(!env.paths.home_dir.join("settings").exists());

    // The next launch sees the same home, and purging includes it.
    write(
        &app.executable_path,
        "#!/bin/sh\n[ -s \"$HOME/settings\" ]\n",
    );
    ok(launch_app(&app, &env.paths, &[]));
    assert!(
        find_user_data_leftovers(&env.paths, "Boxed", "boxed")
            .iter()
            .any(|item| item.path == env.paths.sandbox_home("boxed"))
    );
}

// --- C6, M5 -----------------------------------------------------------------------------------

#[test]
fn c6_custom_mode_refuses_a_directory_it_does_not_own() {
    let env = Env::new();
    let projects = env.path("Projects");
    let thesis = projects.join("demo-app/thesis.txt");
    write(&thesis, "years of work");
    let image = Fixture::new("Demo App", "1").build(&env.path("demo.AppImage"));
    let custom = InstallMode::Custom {
        dir: projects.clone(),
    };

    assert!(env.install(&image, custom.clone()).is_err());
    assert_eq!(read(&thesis), "years of work");
    assert_eq!(env.apps(), []);
    assert!(!env.paths.user_bin_dir.join("demo-app").exists());

    // Our own directory can still be upgraded.
    ok(fs::rename(
        projects.join("demo-app"),
        projects.join("thesis"),
    ));
    let first = ok(env.install(&image, custom.clone()));
    let newer = Fixture::new("Demo App", "2").build(&env.path("demo2.AppImage"));
    let second = ok(env.install(&newer, custom));
    assert_eq!(second.install_path, first.install_path);
    assert!(second.executable_path.is_file());

    // A nested target would be deleted together with the old version.
    let nested = InstallMode::Custom {
        dir: second.install_path.clone(),
    };
    assert!(env.install(&newer, nested).is_err());
    assert!(second.executable_path.is_file());
}

#[test]
fn m5_custom_directory_is_stored_as_an_absolute_path() {
    let env = Env::new();
    ok(fs::create_dir_all(env.path("a/b")));
    let image = Fixture::new("Demo", "1").build(&env.path("demo.AppImage"));
    let app = ok(env.install(
        &image,
        InstallMode::Custom {
            dir: env.path("a/b/../b"),
        },
    ));
    let expected = ok(fs::canonicalize(env.path("a/b")));
    assert_eq!(app.install_path, expected.join("demo"));
    assert_eq!(app.install_mode, InstallMode::Custom { dir: expected });

    let missing = InstallMode::Custom {
        dir: env.path("missing"),
    };
    assert!(matches!(
        env.install(&image, missing),
        Err(AimError::Operation(_))
    ));
}

// --- H3 ---------------------------------------------------------------------------------------

#[test]
fn h3_user_scripts_in_local_bin_are_never_touched() {
    let env = Env::new();
    let image = Fixture::new("mytool", "1").build(&env.path("mytool.AppImage"));
    let script = env.paths.user_bin_dir.join("mytool");
    write(&script, "#!/bin/sh\necho mine\n");

    for mode in [
        InstallMode::Library,
        InstallMode::ExtractUser,
        InstallMode::RegisterInPlace,
    ] {
        assert!(env.install(&image, mode).is_err());
        assert_eq!(read(&script), "#!/bin/sh\necho mine\n");
    }
    assert_eq!(env.apps(), []);
    // A rejected install leaves no copy behind.
    assert_eq!(ok(fs::read_dir(&env.paths.library_dir)).count(), 0);
    assert_eq!(ok(fs::read_dir(&env.paths.user_apps_dir)).count(), 0);

    // A script that replaced our launcher later survives the uninstall.
    ok(fs::remove_file(&script));
    let app = ok(env.install(&image, InstallMode::Library));
    ok(fs::remove_file(&script));
    write(&script, "mine again");
    ok(uninstall_app(&env.paths, &env.db, &app, false));
    assert_eq!(read(&script), "mine again");
}

// --- H5, H7 -----------------------------------------------------------------------------------

#[test]
fn h5_upgrading_from_a_different_app_is_rejected() {
    let env = Env::new();
    let demo = Fixture::new("Demo", "1").build(&env.path("demo.AppImage"));
    let other = Fixture::new("Krita", "5").build(&env.path("krita.AppImage"));
    let app = ok(env.install(&demo, InstallMode::Library));

    let mut options = InstallOptions::for_upgrade(&app);
    assert!(matches!(
        env.install_with(&other, &options),
        Err(AimError::AppMismatch { .. })
    ));
    assert_eq!(env.apps(), std::slice::from_ref(&app));

    // A confirmed rename updates the same app instead of adding a second one.
    options.force_target = true;
    let renamed = ok(env.install_with(&other, &options)).record;
    assert_eq!((renamed.id, renamed.slug.as_str()), (app.id, "demo"));
    assert_eq!(renamed.name, "Krita");
    assert_eq!(env.apps().len(), 1);
}

#[test]
fn h7_turkish_and_non_latin_names_install_and_upgrade() {
    let env = Env::new();
    let turkish = Fixture::new("türkçe-uygulama", "1").build(&env.path("t.AppImage"));
    assert_eq!(
        ok(env.install(&turkish, InstallMode::Library)).slug,
        "turkce-uygulama"
    );

    let wechat = Fixture::new("微信", "1").build(&env.path("微信.AppImage"));
    let first = ok(env.install(&wechat, InstallMode::Library));
    assert!(first.slug.starts_with("app-"), "{}", first.slug);
    // The hash differs in the next version, yet it is still the same app.
    let newer = Fixture::new("微信", "2").build(&env.path("WeChat-2.AppImage"));
    let second = ok(env.install(&newer, InstallMode::Library));
    assert_eq!((second.id, &second.slug), (first.id, &first.slug));

    // Two different apps whose file names collapse to the same slug stay separate.
    let a = Fixture::new("Яндекс", "1").build(&env.path("x/setup.AppImage"));
    let b = Fixture::new("微博", "1").build(&env.path("y/setup.AppImage"));
    let a = ok(env.install(&a, InstallMode::Library));
    let b = ok(env.install(&b, InstallMode::Library));
    assert_ne!(a.id, b.id);
    assert_ne!(a.slug, b.slug);
}

// --- H8, M10 ----------------------------------------------------------------------------------

#[test]
fn h8_scan_separates_certain_from_uncertain_leftovers() {
    let env = Env::new();
    let apps = &env.paths.user_apps_dir;
    write(&apps.join(".tmpA1b2C3/payload/AppRun"), "installing");
    write(&apps.join("unknown/file"), "?");
    write(&apps.join("ours/.aim_managed"), "");
    write(&env.paths.library_dir.join("lost.AppImage"), "x");
    let own_entry = env.paths.user_desktop_dir.join("mine.desktop");
    write(
        &own_entry,
        "[Desktop Entry]\nName=Backup\nComment=Backs up everything Managed by AppImage Manager\n",
    );

    let items: Vec<_> = ok(scan_maintenance(&env.paths, &env.db))
        .into_iter()
        .filter(|item| item.path.starts_with(env.tmp.path()))
        .collect();
    let mut kinds: Vec<_> = items
        .iter()
        .map(|item| (item.label.as_str(), item.kind, item.is_auto_cleanable()))
        .collect();
    kinds.sort_by_key(|(label, ..)| *label);
    assert_eq!(
        kinds,
        [
            ("lost.AppImage", LeftoverKind::UntrackedLibraryFile, false),
            ("ours", LeftoverKind::MarkedInstallDir, true),
            ("unknown", LeftoverKind::UnmarkedInstallDir, false),
        ]
    );
    assert_eq!(ok(remove_leftovers(&env.paths, &env.db, &items)), 3);
    assert!(own_entry.exists());
}

// --- H9, M14 ----------------------------------------------------------------------------------

#[test]
fn h9_extraction_strips_special_permission_bits() {
    let env = Env::new();
    let image = Fixture::new("Demo", "1")
        .dir("bin", 0o3777)
        .file("bin/rootme", 0o6777, "x")
        .file("bin/private", 0o200, "x")
        .build(&env.path("demo.AppImage"));
    let app = ok(env.install(&image, InstallMode::ExtractUser));
    assert_eq!(mode_of(&app.install_path.join("bin")), 0o755);
    assert_eq!(mode_of(&app.install_path.join("bin/rootme")), 0o755);
    assert_eq!(mode_of(&app.install_path.join("bin/private")), 0o600);
}

#[test]
fn m14_absolute_links_are_skipped_but_traversal_is_rejected() {
    let env = Env::new();
    let image = Fixture::new("Demo", "1")
        .link("certs", "/etc/ssl/certs")
        .link("run", "AppRun")
        .build(&env.path("demo.AppImage"));
    let app = ok(env.install(&image, InstallMode::ExtractUser));
    assert!(app.install_path.join("certs").symlink_metadata().is_err());
    assert!(app.install_path.join("run").is_file());

    let evil = Fixture::new("Evil", "1")
        .link("up", "../../outside")
        .build(&env.path("evil.AppImage"));
    let offset = ok(inspect_appimage(&evil)).squashfs_offset.unwrap_or(0);
    assert!(matches!(
        extract_squashfs_to(&evil, offset, &env.path("out"), |_| {}),
        Err(AimError::PathTraversal(_))
    ));
}

// --- H2, H10, M6 ------------------------------------------------------------------------------

#[test]
fn h10_m6_installed_entry_keeps_flags_and_passes_validation() {
    let env = Env::new();
    let image = Fixture::new("Demo", "1")
        .desktop(
            "[Desktop Entry]\nType = Application\nName = Demo\nExec = demo --no-sandbox --class=foo %U\nTryExec = demo\nCategories = Utility;\nActions = new;\n\n[Desktop Action new]\nName = New Window\nExec = demo --new-window\n",
        )
        .build(&env.path("demo.AppImage"));

    for sandbox in [false, true] {
        let options = InstallOptions {
            enable_default_sandbox: sandbox,
            ..InstallOptions::new(InstallMode::Library)
        };
        let app = ok(env.install_with(&image, &options)).record;
        let desktop = app.desktop_file.clone().unwrap_or_default();
        let content = read(&desktop);
        let bin = env.paths.user_bin_dir.join("demo");
        let expected = if sandbox {
            // `run` adds the flags of the main entry itself.
            let run = format!("{} run demo --", manager_exec_command());
            [format!("{run} %U"), format!("{run} --new-window")]
        } else {
            let bin = bin.display();
            [
                format!("{bin} --no-sandbox --class=foo %U"),
                format!("{bin} --new-window"),
            ]
        };
        assert_eq!(exec_lines(&content), expected);
        assert!(!content.contains("Exec ="), "{content}");
        if let Ok(out) = Command::new("desktop-file-validate").arg(&desktop).output() {
            let report = String::from_utf8_lossy(&out.stdout).into_owned();
            assert!(out.status.success(), "{report}\n{content}");
        }
        ok(uninstall_app(&env.paths, &env.db, &app, false));
    }
}

// --- M7, M13, LOW -----------------------------------------------------------------------------

#[test]
fn m7_extracted_wrapper_keeps_the_working_directory() {
    let env = Env::new();
    let install_dir = env.path("it's $HOME/app");
    let exec = install_dir.join("AppRun");
    write(&exec, "#!/bin/sh\ncat \"$1\"\n");
    let wrapper = env.path("wrapper");
    write(
        &wrapper,
        &build_wrapper_script("Demo", &install_dir, Path::new("AppRun")),
    );
    for script in [&exec, &wrapper] {
        ok(fs::set_permissions(
            script,
            fs::Permissions::from_mode(0o755),
        ));
    }
    write(&env.path("docs/doc.txt"), "relative");
    let out = ok(Command::new("sh")
        .arg(&wrapper)
        .arg("./doc.txt")
        .current_dir(env.path("docs"))
        .output());
    assert_eq!(String::from_utf8_lossy(&out.stdout), "relative");
}

#[test]
fn m13_qt5_apps_with_a_wayland_plugin_are_not_forced_to_x11() {
    let env = Env::new();
    let qt5 = |file: &str| {
        Fixture::new("Demo", "1")
            .file("libQt5Core.so.5", 0o644, "")
            .dir("plugins", 0o755)
            .dir("plugins/platforms", 0o755)
            .file("plugins/platforms/libqxcb.so", 0o644, "")
            .build(&env.path(file))
    };
    assert!(ok(inspect_appimage(&qt5("a.AppImage"))).qt5_needs_xcb_fallback);

    let with_wayland = Fixture::new("Demo", "1")
        .file("libQt5Core.so.5", 0o644, "")
        .dir("plugins", 0o755)
        .dir("plugins/platforms", 0o755)
        .file("plugins/platforms/libqxcb.so", 0o644, "")
        .file("plugins/platforms/libqwayland-generic.so", 0o644, "")
        .build(&env.path("b.AppImage"));
    assert!(!ok(inspect_appimage(&with_wayland)).qt5_needs_xcb_fallback);
}

#[test]
fn failed_integration_restores_the_previous_version() {
    let env = Env::new();
    let v1 = Fixture::new("Demo", "1").build(&env.path("1.AppImage"));
    let v2 = Fixture::new("Demo", "2").build(&env.path("2.AppImage"));
    // A directory where the desktop file belongs makes the last integration step fail.
    let blocker = env
        .paths
        .user_desktop_dir
        .join("appimagemanager-demo.desktop");
    ok(fs::create_dir_all(blocker.join("x")));
    assert!(env.install(&v1, InstallMode::Library).is_err());
    assert_eq!(ok(fs::read_dir(&env.paths.library_dir)).count(), 0);
    assert!(!env.paths.user_bin_dir.join("demo").is_symlink());

    ok(fs::remove_dir_all(&blocker));
    let app = ok(env.install(&v1, InstallMode::Library));
    let link = env.paths.user_bin_dir.join("demo");
    ok(fs::remove_file(&blocker));
    ok(fs::create_dir_all(blocker.join("x")));
    for mode in [InstallMode::Library, InstallMode::ExtractUser] {
        assert!(env.install(&v2, mode).is_err());
        assert_eq!(ok(fs::read_link(&link)), app.install_path);
        assert_eq!(
            ok(inspect_appimage(&app.install_path)).version.as_deref(),
            Some("1")
        );
        assert_eq!(ok(fs::read_dir(&env.paths.user_apps_dir)).count(), 0);
    }
}

#[test]
fn purge_respects_custom_xdg_roots_and_shared_directories() {
    let tmp = ok(TempDir::new());
    let config = tmp.path().join("xdg/config");
    let paths = AppPaths::from_roots(
        tmp.path().join("home"),
        &config,
        &tmp.path().join("xdg/data"),
        &tmp.path().join("xdg/cache"),
    );
    ok(paths.ensure_base_dirs());
    write(&config.join("obsidian/state"), "x");
    let found = find_user_data_leftovers(&paths, "Obsidian", "obsidian");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].path, config.join("obsidian"));
    // `applications` and `icons` exist in the data root and belong to every app.
    assert_eq!(find_user_data_leftovers(&paths, "Icons", "icons"), []);
}

#[test]
fn disk_usage_measures_what_is_on_disk() {
    let env = Env::new();
    let deep = "d/".repeat(12);
    let mut fixture = Fixture::new("Demo", "1").file("data", 0o644, &"x".repeat(5000));
    for depth in 1..=12 {
        fixture = fixture.dir(deep[..depth * 2].trim_end_matches('/'), 0o755);
    }
    let image = fixture
        .file(&format!("{deep}deep"), 0o644, &"y".repeat(7000))
        .build(&env.path("demo.AppImage"));

    let registered = ok(env.install(&image, InstallMode::RegisterInPlace));
    assert_eq!(disk_usage(&registered), 0);
    let library = ok(env.install(&image, InstallMode::Library));
    assert_eq!(disk_usage(&library), ok(fs::metadata(&image)).len());
    let extracted = ok(env.install(&image, InstallMode::ExtractUser));
    assert!(disk_usage(&extracted) > 12_000);
}

#[test]
fn settings_written_before_the_library_view_options_still_load() {
    let env = Env::new();
    // `confirm_on_exit` was never used and is gone, but older files still contain it.
    write(
        &env.paths.settings_file,
        "language = \"tr\"\nconfirm_on_exit = true\n",
    );
    let settings = ok(aim_core::load_settings(&env.paths.settings_file));
    assert_eq!(
        settings,
        Settings {
            language: "tr".into(),
            ..Settings::default()
        }
    );
}

#[test]
fn dangling_link_of_a_deleted_app_does_not_block_reinstalling() {
    let env = Env::new();
    let link = env.paths.user_bin_dir.join("demo");
    ok(symlink(env.paths.library_dir.join("demo.AppImage"), &link));
    let image = Fixture::new("Demo", "1").build(&env.path("demo.AppImage"));
    ok(env.install(&image, InstallMode::Library));
    assert!(link.exists());
}

// --- Wave 3: N2 -------------------------------------------------------------------------------

#[test]
fn n2_upstream_flags_and_environment_reach_the_app_exactly_once() {
    let env = Env::new();
    let out = env.path("received");
    let image = Fixture::new("Demo", "1")
        .desktop(
            "[Desktop Entry]\nType=Application\nName=Demo\nExec=env FOO=bar demo --no-sandbox --class=foo %F\n",
        )
        .file(
            "usr-bin-demo",
            0o755,
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"FOO=$FOO\" \"$@\" > '{0}.tmp'\nmv '{0}.tmp' '{0}'\n",
                out.display()
            ),
        )
        .build(&env.path("demo.AppImage"));
    let mut app = ok(env.install(&image, InstallMode::ExtractUser));
    assert_eq!(app.exec_args, ["--no-sandbox", "--class=foo"]);
    assert_eq!(app.exec_env.get("FOO").map(String::as_str), Some("bar"));
    assert_eq!(env.apps(), std::slice::from_ref(&app), "must be persisted");
    ok(fs::copy(
        app.install_path.join("usr-bin-demo"),
        &app.executable_path,
    ));

    let received = |app: &AppRecord, args: &[&str]| {
        let _ = fs::remove_file(&out);
        let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        ok(launch_app(app, &env.paths, &args));
        assert!(wait_for(&out, Duration::from_secs(10)), "app did not run");
        read(&out)
    };
    assert_eq!(
        received(&app, &["a b"]),
        "FOO=bar\n--no-sandbox\n--class=foo\na b\n"
    );
    let desktop = app.desktop_file.clone().unwrap_or_default();
    let bin = app.bin_symlink.clone().unwrap_or_default();
    let menu = format!("env FOO=bar {} --no-sandbox --class=foo %F", bin.display());
    assert_eq!(exec_lines(&read(&desktop)), [menu.as_str()]);

    // The user's profile comes later and therefore wins.
    app.launch_profile.extra_args = vec!["--class=mine".into()];
    app.launch_profile
        .env_vars
        .insert("FOO".into(), "mine".into());
    assert_eq!(
        received(&app, &["x"]),
        "FOO=mine\n--no-sandbox\n--class=foo\n--class=mine\nx\n"
    );

    // Sandboxed, the menu goes through `run`, which adds everything.
    app.launch_profile.sandbox.enabled = true;
    ok(update_desktop_exec_in_place(
        &desktop,
        &app.slug,
        &bin,
        &app.launch_profile,
    ));
    assert_eq!(
        exec_lines(&read(&desktop)),
        [format!("{} run demo -- %F", manager_exec_command())]
    );
    if bwrap_works() {
        let plan = ok(build_launch_plan(&app, &env.paths, &["x".to_owned()]));
        assert_eq!(plan.env.get("FOO").map(String::as_str), Some("mine"));
        let count = |flag: &str| plan.args.iter().filter(|arg| *arg == flag).count();
        assert_eq!((count("--no-sandbox"), count("--class=foo")), (1, 1));
        assert!(plan.args.ends_with(&[
            "--no-sandbox".into(),
            "--class=foo".into(),
            "--class=mine".into(),
            "x".into()
        ]));
    }
}

#[test]
fn n2_upgrades_replace_the_upstream_flags() {
    let env = Env::new();
    let build = |version: &str, exec: &str| {
        Fixture::new("Demo", version)
            .desktop(&format!(
                "[Desktop Entry]\nType=Application\nName=Demo\nX-AppImage-Version={version}\nExec={exec}\n"
            ))
            .build(&env.path(&format!("{version}.AppImage")))
    };
    let old = ok(env.install(&build("1", "env A=1 demo --old %U"), InstallMode::Library));
    let new = ok(env.install(&build("2", "demo --new %U"), InstallMode::Library));
    assert_eq!(new.id, old.id);
    assert_eq!(new.exec_args, ["--new"]);
    assert!(new.exec_env.is_empty());
    assert_eq!(env.apps(), [new]);
}

// --- Wave 3: N4 -------------------------------------------------------------------------------

#[test]
fn n4_concurrent_installs_of_one_app_are_serialized() {
    for mode in [InstallMode::ExtractUser, InstallMode::Library] {
        let env = Env::new();
        let images: Vec<PathBuf> = (0..10)
            .map(|n| {
                Fixture::new("Demo", &n.to_string())
                    .file("payload", 0o644, &format!("{n}").repeat(50_000))
                    .build(&env.path(&format!("{n}.AppImage")))
            })
            .collect();
        let results: Vec<Result<InstallResult>> = std::thread::scope(|scope| {
            let workers: Vec<_> = images
                .iter()
                .map(|image| {
                    let (paths, options) = (&env.paths, InstallOptions::new(mode.clone()));
                    scope.spawn(move || {
                        let db = Database::open(&paths.database_file)?;
                        install_appimage(paths, &db, image, &options, |_| {})
                    })
                })
                .collect();
            workers
                .into_iter()
                .map(|w| w.join().unwrap_or_else(|_| panic!("worker panicked")))
                .collect()
        });
        let installed: Vec<_> = results.into_iter().map(ok).collect();
        assert_eq!(installed.iter().filter(|res| !res.was_upgrade).count(), 1);

        // Whoever came last, the record and the files on disk describe the same version.
        let apps = env.apps();
        let [app] = apps.as_slice() else {
            panic!("expected one app, found {}", apps.len());
        };
        assert!(installed.iter().all(|res| res.record.id == app.id));
        assert!(check_app_health(app).is_ok());
        if mode == InstallMode::ExtractUser {
            assert_eq!(
                read(&app.install_path.join("payload")),
                app.version.repeat(50_000)
            );
            assert_eq!(ok(fs::read_dir(&env.paths.user_apps_dir)).count(), 1);
        } else {
            assert_eq!(
                ok(inspect_appimage(&app.install_path)).version.as_ref(),
                Some(&app.version)
            );
            assert_eq!(ok(fs::read_dir(&env.paths.library_dir)).count(), 1);
        }
    }
}

#[test]
fn n4_operations_act_on_the_current_state_rather_than_a_stale_snapshot() {
    let env = Env::new();
    let image = Fixture::new("Demo", "1").build(&env.path("demo.AppImage"));

    // Scanned while an install was still running, cleaned after it finished.
    let library = ok(env.install(&image, InstallMode::Library));
    write(&env.paths.sandbox_home("demo").join("settings"), "x");
    ok(env.db.delete_app(library.id));
    let stale: Vec<_> = ok(scan_maintenance(&env.paths, &env.db))
        .into_iter()
        .filter(|item| item.path.starts_with(env.tmp.path()))
        .collect();
    assert_eq!(stale.len(), 3, "{stale:?}");
    ok(env.db.upsert_app(&library));
    assert_eq!(ok(remove_leftovers(&env.paths, &env.db, &stale)), 0);
    assert!(check_app_health(&library).is_ok());

    // The app moved to another mode after the caller had read its record.
    let extracted = ok(env.install(&image, InstallMode::ExtractUser));
    ok(uninstall_app(&env.paths, &env.db, &library, false));
    assert!(!extracted.install_path.exists());
    assert!(matches!(
        uninstall_app(&env.paths, &env.db, &library, false),
        Err(AimError::NotFound(_))
    ));
}

// --- Wave 3: LOW ------------------------------------------------------------------------------

#[test]
fn sandbox_data_is_reported_after_uninstall_and_purged_on_request() {
    let env = Env::new();
    let image = Fixture::new("Demo", "1").build(&env.path("demo.AppImage"));
    let home = env.paths.sandbox_home("demo");
    let found = || {
        ok(scan_maintenance(&env.paths, &env.db))
            .into_iter()
            .filter(|item| item.path == home)
            .collect::<Vec<_>>()
    };

    let app = ok(env.install(&image, InstallMode::Library));
    write(&home.join("settings"), "12345");
    assert!(found().is_empty(), "the app is still installed");

    ok(uninstall_app(&env.paths, &env.db, &app, false));
    let orphans = found();
    assert_eq!(orphans.len(), 1);
    assert_eq!(orphans[0].kind, LeftoverKind::UserConfigData);
    assert_eq!(orphans[0].size_bytes, 5);
    assert!(!orphans[0].is_auto_cleanable(), "it holds the user's data");
    assert_eq!(ok(remove_leftovers(&env.paths, &env.db, &orphans)), 1);
    assert!(!home.exists());

    let app = ok(env.install(&image, InstallMode::Library));
    write(&home.join("settings"), "x");
    let purged = ok(uninstall_app(&env.paths, &env.db, &app, true));
    assert_eq!(purged.removed_user_data, std::slice::from_ref(&home));
    assert_eq!(found(), []);
}

#[test]
fn icons_of_migrated_v1_apps_are_found_and_removed() {
    let env = Env::new();
    let icon = |rel: &str| env.paths.user_hicolor_dir.join(rel);
    for rel in [
        "128x128/apps/org.demo.App.png",
        "scalable/apps/org.demo.App.svg",
        "128x128/apps/no_icon_name.png",
        "128x128/apps/org.demo.App.Other.png",
        "128x128/apps/org.demo.App.txt",
        "128x128/mimetypes/org.demo.App.png",
        "128x128/apps/systemwide.png",
    ] {
        write(&icon(rel), "x");
    }
    let entry = |name: &str, extra: serde_json::Value| {
        let mut entry = serde_json::json!({
            "name": name,
            "install_path": env.path(&format!("v1/{name}")),
            "icon_path": null,
        });
        if let (Some(entry), Some(extra)) = (entry.as_object_mut(), extra.as_object()) {
            entry.extend(extra.clone());
        }
        entry
    };
    let v1 = serde_json::json!({ "installed_apps": [
        entry("Demo", serde_json::json!({ "icon_name": "org.demo.App" })),
        entry("No Icon Name", serde_json::json!({
            "icon_name": null,
            "executable_symlink": env.paths.user_bin_dir.join("no_icon_name"),
        })),
        entry("Systemwide", serde_json::json!({
            "icon_name": "systemwide", "install_mode": "system", "requires_root": true,
        })),
        entry("Odd", serde_json::json!({ "icon_name": "../apps/org.demo.App" })),
    ]});
    write(&env.paths.v1_installed_json, &v1.to_string());
    assert_eq!(ok(migrate_v1_if_present(&env.paths, &env.db)), 4);

    let get = |slug: &str| match ok(env.db.get_by_slug(slug)) {
        Some(app) => app,
        None => panic!("{slug} was not migrated"),
    };
    let demo = get("demo");
    assert_eq!(
        demo.installed_icons,
        [
            icon("128x128/apps/org.demo.App.png"),
            icon("scalable/apps/org.demo.App.svg")
        ]
    );
    assert_eq!(
        get("no-icon-name").installed_icons,
        [icon("128x128/apps/no_icon_name.png")]
    );
    // The root helper refuses paths in a home directory.
    assert_eq!(get("systemwide").installed_icons, [] as [&Path; 0]);
    assert_eq!(get("odd").installed_icons, [] as [&Path; 0]);

    ok(uninstall_app(&env.paths, &env.db, &demo, false));
    assert!(demo.installed_icons.iter().all(|path| !path.exists()));
    assert!(icon("128x128/apps/org.demo.App.Other.png").exists());
}

#[test]
fn only_abandoned_partial_downloads_are_deleted() {
    let env = Env::new();
    let downloads = env.paths.downloads_dir();
    for (name, minutes) in [
        (".tmpDead01", 90),
        (".tmpLive01", 30),
        ("Old.AppImage", 90),
        ("Fresh.AppImage", 30),
        ("unrelated.txt", 90),
    ] {
        write(&downloads.join(name), "x");
        let modified = std::time::SystemTime::now() - Duration::from_secs(minutes * 60);
        let file = ok(fs::File::options().write(true).open(downloads.join(name)));
        ok(file.set_modified(modified));
    }
    remove_stale_downloads(&env.paths);
    assert!(!downloads.join(".tmpDead01").exists());
    assert!(downloads.join(".tmpLive01").exists());
    assert!(!downloads.join("Old.AppImage").exists());
    assert!(downloads.join("Fresh.AppImage").exists());
    assert!(downloads.join("unrelated.txt").exists());
}

#[test]
fn apps_are_found_by_name_in_any_script_and_case() {
    let env = Env::new();
    let image = Fixture::new("Demo", "1").build(&env.path("demo.AppImage"));
    let mut app = ok(env.install(&image, InstallMode::Library));
    for (n, name) in ["Яндекс", "Işık İzle", "Irmak", "ırmak"].iter().enumerate() {
        app.id = uuid::Uuid::from_u128(n as u128);
        app.slug = format!("app-{n}");
        app.name = (*name).to_owned();
        ok(env.db.upsert_app(&app));
    }
    let find = |query: &str| ok(env.db.find_by_query(query)).map(|app| app.name);
    for query in ["яндекс", "ЯНДЕКС", "Яндекс"] {
        assert_eq!(find(query).as_deref(), Some("Яндекс"), "{query}");
    }
    for query in ["ışık izle", "IŞIK İZLE", "işik izle"] {
        assert_eq!(find(query).as_deref(), Some("Işık İzle"), "{query}");
    }
    // The closest spelling wins.
    assert_eq!(find("Irmak").as_deref(), Some("Irmak"));
    assert_eq!(find("irmak").as_deref(), Some("Irmak"));
    assert_eq!(find("ırmak").as_deref(), Some("ırmak"));
    assert_eq!(find("Yandex"), None);
}

// --- Wave 6 -----------------------------------------------------------------------------------

/// The lock file of another process that is in the middle of an operation.
fn hold_lock(env: &Env) -> fs::File {
    let file = ok(fs::File::create(env.paths.data_dir.join(".aim.lock")));
    ok(file.lock());
    file
}

#[test]
fn l2_staging_of_killed_installs_is_deleted_once_nothing_is_running() {
    let env = Env::new();
    let image = Fixture::new("Demo", "1").build(&env.path("demo.AppImage"));
    let app = ok(env.install(&image, InstallMode::ExtractUser));
    let extracting = env.paths.user_apps_dir.join(".tmpDead01");
    let copying = env.paths.library_dir.join(".tmpDead02");
    let own_file = env.paths.user_apps_dir.join("notes.txt");
    let litter = || {
        write(&extracting.join("payload/usr/bin/demo"), "half");
        write(&copying.join("payload"), "half");
        write(&own_file, "mine");
    };
    let scan = || {
        ok(scan_maintenance(&env.paths, &env.db))
            .into_iter()
            .filter(|item| item.path.starts_with(env.tmp.path()))
            .collect::<Vec<_>>()
    };

    litter();
    let running = hold_lock(&env);
    assert_eq!(scan(), []);
    assert!(extracting.exists() && copying.exists(), "still in use");
    ok(running.unlock());

    let operations: [(&str, &dyn Fn()); 4] = [
        ("scan", &|| assert_eq!(scan(), [])),
        ("clean", &|| {
            assert_eq!(ok(remove_leftovers(&env.paths, &env.db, &[])), 0);
        }),
        ("install", &|| {
            ok(env.install(&image, InstallMode::ExtractUser));
        }),
        ("uninstall", &|| {
            ok(uninstall_app(&env.paths, &env.db, &app, false));
        }),
    ];
    for (name, run) in operations {
        litter();
        run();
        assert!(!extracting.exists() && !copying.exists(), "{name}");
        assert_eq!(read(&own_file), "mine", "{name}");
        assert_eq!(app.install_path.exists(), name != "uninstall", "{name}");
    }
}

#[test]
fn l2_an_upgrade_killed_between_its_two_renames_gets_the_old_version_back() {
    let env = Env::new();
    let image = Fixture::new("Demo", "1").build(&env.path("demo.AppImage"));
    let app = ok(env.install(&image, InstallMode::ExtractUser));
    let staging = env.paths.user_apps_dir.join(".tmpDead01");
    write(&staging.join("payload/AppRun"), "new");
    ok(fs::create_dir(staging.join("previous")));
    ok(fs::rename(&app.install_path, staging.join("previous/demo")));
    assert!(!check_app_health(&app).is_ok());

    ok(scan_maintenance(&env.paths, &env.db));
    assert!(check_app_health(&app).is_ok());
    assert!(!staging.exists());
}
