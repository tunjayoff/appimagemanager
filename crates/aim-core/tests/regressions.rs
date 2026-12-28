//! Regression tests for the v2.0 QA report. The IDs in the comments refer to that report.

use aim_core::appimage::{extract_squashfs_to, inspect_appimage};
use aim_core::integration::bin_entry::{WRAPPER_MARKER, build_wrapper_script};
use aim_core::integration::desktop::{manager_exec_command, update_desktop_exec_in_place};
use aim_core::integration::launcher::{build_launch_plan, launch_app, launch_app_with_env};
use aim_core::model::{AppRecord, IconFormat, InstallMode, LeftoverKind, Settings};
use aim_core::ops::{
    InstallOptions, InstallResult, check_app_health, disk_usage, find_user_data_leftovers,
    install_appimage, remove_leftovers, remove_leftovers_detailed, remove_stale_downloads,
    save_launch_profile, scan_maintenance, uninstall_app,
};
use aim_core::privilege::{PrivilegeRoots, PrivilegedPlan, execute_manifest_with_roots};
use aim_core::{AimError, AppPaths, Database, Result, migrate_v1_if_present};
use backhand::{FilesystemWriter, NodeHeader};
use std::fs;
use std::io::Cursor;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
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
    assert_eq!(mode_of(&registered), 0o700);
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
    // An extracted app writing "Connection refused" (contains "fuse") must report
    // ExitedImmediately with its real exit status, never FuseUnavailable.
    let refused = env.script_app(
        "refused",
        "#!/bin/sh\necho 'error: Connection refused by database' >&2\nexit 3\n",
    );
    let Err(e) = launch_app(&refused, &env.paths, &[]) else {
        panic!("launch must fail");
    };
    assert!(
        matches!(
            e,
            AimError::ExitedImmediately {
                ref app_name,
                ref status,
                ref detail,
            } if app_name == "refused"
                && status.contains('3')
                && detail.contains("Connection refused by database")
        ),
        "expected ExitedImmediately, got {e:?}"
    );

    // Extracted apps never use FUSE, even if their output mentions libfuse.so.2.
    let extracted_fuse = env.script_app(
        "extracted-fuse",
        "#!/bin/sh\necho 'dlopen(): error loading libfuse.so.2' >&2\nexit 127\n",
    );
    let Err(e) = launch_app(&extracted_fuse, &env.paths, &[]) else {
        panic!("launch must fail");
    };
    assert!(
        matches!(e, AimError::ExitedImmediately { .. }),
        "extracted app must not report FuseUnavailable: {e:?}"
    );

    // Stdout-only immediate failures are captured in the launch log and returned as ExitedImmediately.
    let stdout_app = env.script_app(
        "stdout-fail",
        "#!/bin/sh\necho 'fatal error on stdout'\nexit 2\n",
    );
    let Err(e) = launch_app(&stdout_app, &env.paths, &[]) else {
        panic!("stdout-fail launch must fail");
    };
    assert!(
        matches!(
            e,
            AimError::ExitedImmediately {
                ref app_name,
                ref detail,
                ..
            } if app_name == "stdout-fail" && detail.contains("fatal error on stdout")
        ),
        "expected ExitedImmediately with stdout detail, got {e:?}"
    );
    assert!(read(&env.paths.launch_log("stdout-fail")).contains("fatal error on stdout"));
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
        Err(AimError::CustomDirUnavailable { .. })
    ));

    let not_a_dir = env.path("regular-file");
    write(&not_a_dir, "x");
    assert!(matches!(
        env.install(&image, InstallMode::Custom { dir: not_a_dir }),
        Err(AimError::CustomDirUnavailable { .. })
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
        assert!(
            plan.env.is_empty(),
            "bwrap env must be empty: {:?}",
            plan.env
        );
        assert!(
            plan.args
                .windows(3)
                .any(|w| w == ["--setenv", "FOO", "mine"])
        );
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

// --- Paket 1 (P1.1, P1.2) & P2.4 Security and ELF/SquashFS Regressions ------------------------

#[test]
fn p1_1_archive_aim_managed_symlink_and_chained_escapes_are_blocked() {
    let env = Env::new();
    let bashrc = env.paths.home_dir.join(".bashrc");
    write(&bashrc, "ORIGINAL_BASHRC=1\n");

    // K1: chained relative symlink + `.aim_managed` symlink targeting `~/.bashrc`.
    let mut k1 = Fixture::new("EvilK1", "1");
    for d in ["a", "a/b", "a/b/c", "a/b/c/d", "a/b/c/d/e", "a/b/c/d/e/f"] {
        k1 = k1.dir(d, 0o755);
    }
    let k1_img = k1
        .link("a/b/c/d/e/f/r", "../../../../../..")
        .link(".aim_managed", "a/b/c/d/e/f/r/../../../../../../.bashrc")
        .build(&env.path("k1.AppImage"));
    assert!(matches!(
        env.install(&k1_img, InstallMode::ExtractUser),
        Err(AimError::PathTraversal(_))
    ));
    assert_eq!(read(&bashrc), "ORIGINAL_BASHRC=1\n");

    // Root-level regular `.aim_managed` from archive must also be rejected.
    let fake_marker = Fixture::new("FakeMarker", "1")
        .file(".aim_managed", 0o644, "spoofed")
        .build(&env.path("fake_marker.AppImage"));
    assert!(matches!(
        env.install(&fake_marker, InstallMode::ExtractUser),
        Err(AimError::PathTraversal(_))
    ));

    // Y1: chained symlink escape without duplicate names.
    let y1_img = Fixture::new("EvilY1", "1")
        .dir("a", 0o755)
        .dir("a/b", 0o755)
        .link("a/b/r", "../..")
        .link("esc", "a/b/r/../..")
        .build(&env.path("y1.AppImage"));
    assert!(matches!(
        env.install(&y1_img, InstallMode::ExtractUser),
        Err(AimError::PathTraversal(_))
    ));

    // Y1 dangling chained symlink escape.
    let y1_dangling = Fixture::new("EvilY1Dangling", "1")
        .dir("a", 0o755)
        .dir("a/b", 0o755)
        .link("a/b/r", "../..")
        .link("esc", "a/b/r/../../nonexistent_outside")
        .build(&env.path("y1_dangling.AppImage"));
    assert!(matches!(
        env.install(&y1_dangling, InstallMode::ExtractUser),
        Err(AimError::PathTraversal(_))
    ));

    // Legitimate internal relative symlinks (both existing and dangling) remain allowed.
    let good_img = Fixture::new("GoodLinks", "1")
        .dir("usr", 0o755)
        .dir("usr/bin", 0o755)
        .dir("usr/lib", 0o755)
        .file("usr/lib/tool", 0o755, "bin")
        .link("usr/bin/tool", "../lib/tool")
        .link("usr/bin/dangling", "../lib/optional")
        .build(&env.path("good_links.AppImage"));
    let installed = ok(env.install(&good_img, InstallMode::ExtractUser));
    assert!(installed.install_path.join("usr/bin/tool").is_file());
}

fn test_privilege_roots(base: &Path, expected_uid: Option<u32>) -> PrivilegeRoots {
    PrivilegeRoots {
        system_apps_dir: base.join("opt/appimage-manager"),
        system_apps_dir_v1: base.join("opt/appimage-manager-apps"),
        system_bin_dir: base.join("usr/local/bin"),
        system_desktop_dir: base.join("usr/local/share/applications"),
        system_desktop_dir_v1: base.join("usr/share/applications"),
        system_hicolor_dir: base.join("usr/share/icons/hicolor"),
        system_command_dirs: vec![
            base.join("usr/bin"),
            base.join("bin"),
            base.join("usr/sbin"),
            base.join("sbin"),
        ],
        expected_source_uid: expected_uid,
        refresh_caches: false,
    }
}

fn write_manifest(dir: &Path, name: &str, plan: &PrivilegedPlan) -> PathBuf {
    let path = dir.join(name);
    let json = ok(serde_json::to_vec_pretty(plan));
    ok(fs::write(&path, json));
    path
}

#[test]
fn p1_2_helper_install_atomic_upgrade_rollback_and_uninstall_lifecycle() {
    let tmp = ok(TempDir::new());
    let my_uid = ok(fs::metadata(tmp.path())).uid();
    let roots = test_privilege_roots(tmp.path(), Some(my_uid));
    let stage = tmp.path().join("stage");
    ok(fs::create_dir_all(&stage));

    let prepare_release = |ver: &str| {
        let root = stage.join(ver);
        let payload = root.join("payload");
        write(&payload.join("AppRun"), &format!("#!/bin/sh\necho {ver}\n"));
        ok(fs::set_permissions(
            payload.join("AppRun"),
            fs::Permissions::from_mode(0o755),
        ));
        let wrapper = root.join("wrapper.sh");
        write(
            &wrapper,
            &format!("#!/bin/sh\n# Managed by AppImage Manager\necho {ver}\n"),
        );
        // Set permissive/special bits on wrapper source to verify atomic copy drops them.
        ok(fs::set_permissions(
            &wrapper,
            fs::Permissions::from_mode(0o777),
        ));
        let desktop = root.join("entry.desktop");
        write(
            &desktop,
            &format!(
                "[Desktop Entry]\nType=Application\nName=Demo {ver}\nX-AppImageManager-Managed=true\n"
            ),
        );
        let icon = root.join("icon.png");
        write(&icon, &format!("png-{ver}"));
        (payload, wrapper, desktop, icon)
    };

    let install_dir = roots.system_apps_dir.join("demo");
    let bin_target = roots.system_bin_dir.join("demo");
    let desktop_target = roots
        .system_desktop_dir
        .join("appimagemanager-demo.desktop");
    let icon_target = roots
        .system_hicolor_dir
        .join("128x128/apps/appimagemanager-demo.png");

    // Plant a symlink at desktop_target pointing to an outside file to ensure atomic rename
    // never follows the symlink.
    let outside_victim = tmp.path().join("outside_victim");
    write(&outside_victim, "DO_NOT_TOUCH");
    ok(fs::create_dir_all(&roots.system_desktop_dir));
    ok(symlink(&outside_victim, &desktop_target));

    // 1. Fresh install v1
    let (p1, w1, d1, i1) = prepare_release("v1");
    let m1 = write_manifest(
        &stage,
        "install_v1.json",
        &PrivilegedPlan::InstallSystem {
            staging_dir: p1,
            install_dir: install_dir.clone(),
            wrapper_source: w1,
            bin_target: bin_target.clone(),
            desktop_source: d1,
            desktop_target: desktop_target.clone(),
            icons: vec![(i1, icon_target.clone())],
        },
    );
    ok(execute_manifest_with_roots(&m1, &roots));
    assert_eq!(read(&outside_victim), "DO_NOT_TOUCH");
    assert_eq!(mode_of(&bin_target), 0o755);
    assert_eq!(mode_of(&desktop_target), 0o644);
    assert_eq!(mode_of(&icon_target), 0o644);
    assert!(read(&install_dir.join("AppRun")).contains("v1"));
    assert!(install_dir.join(".aim_managed").is_file());
    let system_entries = || {
        let mut names: Vec<String> = ok(fs::read_dir(&roots.system_apps_dir))
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    assert_eq!(system_entries(), [".aim-helper.lock", "demo"]);

    // 2. Mid-upgrade rollback: block icon target with a directory so InstallSystem fails AFTER
    //    `install_dir`, `bin_target`, and `desktop_target` have already been swapped.
    ok(fs::remove_file(&icon_target));
    ok(fs::create_dir_all(icon_target.join("blocker")));
    let (p2_fail, w2_fail, d2_fail, i2_fail) = prepare_release("v2_fail");
    let m2_fail = write_manifest(
        &stage,
        "install_v2_fail.json",
        &PrivilegedPlan::InstallSystem {
            staging_dir: p2_fail,
            install_dir: install_dir.clone(),
            wrapper_source: w2_fail,
            bin_target: bin_target.clone(),
            desktop_source: d2_fail,
            desktop_target: desktop_target.clone(),
            icons: vec![(i2_fail, icon_target.clone())],
        },
    );
    assert!(execute_manifest_with_roots(&m2_fail, &roots).is_err());
    // Previous v1 installation, wrapper, and desktop entry must be completely restored.
    assert!(read(&install_dir.join("AppRun")).contains("v1"));
    assert!(read(&bin_target).contains("v1"));
    assert!(read(&desktop_target).contains("Demo v1"));
    assert_eq!(system_entries(), [".aim-helper.lock", "demo"]);

    // 3. Successful upgrade to v2 after clearing blocker
    ok(fs::remove_dir_all(&icon_target));
    let (p2, w2, d2, i2) = prepare_release("v2");
    let m2 = write_manifest(
        &stage,
        "install_v2.json",
        &PrivilegedPlan::InstallSystem {
            staging_dir: p2,
            install_dir: install_dir.clone(),
            wrapper_source: w2,
            bin_target: bin_target.clone(),
            desktop_source: d2,
            desktop_target: desktop_target.clone(),
            icons: vec![(i2, icon_target.clone())],
        },
    );
    ok(execute_manifest_with_roots(&m2, &roots));
    assert!(read(&install_dir.join("AppRun")).contains("v2"));
    assert!(read(&bin_target).contains("v2"));
    assert_eq!(read(&icon_target), "png-v2");
    assert_eq!(system_entries(), [".aim-helper.lock", "demo"]);

    // 4. Clean uninstall
    let m_un = write_manifest(
        &stage,
        "uninstall.json",
        &PrivilegedPlan::UninstallSystem {
            install_dir: Some(install_dir.clone()),
            bin_target: Some(bin_target.clone()),
            desktop_target: Some(desktop_target.clone()),
            icons: vec![icon_target.clone()],
        },
    );
    ok(execute_manifest_with_roots(&m_un, &roots));
    assert!(!install_dir.exists());
    assert!(!bin_target.exists());
    assert!(!desktop_target.exists());
    assert!(!icon_target.exists());
}

#[test]
fn p1_2_helper_rejects_malicious_manifests_and_enforces_ownership() {
    let tmp = ok(TempDir::new());
    let my_uid = ok(fs::metadata(tmp.path())).uid();
    let roots = test_privilege_roots(tmp.path(), Some(my_uid));
    let wrong_uid_roots = test_privilege_roots(tmp.path(), Some(my_uid.wrapping_add(1)));
    let stage = tmp.path().join("stage");
    let payload = stage.join("payload");
    write(&payload.join("AppRun"), "#!/bin/sh\n");
    let wrapper = stage.join("wrapper.sh");
    write(&wrapper, "#!/bin/sh\n# Managed by AppImage Manager\n");
    let desktop = stage.join("entry.desktop");
    write(
        &desktop,
        "[Desktop Entry]\nX-AppImageManager-Managed=true\n",
    );
    let icon = stage.join("icon.png");
    write(&icon, "png");

    // 1. Wrong PKEXEC_UID rejected.
    let valid_plan = PrivilegedPlan::InstallSystem {
        staging_dir: payload.clone(),
        install_dir: roots.system_apps_dir.join("demo"),
        wrapper_source: wrapper.clone(),
        bin_target: roots.system_bin_dir.join("demo"),
        desktop_source: desktop.clone(),
        desktop_target: roots
            .system_desktop_dir
            .join("appimagemanager-demo.desktop"),
        icons: vec![(
            icon.clone(),
            roots
                .system_hicolor_dir
                .join("128x128/apps/appimagemanager-demo.png"),
        )],
    };
    let valid_manifest = write_manifest(&stage, "valid.json", &valid_plan);
    assert!(matches!(
        execute_manifest_with_roots(&valid_manifest, &wrong_uid_roots),
        Err(AimError::PrivilegeValidation(_))
    ));

    // 2. Symlink source rejected (O_NOFOLLOW).
    let link_icon = stage.join("link_icon.png");
    ok(symlink(&icon, &link_icon));
    let link_plan = PrivilegedPlan::InstallSystem {
        staging_dir: payload.clone(),
        install_dir: roots.system_apps_dir.join("demo"),
        wrapper_source: wrapper.clone(),
        bin_target: roots.system_bin_dir.join("demo"),
        desktop_source: desktop.clone(),
        desktop_target: roots
            .system_desktop_dir
            .join("appimagemanager-demo.desktop"),
        icons: vec![(
            link_icon,
            roots
                .system_hicolor_dir
                .join("128x128/apps/appimagemanager-demo.png"),
        )],
    };
    let link_manifest = write_manifest(&stage, "link_src.json", &link_plan);
    assert!(matches!(
        execute_manifest_with_roots(&link_manifest, &roots),
        Err(AimError::PrivilegeValidation(_))
    ));

    // 3. Symlink pivot inside hicolor rejected by canonical parent check.
    let outside = tmp.path().join("outside");
    ok(fs::create_dir_all(outside.join("apps")));
    ok(fs::create_dir_all(&roots.system_hicolor_dir));
    ok(symlink(&outside, roots.system_hicolor_dir.join("128x128")));
    assert!(matches!(
        execute_manifest_with_roots(&valid_manifest, &roots),
        Err(AimError::PrivilegeValidation(_))
    ));
    ok(fs::remove_file(roots.system_hicolor_dir.join("128x128")));

    // 4. Unmanaged v2 directory (no `.aim_managed`) cannot be overwritten or deleted.
    let unmarked_v2 = roots.system_apps_dir.join("unmarked");
    write(&unmarked_v2.join("keep.txt"), "precious");
    let remove_unmarked = write_manifest(
        &stage,
        "rm_unmarked.json",
        &PrivilegedPlan::RemoveOrphanFiles {
            paths: vec![unmarked_v2.clone()],
        },
    );
    assert!(matches!(
        execute_manifest_with_roots(&remove_unmarked, &roots),
        Err(AimError::PrivilegeValidation(_))
    ));
    assert!(unmarked_v2.join("keep.txt").is_file());

    // 5. Unmanaged `.desktop` file (even with our prefix) cannot be deleted.
    let spoofed_desk = roots
        .system_desktop_dir
        .join("appimagemanager-spoofed.desktop");
    write(&spoofed_desk, "[Desktop Entry]\nName=Foreign\n");
    let remove_spoofed = write_manifest(
        &stage,
        "rm_spoofed.json",
        &PrivilegedPlan::RemoveOrphanFiles {
            paths: vec![spoofed_desk.clone()],
        },
    );
    assert!(matches!(
        execute_manifest_with_roots(&remove_spoofed, &roots),
        Err(AimError::PrivilegeValidation(_))
    ));
    assert!(spoofed_desk.is_file());

    // 6. Legitimate v1 app dir (without `.aim_managed`) and v1 `appimagekit_*.desktop` with v1
    //    marker CAN be removed via `RemoveOrphanFiles`.
    let v1_dir = roots.system_apps_dir_v1.join("legacy");
    write(&v1_dir.join("AppRun"), "old");
    let v1_desk = roots
        .system_desktop_dir_v1
        .join("appimagekit_legacy.desktop");
    write(
        &v1_desk,
        "[Desktop Entry]\nName=Legacy\n# Managed by AppImage Manager\n",
    );
    let remove_v1 = write_manifest(
        &stage,
        "rm_v1.json",
        &PrivilegedPlan::RemoveOrphanFiles {
            paths: vec![v1_dir.clone(), v1_desk.clone()],
        },
    );
    ok(execute_manifest_with_roots(&remove_v1, &roots));
    assert!(!v1_dir.exists());
    assert!(!v1_desk.exists());
}

#[test]
fn p2_4_squashfs_bomb_is_rejected_without_filling_disk() {
    let env = Env::new();
    // 100 MiB of zeros compresses to a few kilobytes in SquashFS (> 200x ratio, > 64 MiB).
    let mut writer = FilesystemWriter::default();
    let header = NodeHeader {
        permissions: 0o644,
        ..NodeHeader::default()
    };
    let zeros = vec![0u8; 100 * 1024 * 1024];
    ok(writer.push_file(Cursor::new(zeros), "bomb.bin", header));
    ok(writer.push_file(
        Cursor::new(b"#!/bin/sh\n".to_vec()),
        "AppRun",
        NodeHeader {
            permissions: 0o755,
            ..NodeHeader::default()
        },
    ));
    let mut sq = Cursor::new(Vec::new());
    ok(writer.write(&mut sq));

    let mut bytes = vec![0u8; 64];
    bytes[..4].copy_from_slice(b"\x7fELF");
    bytes[4..7].copy_from_slice(&[2, 1, 1]);
    bytes[8..11].copy_from_slice(b"AI\x02");
    bytes[40..48].copy_from_slice(&64u64.to_le_bytes());
    bytes.extend(sq.into_inner());
    let bomb_path = env.path("bomb.AppImage");
    ok(fs::write(&bomb_path, &bytes));

    let out_dir = env.path("bomb_out");
    assert!(matches!(
        extract_squashfs_to(&bomb_path, 64, &out_dir, |_| {}),
        Err(AimError::InvalidAppImage { .. })
    ));
    assert!(!out_dir.join("bomb.bin").exists());
}

#[test]
fn p2_4_desktop_dir_diricon_svg_svgz_and_oversized_metadata() {
    let env = Env::new();

    // 1. Directory named `aaa.desktop` must be ignored; real `.desktop` under
    //    `usr/share/applications/` is chosen, and `.DirIcon -> usr/share/icons/icon.svgz` is detected.
    let mut writer = FilesystemWriter::default();
    let dir_h = NodeHeader {
        permissions: 0o755,
        ..NodeHeader::default()
    };
    let file_h = NodeHeader {
        permissions: 0o644,
        ..NodeHeader::default()
    };
    let link_h = NodeHeader {
        permissions: 0o777,
        ..NodeHeader::default()
    };
    ok(writer.push_dir("aaa.desktop", dir_h));
    ok(writer.push_dir("usr", dir_h));
    ok(writer.push_dir("usr/share", dir_h));
    ok(writer.push_dir("usr/share/applications", dir_h));
    ok(writer.push_dir("usr/share/icons", dir_h));
    ok(writer.push_file(
        Cursor::new(
            b"[Desktop Entry]\nType=Application\nName=Real App\nX-AppImage-Version=3.0\nExec=real %U\n"
                .to_vec(),
        ),
        "usr/share/applications/real.desktop",
        file_h,
    ));
    // Minimal gzip header for `.svgz`
    ok(writer.push_file(
        Cursor::new(vec![0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00]),
        "usr/share/icons/vector.svgz",
        file_h,
    ));
    ok(writer.push_symlink("usr/share/icons/vector.svgz", ".DirIcon", link_h));
    let mut sq = Cursor::new(Vec::new());
    ok(writer.write(&mut sq));

    let mut bytes = vec![0u8; 64];
    bytes[..4].copy_from_slice(b"\x7fELF");
    bytes[4..7].copy_from_slice(&[2, 1, 1]);
    bytes[8..11].copy_from_slice(b"AI\x02");
    bytes[40..48].copy_from_slice(&64u64.to_le_bytes());
    bytes.extend(sq.into_inner());
    let path1 = env.path("dir_desktop_svgz.AppImage");
    ok(fs::write(&path1, &bytes));

    let meta1 = ok(inspect_appimage(&path1));
    assert_eq!(meta1.name, "Real App");
    assert_eq!(meta1.version.as_deref(), Some("3.0"));
    assert!(meta1.icons.iter().any(|i| i.format == IconFormat::Svgz));

    // 2. `.DirIcon -> usr/share/icons/long.svg` with > 600-byte XML comment before `<svg>`
    let long_svg = format!(
        "<?xml version=\"1.0\"?>\n<!-- {} -->\n<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>",
        "a".repeat(700)
    );
    let path2 = Fixture::new("LongSvg", "1")
        .dir("usr", 0o755)
        .dir("usr/share", 0o755)
        .dir("usr/share/icons", 0o755)
        .file("usr/share/icons/long.svg", 0o644, &long_svg)
        .link(".DirIcon", "usr/share/icons/long.svg")
        .build(&env.path("long_svg.AppImage"));
    let meta2 = ok(inspect_appimage(&path2));
    assert!(meta2.icons.iter().any(|i| i.format == IconFormat::Svg));

    // 3. Oversized (> 16 MiB) `.DirIcon` is skipped rather than silently truncated.
    let mut huge_png = vec![0u8; 17 * 1024 * 1024];
    huge_png[0..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
    huge_png[12..16].copy_from_slice(b"IHDR");
    huge_png[16..20].copy_from_slice(&64u32.to_be_bytes());
    huge_png[20..24].copy_from_slice(&64u32.to_be_bytes());
    let mut w3 = FilesystemWriter::default();
    ok(w3.push_file(
        Cursor::new(b"[Desktop Entry]\nType=Application\nName=HugeIcon\nExec=demo\n".to_vec()),
        "demo.desktop",
        file_h,
    ));
    ok(w3.push_file(Cursor::new(huge_png), ".DirIcon", file_h));
    let mut sq3 = Cursor::new(Vec::new());
    ok(w3.write(&mut sq3));
    let mut bytes3 = vec![0u8; 64];
    bytes3[..4].copy_from_slice(b"\x7fELF");
    bytes3[4..7].copy_from_slice(&[2, 1, 1]);
    bytes3[8..11].copy_from_slice(b"AI\x02");
    bytes3[40..48].copy_from_slice(&64u64.to_le_bytes());
    bytes3.extend(sq3.into_inner());
    let path3 = env.path("huge_icon.AppImage");
    ok(fs::write(&path3, &bytes3));
    let meta3 = ok(inspect_appimage(&path3));
    assert!(meta3.icons.is_empty(), "oversized icon must be skipped");
}

#[test]
fn p2_4_resolve_extracted_entrypoint_handles_dir_apprun_absolute_exec_and_chmod() {
    let env = Env::new();
    // Build an archive whose `AppRun` is a directory (invalid), with `Exec=/usr/bin/mytool %U`
    // and `usr/bin/mytool` having mode 0o644 (not executable).
    let mut writer = FilesystemWriter::default();
    let dir_h = NodeHeader {
        permissions: 0o755,
        ..NodeHeader::default()
    };
    let file_h = NodeHeader {
        permissions: 0o644,
        ..NodeHeader::default()
    };
    ok(writer.push_dir("AppRun", dir_h));
    ok(writer.push_dir("usr", dir_h));
    ok(writer.push_dir("usr/bin", dir_h));
    ok(writer.push_file(
        Cursor::new(b"#!/bin/sh\necho ok\n".to_vec()),
        "usr/bin/mytool",
        file_h,
    ));
    ok(writer.push_file(
        Cursor::new(
            b"[Desktop Entry]\nType=Application\nName=MyTool\nExec=/usr/bin/mytool %U\n".to_vec(),
        ),
        "mytool.desktop",
        file_h,
    ));
    let mut sq = Cursor::new(Vec::new());
    ok(writer.write(&mut sq));

    let mut bytes = vec![0u8; 64];
    bytes[..4].copy_from_slice(b"\x7fELF");
    bytes[4..7].copy_from_slice(&[2, 1, 1]);
    bytes[8..11].copy_from_slice(b"AI\x02");
    bytes[40..48].copy_from_slice(&64u64.to_le_bytes());
    bytes.extend(sq.into_inner());
    let img = env.path("mytool.AppImage");
    ok(fs::write(&img, &bytes));

    let app = ok(env.install(&img, InstallMode::ExtractUser));
    assert_eq!(app.executable_path, app.install_path.join("usr/bin/mytool"));
    let mode = mode_of(&app.executable_path);
    assert_eq!(mode & 0o100, 0o100, "owner execute bit must be set");
    assert_eq!(
        mode & 0o022,
        0,
        "group/other write bits must remain cleared"
    );
}

#[test]
fn p1_2_system_to_user_switch_rolls_back_db_and_files_when_system_removal_fails() {
    let env = Env::new();
    let v1_img = Fixture::new("Demo", "1").build(&env.path("demo1.AppImage"));
    let v2_img = Fixture::new("Demo", "2").build(&env.path("demo2.AppImage"));
    // Seed a database record representing a system-wide installation whose path fails
    // privileged validation (exercises rollback after `db.upsert_app` without invoking `pkexec`).
    let mut prev = ok(env.install(&v1_img, InstallMode::Library));
    ok(fs::remove_file(&prev.install_path));
    if let Some(bin) = &prev.bin_symlink {
        let _ = fs::remove_file(bin);
    }
    if let Some(desk) = &prev.desktop_file {
        let _ = fs::remove_file(desk);
    }
    prev.install_mode = InstallMode::ExtractSystem;
    prev.install_path = PathBuf::from("/outside/invalid/demo");
    prev.executable_path = PathBuf::from("/outside/invalid/demo/AppRun");
    prev.bin_symlink = Some(PathBuf::from("/usr/local/bin/demo"));
    prev.desktop_file = Some(PathBuf::from(
        "/usr/local/share/applications/appimagemanager-demo.desktop",
    ));
    ok(env.db.upsert_app(&prev));

    let res = env.install(&v2_img, InstallMode::Library);
    assert!(matches!(res, Err(AimError::PrivilegeValidation(_))));

    // Both the database record and user filesystem must be rolled back to the previous state.
    let current = ok(env.db.get_by_slug("demo"));
    assert_eq!(current, Some(prev));
    assert_eq!(ok(fs::read_dir(&env.paths.library_dir)).count(), 0);
    assert!(!env.paths.user_bin_dir.join("demo").exists());
    assert!(
        !env.paths
            .user_desktop_dir
            .join("appimagemanager-demo.desktop")
            .exists()
    );
}

#[test]
fn p1_2_v1_symlink_desktop_prevalidation_fifo_orphans_and_abandoned_staging() {
    let tmp = ok(TempDir::new());
    let my_uid = ok(fs::metadata(tmp.path())).uid();
    let roots = test_privilege_roots(tmp.path(), Some(my_uid));
    let stage = tmp.path().join("stage");
    ok(fs::create_dir_all(&stage));

    // 1. Real v1 system layout: `/opt/appimage-manager-apps/legacy` + symlinked
    //    `appimagekit_legacy.desktop` (target has NO v2 marker) + symlinked `/usr/local/bin/legacy`.
    let v1_dir = roots.system_apps_dir_v1.join("legacy");
    let v1_desk_target = v1_dir.join("legacy.desktop");
    write(&v1_dir.join("AppRun"), "#!/bin/sh\necho v1\n");
    write(
        &v1_desk_target,
        "[Desktop Entry]\nName=Legacy\nExec=legacy\n",
    );
    let v1_bin = roots.system_bin_dir.join("legacy");
    let v1_desk = roots.system_desktop_dir.join("appimagekit_legacy.desktop");
    ok(fs::create_dir_all(&roots.system_bin_dir));
    ok(fs::create_dir_all(&roots.system_desktop_dir));
    ok(symlink(v1_dir.join("AppRun"), &v1_bin));
    ok(symlink(&v1_desk_target, &v1_desk));

    let m_v1 = write_manifest(
        &stage,
        "uninstall_v1.json",
        &PrivilegedPlan::UninstallSystem {
            install_dir: Some(v1_dir.clone()),
            bin_target: Some(v1_bin.clone()),
            desktop_target: Some(v1_desk.clone()),
            icons: vec![],
        },
    );
    ok(execute_manifest_with_roots(&m_v1, &roots));
    assert!(!v1_dir.exists());
    assert!(v1_bin.symlink_metadata().is_err());
    assert!(v1_desk.symlink_metadata().is_err());

    // Dangling v1 symlink into `/opt/appimage-manager-apps` is also removable, while an
    // `appimagekit_*.desktop` symlink pointing outside v1 apps dir is kept/skipped.
    let dangling_v1 = roots.system_desktop_dir.join("appimagekit_gone.desktop");
    let foreign_v1_link = roots.system_desktop_dir.join("appimagekit_evil.desktop");
    ok(symlink(
        roots.system_apps_dir_v1.join("gone/gone.desktop"),
        &dangling_v1,
    ));
    ok(symlink("/etc/passwd", &foreign_v1_link));
    let m_v1_links = write_manifest(
        &stage,
        "orphan_v1_links.json",
        &PrivilegedPlan::RemoveOrphanFiles {
            paths: vec![foreign_v1_link.clone(), dangling_v1.clone()],
        },
    );
    assert!(matches!(
        execute_manifest_with_roots(&m_v1_links, &roots),
        Err(AimError::PrivilegeValidation(_))
    ));
    assert!(dangling_v1.symlink_metadata().is_err());
    assert!(foreign_v1_link.symlink_metadata().is_ok());

    // 2a. Hand-edited v2 `.desktop` (marker removed) is kept with warning; uninstall still succeeds.
    let v2_dir = roots.system_apps_dir.join("edited");
    write(&v2_dir.join("AppRun"), "#!/bin/sh\n");
    write(&v2_dir.join(".aim_managed"), "Managed\n");
    let v2_bin = roots.system_bin_dir.join("edited");
    write(&v2_bin, "#!/bin/sh\n# Managed by AppImage Manager\n");
    let v2_desk = roots
        .system_desktop_dir
        .join("appimagemanager-edited.desktop");
    write(&v2_desk, "[Desktop Entry]\nName=Custom Hand Edited\n");
    let m_edited = write_manifest(
        &stage,
        "uninstall_edited_desk.json",
        &PrivilegedPlan::UninstallSystem {
            install_dir: Some(v2_dir.clone()),
            bin_target: Some(v2_bin.clone()),
            desktop_target: Some(v2_desk.clone()),
            icons: vec![],
        },
    );
    ok(execute_manifest_with_roots(&m_edited, &roots));
    assert!(!v2_dir.exists());
    assert!(!v2_bin.exists());
    assert!(v2_desk.is_file(), "hand-edited desktop entry must be kept");

    // 2b. Validation happens BEFORE any deletion: unmarked v2 `install_dir` rejects without
    //     deleting valid `bin_target`, `desktop_target`, or `icons`.
    let unmarked = roots.system_apps_dir.join("nodelete");
    write(&unmarked.join("keep"), "stay");
    let valid_bin = roots.system_bin_dir.join("nodelete");
    write(&valid_bin, "#!/bin/sh\n# Managed by AppImage Manager\n");
    let valid_desk = roots
        .system_desktop_dir
        .join("appimagemanager-nodelete.desktop");
    write(
        &valid_desk,
        "[Desktop Entry]\nX-AppImageManager-Managed=true\n",
    );
    let valid_icon = roots
        .system_hicolor_dir
        .join("128x128/apps/appimagemanager-nodelete.png");
    write(&valid_icon, "png");
    let m_precheck = write_manifest(
        &stage,
        "uninstall_precheck.json",
        &PrivilegedPlan::UninstallSystem {
            install_dir: Some(unmarked.clone()),
            bin_target: Some(valid_bin.clone()),
            desktop_target: Some(valid_desk.clone()),
            icons: vec![valid_icon.clone()],
        },
    );
    assert!(matches!(
        execute_manifest_with_roots(&m_precheck, &roots),
        Err(AimError::PrivilegeValidation(_))
    ));
    assert!(unmarked.join("keep").is_file());
    assert!(valid_bin.is_file());
    assert!(valid_desk.is_file());
    assert!(valid_icon.is_file());

    // 3. FIFO source in InstallSystem fails immediately without hanging.
    let fifo = stage.join("wrapper.fifo");
    if Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .is_ok_and(|s| s.success())
    {
        let payload = stage.join("fifo_payload");
        write(&payload.join("AppRun"), "#!/bin/sh\n");
        let desk_src = stage.join("fifo.desktop");
        write(
            &desk_src,
            "[Desktop Entry]\nX-AppImageManager-Managed=true\n",
        );
        let m_fifo = write_manifest(
            &stage,
            "fifo_install.json",
            &PrivilegedPlan::InstallSystem {
                staging_dir: payload,
                install_dir: roots.system_apps_dir.join("fifoapp"),
                wrapper_source: fifo,
                bin_target: roots.system_bin_dir.join("fifoapp"),
                desktop_source: desk_src,
                desktop_target: roots
                    .system_desktop_dir
                    .join("appimagemanager-fifoapp.desktop"),
                icons: vec![],
            },
        );
        let started = Instant::now();
        assert!(matches!(
            execute_manifest_with_roots(&m_fifo, &roots),
            Err(AimError::PrivilegeValidation(_))
        ));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    // 4. Mixed orphan batch: unmarked `aaa` is skipped and reported while marked `zzz` is removed.
    let orphan_aaa = roots.system_apps_dir.join("aaa");
    let orphan_zzz = roots.system_apps_dir.join("zzz");
    write(&orphan_aaa.join("keep"), "mine");
    write(&orphan_zzz.join(".aim_managed"), "Managed\n");
    let m_mixed = write_manifest(
        &stage,
        "orphan_mixed.json",
        &PrivilegedPlan::RemoveOrphanFiles {
            paths: vec![orphan_aaa.clone(), orphan_zzz.clone()],
        },
    );
    let err = execute_manifest_with_roots(&m_mixed, &roots);
    match err {
        Err(AimError::PrivilegeValidation(msg)) => {
            assert!(msg.contains("aaa"), "skipped path must be reported: {msg}");
        }
        other => panic!("expected PrivilegeValidation reporting skipped item, got {other:?}"),
    }
    assert!(orphan_aaa.join("keep").is_file());
    assert!(
        !orphan_zzz.exists(),
        "valid orphan zzz must still be deleted"
    );

    // 5. Abandoned `.tmp*` staging left by a killed helper restores its backup and is cleaned up.
    let killed_staging = roots.system_apps_dir.join(".tmpKilled01");
    write(&killed_staging.join("previous/recovered/AppRun"), "old-ok");
    write(&killed_staging.join("payload/AppRun"), "half");
    let m_noop_un = write_manifest(
        &stage,
        "cleanup_staging.json",
        &PrivilegedPlan::UninstallSystem {
            install_dir: Some(roots.system_apps_dir.join("absent")),
            bin_target: None,
            desktop_target: None,
            icons: vec![],
        },
    );
    ok(execute_manifest_with_roots(&m_noop_un, &roots));
    assert!(!killed_staging.exists());
    assert_eq!(
        read(&roots.system_apps_dir.join("recovered/AppRun")),
        "old-ok"
    );
}

#[test]
fn p1_1_duplicate_archive_entries_are_rejected() {
    use backhand::FilesystemCompressor;
    use backhand::compression::{CompressionOptions, Compressor, Lz4};

    let env = Env::new();
    let mut writer = FilesystemWriter::default();
    writer.set_compressor(ok(FilesystemCompressor::new(
        Compressor::Lz4,
        Some(CompressionOptions::Lz4(Lz4 {
            version: 1,
            flags: 0,
        })),
    )));
    let header = NodeHeader {
        permissions: 0o644,
        ..NodeHeader::default()
    };
    // Distinct names with no 4-byte overlap stay literal in LZ4 so patching produces a
    // parseable SquashFS with two identical directory entries.
    ok(writer.push_file(Cursor::new(b"first".to_vec()), "firstentry", header));
    ok(writer.push_file(Cursor::new(b"second".to_vec()), "seconditem", header));

    let mut sq = Cursor::new(Vec::new());
    ok(writer.write(&mut sq));
    let mut sq_bytes = sq.into_inner();
    let needle = b"seconditem";
    let pos = sq_bytes
        .windows(needle.len())
        .position(|w| w == needle)
        .unwrap_or_else(|| panic!("expected literal dir entry name 'seconditem'"));
    sq_bytes[pos..pos + needle.len()].copy_from_slice(b"firstentry");

    let mut bytes = vec![0u8; 64];
    bytes[..4].copy_from_slice(b"\x7fELF");
    bytes[4..7].copy_from_slice(&[2, 1, 1]);
    bytes[8..11].copy_from_slice(b"AI\x02");
    bytes[40..48].copy_from_slice(&64u64.to_le_bytes());
    bytes.extend(sq_bytes);
    let img = env.path("dup.AppImage");
    ok(fs::write(&img, &bytes));

    let out_dir = env.path("dup_out");
    match extract_squashfs_to(&img, 64, &out_dir, |_| {}) {
        Err(AimError::PathTraversal(msg)) => {
            assert!(
                msg.contains("duplicate archive entry"),
                "expected duplicate entry error, got: {msg}"
            );
        }
        other => panic!("expected PathTraversal for duplicate entry, got {other:?}"),
    }
}

// --- Paket 2 (P2.1, P2.2, P2.3) --------------------------------------------------------------

#[test]
fn p2_1_sandbox_bin_wrapper_save_launch_profile_rollback_and_recommended_qt_xcb() {
    let env = Env::new();
    // Qt5 without Wayland plugin triggers qt5_needs_xcb_fallback -> recommended_qt_xcb = true.
    let image = Fixture::new("QtDemo", "1")
        .dir("usr", 0o755)
        .dir("usr/lib", 0o755)
        .file("usr/lib/libQt5Core.so.5", 0o644, "qt5")
        .build(&env.path("qtdemo.AppImage"));
    let mut opts = InstallOptions::new(InstallMode::Library);
    opts.enable_default_sandbox = true;
    let app = ok(env.install_with(&image, &opts)).record;

    assert!(app.recommended_qt_xcb);
    assert!(app.launch_profile.force_qt_xcb);
    assert!(app.launch_profile.sandbox.enabled);

    let bin = app.bin_symlink.clone().unwrap_or_default();
    let desktop = app.desktop_file.clone().unwrap_or_default();
    assert!(
        bin.symlink_metadata().is_ok_and(|m| m.is_file()),
        "sandboxed library app must use a wrapper script, not a direct symlink"
    );
    let wrapper_text = read(&bin);
    assert!(wrapper_text.contains(WRAPPER_MARKER), "{wrapper_text}");
    assert!(
        wrapper_text.contains(" run 'qtdemo' -- \"$@\"\n"),
        "{wrapper_text}"
    );

    // Disable sandbox via save_launch_profile -> bin becomes a symlink, desktop Exec updates.
    let mut off_profile = app.launch_profile.clone();
    off_profile.sandbox.enabled = false;
    off_profile.extra_args = vec!["--safe".into()];
    let saved = ok(save_launch_profile(
        &env.paths,
        &env.db,
        app.id,
        off_profile.clone(),
        Some("owner/qtdemo".into()),
    ));
    assert_eq!(saved.custom_update_repo.as_deref(), Some("owner/qtdemo"));
    assert_eq!(
        saved.updated_at, app.updated_at,
        "saving a launch profile must not alter updated_at"
    );
    assert!(saved.recommended_qt_xcb);
    assert!(
        bin.symlink_metadata().is_ok_and(|m| m.is_symlink()),
        "disabling sandbox must restore direct symlink for Library mode"
    );
    assert_eq!(ok(fs::canonicalize(&bin)), app.install_path);
    assert!(
        exec_lines(&read(&desktop))
            .first()
            .is_some_and(|line| line.contains("--safe") && !line.contains(" run qtdemo "))
    );

    // Replacing ~/.local/bin/<slug> with a foreign user script must NOT block profile saves;
    // the foreign script is preserved untouched while DB and .desktop are still updated.
    ok(fs::remove_file(&bin));
    let foreign_script = "#!/bin/sh\necho user-owned-script\n";
    write(&bin, foreign_script);
    let mut foreign_profile = off_profile.clone();
    foreign_profile.extra_args = vec!["--with-foreign-bin".into()];
    let saved_foreign = ok(save_launch_profile(
        &env.paths,
        &env.db,
        app.id,
        foreign_profile,
        Some("owner/qtdemo".into()),
    ));
    assert_eq!(read(&bin), foreign_script);
    assert_eq!(saved_foreign.updated_at, app.updated_at);
    assert!(
        exec_lines(&read(&desktop))
            .first()
            .is_some_and(|line| line.contains("--with-foreign-bin")
                && line.contains(&app.executable_path.to_string_lossy().into_owned()))
    );
    // Restore our managed symlink so the rollback check below tests symlink restoration too.
    ok(fs::remove_file(&bin));
    ok(symlink(&app.executable_path, &bin));

    // Simulate a DB update failure via a SQLite trigger -> .desktop and bin_entry must roll back!
    let conn = ok(rusqlite::Connection::open(&env.paths.database_file));
    ok(conn.execute_batch(
        "CREATE TRIGGER block_updates BEFORE UPDATE ON apps
         BEGIN SELECT RAISE(ABORT, 'simulated db failure'); END;",
    ));
    let before_desktop = read(&desktop);
    let mut on_profile = off_profile.clone();
    on_profile.sandbox.enabled = true;
    let err = save_launch_profile(
        &env.paths,
        &env.db,
        app.id,
        on_profile.clone(),
        Some("owner/other".into()),
    );
    assert!(err.is_err(), "DB trigger must fail save_launch_profile");
    assert!(
        bin.symlink_metadata().is_ok_and(|m| m.is_symlink()),
        "bin entry must be rolled back to symlink on DB error"
    );
    assert_eq!(read(&desktop), before_desktop);
    ok(conn.execute_batch("DROP TRIGGER block_updates;"));
    drop(conn);

    // Now test Extracted mode toggling sandbox on -> sandbox wrapper, off -> APPDIR wrapper.
    let extracted = ok(env.install(&image, InstallMode::ExtractUser));
    let ext_bin = extracted.bin_symlink.clone().unwrap_or_default();
    let mut ext_on = extracted.launch_profile.clone();
    ext_on.sandbox.enabled = true;
    ok(save_launch_profile(
        &env.paths,
        &env.db,
        extracted.id,
        ext_on,
        None,
    ));
    assert!(read(&ext_bin).contains(" run 'qtdemo' -- \"$@\"\n"));

    let mut ext_off = extracted.launch_profile.clone();
    ext_off.sandbox.enabled = false;
    ok(save_launch_profile(
        &env.paths,
        &env.db,
        extracted.id,
        ext_off,
        None,
    ));
    assert!(read(&ext_bin).contains("export APPDIR="));
}

#[test]
fn p2_1_bwrap_runs_with_extra_env_and_never_receives_ld_preload_in_host_env() {
    if !bwrap_works() {
        return;
    }
    let env = Env::new();
    let out = env.path("sandbox-env.txt");
    let mut app = env.script_app(
        "senv",
        &format!(
            "#!/bin/sh\nprintf 'ACTION=%s\\n' \"$ACTION_FLAG\" > '{0}.tmp'\nmv '{0}.tmp' '{0}'\n",
            out.display()
        ),
    );
    app.exec_env
        .insert("LD_PRELOAD".into(), "/nonexistent/outside-host.so".into());
    app.launch_profile.sandbox.enabled = true;
    app.launch_profile.sandbox.extra_rw_paths = vec![env.tmp.path().to_path_buf()];

    let plan = ok(build_launch_plan(&app, &env.paths, &[]));
    assert!(plan.env.is_empty());
    assert!(
        plan.args
            .windows(3)
            .any(|w| w == ["--setenv", "LD_PRELOAD", "/nonexistent/outside-host.so"])
    );

    ok(launch_app_with_env(
        &app,
        &env.paths,
        &[],
        &[("ACTION_FLAG".to_owned(), "via-flag".to_owned())],
    ));
    assert!(
        wait_for(&out, Duration::from_secs(10)),
        "sandboxed app did not produce output"
    );
    assert_eq!(read(&out), "ACTION=via-flag\n");
}

#[test]
fn p2_2_app_named_after_system_command_does_not_shadow_it() {
    let env = Env::new();
    // `sh` is guaranteed by POSIX to exist in `/bin/sh` or `/usr/bin/sh`.
    let image = Fixture::new("sh", "1").build(&env.path("sh.AppImage"));
    let app = ok(env.install(&image, InstallMode::Library));

    let bin = app.bin_symlink.clone().unwrap_or_default();
    assert_eq!(
        bin.file_name().and_then(|n| n.to_str()),
        Some("sh-appimage")
    );
    assert!(!env.paths.user_bin_dir.join("sh").exists());
    let desktop = app.desktop_file.clone().unwrap_or_default();
    assert!(
        exec_lines(&read(&desktop))
            .first()
            .is_some_and(|line| line.contains("sh-appimage"))
    );
}

#[test]
fn p2_3_v1_migration_classifies_registered_handles_slug_collisions_and_quarantines_corrupt() {
    let env = Env::new();
    let in_lib = env.paths.v1_legacy_library_dir.join("Stored.AppImage");
    let external = env.path("Downloads/External.AppImage");
    write(&in_lib, "lib");
    write(&external, "ext");

    let v1 = serde_json::json!({
        "installed_apps": [
            {
                "name": "Stored App",
                "management_type": "registered",
                "install_path": in_lib,
            },
            {
                "name": "External App",
                "management_type": "registered",
                "install_path": external,
            },
            {
                "name": "Demo App",
                "install_path": env.path("v1/demo-one"),
            },
            {
                "name": "Demo-App",
                "install_path": env.path("v1/demo-two"),
            }
        ]
    });
    write(&env.paths.v1_installed_json, &v1.to_string());
    // Existing v2 settings.toml must stay intact while v1 settings.json is moved to .v1.bak.
    write(&env.paths.settings_file, "language = \"tr\"\n");
    write(&env.paths.v1_settings_json, r#"{"language":"en"}"#);

    assert_eq!(ok(migrate_v1_if_present(&env.paths, &env.db)), 4);
    assert!(!env.paths.v1_settings_json.exists());
    assert!(
        env.paths
            .v1_settings_json
            .with_extension("json.v1.bak")
            .is_file()
    );
    assert_eq!(read(&env.paths.settings_file), "language = \"tr\"\n");

    let stored = ok(env.db.get_by_slug("stored-app")).unwrap_or_else(|| panic!("stored missing"));
    assert_eq!(stored.install_mode, InstallMode::Library);

    let ext = ok(env.db.get_by_slug("external-app")).unwrap_or_else(|| panic!("external missing"));
    assert_eq!(ext.install_mode, InstallMode::RegisterInPlace);

    // Both colliding v1 entries must be imported under unique slugs.
    assert!(ok(env.db.get_by_slug("demo-app")).is_some());
    assert!(ok(env.db.get_by_slug("demo-app-2")).is_some());

    // Malformed installed.json must be quarantined to .v1.corrupt AND return Err once so UIs
    // report the problem; the next startup sees no installed.json and returns Ok(0).
    write(&env.paths.v1_installed_json, "{not valid json");
    assert!(matches!(
        migrate_v1_if_present(&env.paths, &env.db),
        Err(AimError::Serialization(_))
    ));
    assert!(!env.paths.v1_installed_json.exists());
    assert!(
        env.paths
            .v1_installed_json
            .with_extension("json.v1.corrupt")
            .is_file()
    );
    assert_eq!(ok(migrate_v1_if_present(&env.paths, &env.db)), 0);
}

#[test]
fn p2_3_uninstaller_requires_aim_managed_and_preserves_state_on_refusal() {
    let env = Env::new();
    let custom_root = env.path("custom");
    ok(fs::create_dir_all(&custom_root));
    let image = Fixture::new("Notes", "1").build(&env.path("notes.AppImage"));
    let app = ok(env.install(
        &image,
        InstallMode::Custom {
            dir: custom_root.clone(),
        },
    ));

    // Replace the extracted dir with an unmarked user directory containing important data.
    ok(fs::remove_dir_all(&app.install_path));
    let thesis = app.install_path.join("thesis.odt");
    write(&thesis, "important work");

    assert!(uninstall_app(&env.paths, &env.db, &app, false).is_err());
    assert_eq!(read(&thesis), "important work");
    // Because payload removal happens first, integration files and DB record must remain intact.
    assert!(app.desktop_file.as_ref().is_some_and(|p| p.is_file()));
    assert!(app.bin_symlink.as_ref().is_some_and(|p| p.exists()));
    assert!(ok(env.db.get_by_id(app.id)).is_some());
}

#[test]
fn p2_3_scanner_v1_library_non_auto_v1_dirs_expanded_xdg_and_detailed_cleanup() {
    let env = Env::new();
    let v1_lib_file = env.paths.v1_legacy_library_dir.join("Old.AppImage");
    write(&v1_lib_file, "x");
    let v1_app_dir = env.paths.v1_legacy_apps_dir.join("old-app");
    write(&v1_app_dir.join(".aim_managed"), "v1");

    let items: Vec<_> = ok(scan_maintenance(&env.paths, &env.db))
        .into_iter()
        .filter(|i| i.path.starts_with(env.tmp.path()))
        .collect();
    let lib_item = items
        .iter()
        .find(|i| i.path == v1_lib_file)
        .unwrap_or_else(|| panic!("v1 library file not scanned: {items:?}"));
    assert_eq!(lib_item.kind, LeftoverKind::UntrackedLibraryFile);
    assert!(!lib_item.is_auto_cleanable());

    let v1_dir_item = items
        .iter()
        .find(|i| i.path == v1_app_dir)
        .unwrap_or_else(|| panic!("v1 app dir not scanned: {items:?}"));
    assert_eq!(v1_dir_item.kind, LeftoverKind::UnmarkedInstallDir);
    assert!(!v1_dir_item.is_auto_cleanable());

    // Expanded SHARED_XDG_DIRS and standalone files in XDG roots must never be flagged.
    let cfg = env.paths.config_dir.parent().unwrap_or(&env.paths.home_dir);
    let data = env.paths.data_dir.parent().unwrap_or(&env.paths.home_dir);
    write(&cfg.join("fish/config.fish"), "x");
    write(&cfg.join("git/config"), "x");
    write(&data.join("containers/storage"), "x");
    write(&cfg.join("standalone"), "regular file");
    write(&data.join("standalone/real_dir_file"), "dir");

    assert!(
        find_user_data_leftovers(&env.paths, "Fish", "fish").is_empty(),
        "fish config directory must be protected"
    );
    assert!(
        find_user_data_leftovers(&env.paths, "Git", "git").is_empty(),
        "git config directory must be protected"
    );
    assert!(
        find_user_data_leftovers(&env.paths, "Containers", "containers").is_empty(),
        "containers data directory must be protected"
    );
    let standalone_hits = find_user_data_leftovers(&env.paths, "Standalone", "standalone");
    assert_eq!(standalone_hits.len(), 1);
    assert_eq!(standalone_hits[0].path, data.join("standalone"));

    // remove_leftovers_detailed distinguishes skipped_in_use from removed and ignores vanished desktops.
    let image = Fixture::new("Live", "1").build(&env.path("live.AppImage"));
    let live = ok(env.install(&image, InstallMode::Library));
    let vanished_desktop = env
        .paths
        .user_desktop_dir
        .join("appimagemanager-gone.desktop");
    let real_orphan = env.paths.user_apps_dir.join("orphan-dir");
    write(&real_orphan.join(".aim_managed"), "v2");

    let batch = vec![
        aim_core::model::LeftoverItem {
            path: live.install_path.clone(),
            label: "live".into(),
            kind: LeftoverKind::UntrackedLibraryFile,
            requires_root: false,
            size_bytes: 0,
            may_belong_to_other_user: false,
        },
        aim_core::model::LeftoverItem {
            path: vanished_desktop,
            label: "gone.desktop".into(),
            kind: LeftoverKind::OrphanDesktopFile,
            requires_root: false,
            size_bytes: 0,
            may_belong_to_other_user: false,
        },
        aim_core::model::LeftoverItem {
            path: real_orphan.clone(),
            label: "orphan-dir".into(),
            kind: LeftoverKind::MarkedInstallDir,
            requires_root: false,
            size_bytes: 0,
            may_belong_to_other_user: false,
        },
    ];
    let outcome = ok(remove_leftovers_detailed(&env.paths, &env.db, &batch));
    assert_eq!(outcome.removed, vec![real_orphan]);
    assert_eq!(outcome.skipped_in_use, vec![live.install_path]);
    assert!(outcome.failed.is_empty(), "{:?}", outcome.failed);
}

#[test]
fn p2_3_register_mode_preserves_0600_privacy_with_owner_exec_only() {
    let env = Env::new();
    let image = Fixture::new("Private", "1").build(&env.path("Private.AppImage"));
    ok(fs::set_permissions(
        &image,
        fs::Permissions::from_mode(0o600),
    ));

    let app = ok(env.install(&image, InstallMode::RegisterInPlace));
    assert_eq!(mode_of(&app.install_path), 0o700);
}

#[test]
fn p2_1_stale_sandbox_bin_wrapper_does_not_recurse_when_sandbox_disabled() {
    let env = Env::new();
    let out = env.path("direct-launch.txt");
    let image = Fixture::new("NoLoop", "1").build(&env.path("noloop.AppImage"));
    let mut opts = InstallOptions::new(InstallMode::ExtractUser);
    opts.enable_default_sandbox = true;
    let mut app = ok(env.install_with(&image, &opts)).record;

    // Bin entry is a sandbox wrapper invoking `appimagemanager run`.
    let bin = app.bin_symlink.clone().unwrap_or_default();
    assert!(read(&bin).contains(" run 'noloop' -- \"$@\"\n"));

    // Simulate disabling sandbox in DB without updating the bin wrapper (the GUI desync scenario).
    app.launch_profile.sandbox.enabled = false;
    ok(env.db.upsert_app(&app));
    write(
        &app.executable_path,
        &format!(
            "#!/bin/sh\nprintf 'APPDIR=%s\\n' \"$APPDIR\" > '{0}.tmp'\nmv '{0}.tmp' '{0}'\n",
            out.display()
        ),
    );
    ok(fs::set_permissions(
        &app.executable_path,
        fs::Permissions::from_mode(0o755),
    ));

    let plan = ok(build_launch_plan(&app, &env.paths, &[]));
    assert_eq!(plan.program, app.executable_path);
    ok(launch_app(&app, &env.paths, &[]));
    assert!(
        wait_for(&out, Duration::from_secs(10)),
        "app did not launch directly"
    );
    assert_eq!(
        read(&out),
        format!("APPDIR={}\n", app.install_path.display())
    );
}

#[test]
fn p1_2_helper_lock_serializes_concurrent_invocations() {
    let tmp = ok(TempDir::new());
    let roots = test_privilege_roots(tmp.path(), None);
    ok(fs::create_dir_all(&roots.system_apps_dir));

    let orphan = roots.system_apps_dir.join("stale-app");
    write(&orphan.join(".aim_managed"), "v2");
    let manifest = write_manifest(
        tmp.path(),
        "clean.json",
        &PrivilegedPlan::RemoveOrphanFiles {
            paths: vec![orphan.clone()],
        },
    );

    // Hold `.aim-helper.lock` exclusively before starting the helper in another thread.
    let lock_file = ok(fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(roots.system_apps_dir.join(".aim-helper.lock")));
    ok(lock_file.lock());

    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let roots_bg = roots.clone();
    let worker = std::thread::spawn(move || {
        let res = execute_manifest_with_roots(&manifest, &roots_bg);
        let _ = done_tx.send(res);
    });

    assert!(
        done_rx.recv_timeout(Duration::from_millis(150)).is_err(),
        "helper must wait while .aim-helper.lock is held"
    );
    assert!(
        orphan.exists(),
        "orphan must not be touched before lock release"
    );

    ok(lock_file.unlock());
    let res = done_rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap_or_else(|e| panic!("helper did not finish after unlock: {e}"));
    ok(res);
    let _ = worker.join();
    assert!(!orphan.exists());
}
