use crate::error::{AimError, Result};
use crate::integration::desktop::is_valid_env_key;
use crate::model::{AppRecord, LaunchProfile};
use crate::paths::AppPaths;
use crate::shell::quote_shell_arg;
use std::collections::BTreeMap;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tracing::{info, warn};
use which::which;

/// How long a launch is watched for immediate failures such as a missing FUSE.
const STARTUP_WINDOW: Duration = Duration::from_millis(400);

/// Exactly what will be executed for an app: the single source of truth for launching it and
/// for showing the command to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchPlan {
    pub program: PathBuf,
    pub args: Vec<String>,
    /// Variables set on top of the inherited environment.
    pub env: BTreeMap<String, String>,
}

impl LaunchPlan {
    /// Renders the plan as a command line that can be pasted into a POSIX shell.
    #[must_use]
    pub fn to_shell_preview(&self) -> String {
        let mut words = Vec::new();
        if !self.env.is_empty() {
            words.push("env".to_owned());
            for (key, value) in &self.env {
                words.push(format!("{key}={}", quote_shell_arg(value)));
            }
        }
        words.push(quote_shell_arg(&self.program.to_string_lossy()));
        words.extend(self.args.iter().map(|arg| quote_shell_arg(arg)));
        words.join(" ")
    }
}

/// The parts of the desktop session that influence a [`LaunchPlan`].
#[derive(Debug, Clone, Default)]
struct HostSession {
    bwrap: Option<PathBuf>,
    fuse_available: bool,
    runtime_dir: Option<PathBuf>,
    wayland_display: Option<String>,
    xauthority: Option<PathBuf>,
}

impl HostSession {
    fn detect(paths: &AppPaths) -> Self {
        let env_path = |key: &str| std::env::var_os(key).map(PathBuf::from);
        Self {
            bwrap: which("bwrap").ok(),
            fuse_available: crate::diagnostics::detect_fuse2(),
            runtime_dir: env_path("XDG_RUNTIME_DIR"),
            wayland_display: std::env::var("WAYLAND_DISPLAY").ok(),
            xauthority: Some(
                env_path("XAUTHORITY").unwrap_or_else(|| paths.home_dir.join(".Xauthority")),
            ),
        }
    }
}

/// Builds the command for `app` from its own `Exec=` flags and its `LaunchProfile`, without
/// touching the disk.
pub fn build_launch_plan(
    app: &AppRecord,
    paths: &AppPaths,
    passthrough_args: &[String],
) -> Result<LaunchPlan> {
    build_launch_plan_with_env(app, paths, passthrough_args, &[])
}

/// Like [`build_launch_plan`], with additional per-invocation environment variables (e.g. from a
/// `[Desktop Action ...]` entry forwarded via `appimagemanager run --env`).
pub fn build_launch_plan_with_env(
    app: &AppRecord,
    paths: &AppPaths,
    passthrough_args: &[String],
    extra_env: &[(String, String)],
) -> Result<LaunchPlan> {
    plan_for_session(
        app,
        paths,
        passthrough_args,
        extra_env,
        &HostSession::detect(paths),
    )
}

fn plan_for_session(
    app: &AppRecord,
    paths: &AppPaths,
    passthrough_args: &[String],
    extra_env: &[(String, String)],
    host: &HostSession,
) -> Result<LaunchPlan> {
    let profile = &app.launch_profile;
    let sandboxed = profile.sandbox.enabled;
    let extracted = app.install_mode.is_extracted();

    // Always invoke the app's own executable directly rather than `~/.local/bin/<slug>`: the bin
    // entry may be a sandbox wrapper calling `appimagemanager run` (which would recurse forever
    // once sandbox is turned off) or a user-replaced script.
    let program = &app.executable_path;

    // The author's own variables come first, then action overrides, then ours and the user's.
    let mut env = app.exec_env.clone();
    for (key, value) in extra_env {
        if is_valid_env_key(key) {
            env.insert(key.clone(), value.clone());
        } else {
            warn!("Ignoring invalid environment variable name: {key}");
        }
    }
    if extracted {
        // Exported directly here since we bypass the wrapper script in `bin`.
        let app_dir = app.install_path.to_string_lossy().into_owned();
        env.insert("APPDIR".to_owned(), app_dir);
        env.insert("DESKTOPINTEGRATION".to_owned(), "1".to_owned());
    }
    if profile.force_qt_xcb {
        env.insert("QT_QPA_PLATFORM".to_owned(), "xcb".to_owned());
    }
    if profile.extract_and_run || (!extracted && !host.fuse_available) {
        env.insert("APPIMAGE_EXTRACT_AND_RUN".to_owned(), "1".to_owned());
    }
    for (key, value) in &profile.env_vars {
        if is_valid_env_key(key) {
            env.insert(key.clone(), value.clone());
        } else {
            warn!("Ignoring invalid environment variable name: {key}");
        }
    }
    if sandboxed && !extracted {
        // FUSE mounts never work here: no `/dev/fuse`, and setuid helpers lose their privileges.
        env.insert("APPIMAGE_EXTRACT_AND_RUN".to_owned(), "1".to_owned());
    }

    let app_args = app
        .exec_args
        .iter()
        .chain(&profile.extra_args)
        .chain(passthrough_args)
        .cloned();
    if !sandboxed {
        return Ok(LaunchPlan {
            program: program.clone(),
            args: app_args.collect(),
            env,
        });
    }

    let bwrap = host.bwrap.clone().ok_or_else(|| {
        AimError::ToolUnavailable(
            "bubblewrap ('bwrap') is not installed. Install bubblewrap or disable sandboxing for this app.".into(),
        )
    })?;
    let mut args = sandbox_args(app, paths, profile, host);
    // Pass every app/profile variable via `--setenv` so untrusted values (e.g. `LD_PRELOAD`)
    // never apply to `bwrap` itself outside the sandbox.
    for (key, value) in env {
        args.push("--setenv".to_owned());
        args.push(key);
        args.push(value);
    }
    args.push("--".to_owned());
    args.push(program.to_string_lossy().into_owned());
    args.extend(app_args);
    Ok(LaunchPlan {
        program: bwrap,
        args,
        env: BTreeMap::new(),
    })
}

/// Growing list of Bubblewrap options.
struct SandboxArgs(Vec<String>);

impl SandboxArgs {
    fn option(&mut self, words: &[&str]) {
        self.0.extend(words.iter().map(|word| (*word).to_owned()));
    }

    fn mount(&mut self, flag: &str, source: &Path, dest: &Path) {
        self.option(&[flag, &source.to_string_lossy(), &dest.to_string_lossy()]);
    }

    /// Mounts `path` at the same location, or does nothing when it does not exist.
    fn mount_if_present(&mut self, flag: &str, path: &Path) {
        if path.exists() {
            self.mount(flag, path, path);
        }
    }
}

/// Bubblewrap options for `app`. Later mounts cover earlier ones, so the order matters.
fn sandbox_args(
    app: &AppRecord,
    paths: &AppPaths,
    profile: &LaunchProfile,
    host: &HostSession,
) -> Vec<String> {
    let sandbox = &profile.sandbox;
    let mut args = SandboxArgs(Vec::new());

    // No `--die-with-parent`: the app has to outlive the CLI, and Linux delivers that signal
    // when the launching *thread* ends, which also happens to idle Tokio workers.
    args.option(&["--new-session", "--unshare-pid", "--unshare-uts"]);
    if !sandbox.allow_network {
        args.option(&["--unshare-net"]);
    }
    args.option(&["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"]);

    for dir in ["/usr", "/bin", "/lib", "/lib64", "/etc", "/opt", "/sys"] {
        args.mount_if_present("--ro-bind", Path::new(dir));
    }
    // `/etc/resolv.conf` often links into `/run`, which is not visible otherwise.
    if sandbox.allow_network
        && let Ok(resolv) = fs::canonicalize("/etc/resolv.conf")
        && resolv.starts_with("/run")
    {
        args.mount_if_present("--ro-bind", &resolv);
    }
    if sandbox.allow_gpu {
        for device in [
            "/dev/dri",
            "/dev/nvidia0",
            "/dev/nvidiactl",
            "/dev/nvidia-modeset",
            "/dev/nvidia-uvm",
        ] {
            args.mount_if_present("--dev-bind", Path::new(device));
        }
    }

    // The home directory comes before every socket and file that may live inside it.
    let home = &paths.home_dir;
    if sandbox.allow_home_ro {
        args.mount("--ro-bind", home, home);
    } else {
        args.mount("--bind", &paths.sandbox_home(&app.slug), home);
    }

    args.mount_if_present("--ro-bind", Path::new("/tmp/.X11-unix"));
    if let Some(runtime_dir) = &host.runtime_dir {
        let mut sockets = vec!["bus"];
        sockets.extend(host.wayland_display.as_deref());
        if sandbox.allow_audio {
            sockets.extend(["pipewire-0", "pulse"]);
        }
        for socket in sockets {
            args.mount_if_present("--ro-bind", &runtime_dir.join(socket));
        }
    }
    if let Some(xauthority) = &host.xauthority {
        args.mount_if_present("--ro-bind", xauthority);
    }

    args.mount("--ro-bind", &app.install_path, &app.install_path);
    for path in &sandbox.extra_rw_paths {
        if path.is_absolute() {
            args.mount_if_present("--bind", path);
        }
    }

    let home = home.to_string_lossy();
    args.option(&["--setenv", "HOME", &home, "--chdir", &home]);
    args.0
}

/// Launches a managed application according to its `LaunchProfile` and detaches from it.
///
/// Waits briefly to report immediate startup errors (such as a missing FUSE).
pub fn launch_app(app: &AppRecord, paths: &AppPaths, passthrough_args: &[String]) -> Result<()> {
    launch_app_with_env(app, paths, passthrough_args, &[])
}

/// Like [`launch_app`], forwarding additional per-invocation environment variables (such as from
/// `appimagemanager run --env KEY=VALUE`) safely inside the sandbox when enabled.
pub fn launch_app_with_env(
    app: &AppRecord,
    paths: &AppPaths,
    passthrough_args: &[String],
    extra_env: &[(String, String)],
) -> Result<()> {
    launch_app_with_session(
        app,
        paths,
        passthrough_args,
        extra_env,
        &HostSession::detect(paths),
    )
}

fn launch_app_with_session(
    app: &AppRecord,
    paths: &AppPaths,
    passthrough_args: &[String],
    extra_env: &[(String, String)],
    host: &HostSession,
) -> Result<()> {
    if !app.executable_path.exists() {
        return Err(AimError::NotFound(format!(
            "executable not found at {}",
            app.executable_path.display()
        )));
    }
    ensure_executable(&app.executable_path);

    let plan = plan_for_session(app, paths, passthrough_args, extra_env, host)?;
    if app.launch_profile.sandbox.enabled && !app.launch_profile.sandbox.allow_home_ro {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(paths.sandbox_home(&app.slug))?;
    }

    // A pipe would break as soon as we stop reading it: the app's next write to stdout/stderr
    // would raise SIGPIPE. A file stays writable for as long as the app runs.
    let log_path = paths.launch_log(&app.slug);
    let (stdout, stderr) = match open_launch_log(&log_path) {
        Ok(stderr_file) => {
            let stdout = match stderr_file.try_clone() {
                Ok(stdout_file) => Stdio::from(stdout_file),
                Err(e) => {
                    warn!(
                        "Could not clone launch log handle {}: {e}",
                        log_path.display()
                    );
                    Stdio::null()
                }
            };
            (stdout, Stdio::from(stderr_file))
        }
        Err(e) => {
            warn!("Could not open launch log {}: {e}", log_path.display());
            (Stdio::null(), Stdio::null())
        }
    };

    info!("Launching '{}' via {}", app.name, plan.program.display());
    let mut child = Command::new(&plan.program)
        .args(&plan.args)
        .envs(&plan.env)
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr)
        // Ctrl+C or closing the terminal must not reach the app.
        .process_group(0)
        .spawn()?;

    let deadline = Instant::now() + STARTUP_WINDOW;
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait()? {
            if status.success() {
                return Ok(());
            }
            let output = read_log_tail(&log_path);
            let detail = output.trim().to_owned();
            return Err(classify_immediate_exit(app, &plan, status, detail));
        }
        std::thread::sleep(Duration::from_millis(40));
    }

    // Reap the child when it exits, so a long-running GUI does not collect zombies.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn classify_immediate_exit(
    app: &AppRecord,
    plan: &LaunchPlan,
    status: std::process::ExitStatus,
    detail: String,
) -> AimError {
    let used_extract_and_run = app.launch_profile.sandbox.enabled
        || plan.env.contains_key("APPIMAGE_EXTRACT_AND_RUN")
        || std::env::var_os("APPIMAGE_EXTRACT_AND_RUN").is_some_and(|v| !v.is_empty() && v != "0");
    let may_use_fuse = !app.install_mode.is_extracted() && !used_extract_and_run;
    if may_use_fuse && looks_like_fuse_error(&detail) {
        return AimError::FuseUnavailable {
            app_name: app.name.clone(),
            detail,
        };
    }
    AimError::ExitedImmediately {
        app_name: app.name.clone(),
        status: status.to_string(),
        detail,
    }
}

/// Recognises known AppImage FUSE runtime errors without matching unrelated words like "refused".
fn looks_like_fuse_error(detail: &str) -> bool {
    let lower = detail.to_ascii_lowercase();
    [
        "libfuse.so.2",
        "libfuse.so",
        "/dev/fuse",
        "fusermount",
        "appimages require fuse",
        "cannot mount appimage",
        "dlopen(): error loading libfuse",
        "fuse: ",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn ensure_executable(path: &Path) {
    if let Ok(meta) = fs::metadata(path) {
        let mode = meta.permissions().mode();
        if mode & 0o111 == 0 {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode | 0o100));
        }
    }
}

fn open_launch_log(path: &Path) -> std::io::Result<File> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)?;
    file.set_len(0)?;
    Ok(file)
}

fn read_log_tail(path: &Path) -> String {
    const MAX_TAIL: u64 = 4096;
    let mut buf = Vec::new();
    let read = File::open(path).and_then(|mut file| {
        let len = file.metadata()?.len();
        file.seek(SeekFrom::Start(len.saturating_sub(MAX_TAIL)))?;
        file.read_to_end(&mut buf)
    });
    if let Err(e) = read {
        warn!("Could not read launch log {}: {e}", path.display());
    }
    String::from_utf8_lossy(&buf).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::InstallMode;
    use chrono::Utc;
    use uuid::Uuid;

    fn app(mode: InstallMode, install_path: &str, executable_path: &str) -> AppRecord {
        AppRecord {
            id: Uuid::nil(),
            slug: "demo".into(),
            name: "Demo".into(),
            version: "1".into(),
            comment: String::new(),
            categories: Vec::new(),
            install_mode: mode,
            install_path: install_path.into(),
            executable_path: executable_path.into(),
            bin_symlink: None,
            desktop_file: None,
            icon_name: None,
            installed_icons: Vec::new(),
            source_sha256: None,
            file_size: 0,
            update_info: None,
            custom_update_repo: None,
            exec_args: Vec::new(),
            exec_env: BTreeMap::new(),
            recommended_qt_xcb: false,
            launch_profile: LaunchProfile::default(),
            installed_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    fn paths() -> AppPaths {
        let home = PathBuf::from("/home/u");
        AppPaths::from_roots(
            home.clone(),
            &home.join(".config"),
            &home.join(".local/share"),
            &home.join(".cache"),
        )
    }

    fn plan(app: &AppRecord, host: &HostSession) -> LaunchPlan {
        match plan_for_session(app, &paths(), &["file name".to_owned()], &[], host) {
            Ok(plan) => plan,
            Err(e) => panic!("plan failed: {e}"),
        }
    }

    fn has_run(args: &[String], run: &[&str]) -> bool {
        args.windows(run.len()).any(|w| w == run)
    }

    #[test]
    fn plain_plan_and_preview_match_the_profile() {
        let mut app = app(InstallMode::Library, "/lib/x.AppImage", "/lib/x.AppImage");
        app.launch_profile.extra_args = vec!["--class=foo".into()];
        app.launch_profile
            .env_vars
            .insert("TITLE".into(), "a b".into());
        app.launch_profile
            .env_vars
            .insert("2BAD".into(), "x".into());
        let host = HostSession {
            fuse_available: true,
            ..HostSession::default()
        };
        assert_eq!(
            plan(&app, &host).to_shell_preview(),
            "env TITLE='a b' /lib/x.AppImage --class=foo 'file name'"
        );
        // Without FUSE the AppImage has to unpack itself.
        let env = plan(&app, &HostSession::default()).env;
        assert_eq!(
            env.get("APPIMAGE_EXTRACT_AND_RUN").map(String::as_str),
            Some("1")
        );
    }

    #[test]
    fn upstream_flags_and_environment_are_part_of_every_plan() {
        let mut app = app(InstallMode::Library, "/lib/x.AppImage", "/lib/x.AppImage");
        app.exec_args = vec!["--no-sandbox".into(), "--class=foo".into()];
        app.exec_env = [
            ("FOO", "bar"),
            ("MODE", "a"),
            ("QT_QPA_PLATFORM", "wayland"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .into();
        app.launch_profile.extra_args = vec!["--mine".into()];
        app.launch_profile
            .env_vars
            .insert("MODE".into(), "b".into());
        app.launch_profile.force_qt_xcb = true;
        let host = HostSession {
            bwrap: Some("/usr/bin/bwrap".into()),
            fuse_available: true,
            ..HostSession::default()
        };
        assert_eq!(
            plan(&app, &host).to_shell_preview(),
            "env FOO=bar MODE=b QT_QPA_PLATFORM=xcb /lib/x.AppImage \
             --no-sandbox --class=foo --mine 'file name'"
        );

        app.launch_profile.sandbox.enabled = true;
        let sandboxed = plan(&app, &host);
        assert!(
            sandboxed.env.is_empty(),
            "bwrap process env must stay clean: {:?}",
            sandboxed.env
        );
        assert!(has_run(&sandboxed.args, &["--setenv", "FOO", "bar"]));
        assert!(has_run(&sandboxed.args, &["--setenv", "MODE", "b"]));
        assert!(has_run(
            &sandboxed.args,
            &["--setenv", "QT_QPA_PLATFORM", "xcb"]
        ));
        assert!(
            sandboxed.args.ends_with(
                &[
                    "--",
                    "/lib/x.AppImage",
                    "--no-sandbox",
                    "--class=foo",
                    "--mine",
                    "file name"
                ]
                .map(str::to_owned)
            )
        );
    }

    #[test]
    fn sandbox_plan_persists_home_and_avoids_fuse_and_parent_death() {
        let mut app = app(InstallMode::Library, "/lib/x.AppImage", "/lib/x.AppImage");
        app.launch_profile.sandbox.enabled = true;
        assert!(matches!(
            plan_for_session(&app, &paths(), &[], &[], &HostSession::default()),
            Err(AimError::ToolUnavailable(_))
        ));

        let host = HostSession {
            bwrap: Some("/usr/bin/bwrap".into()),
            fuse_available: true,
            ..HostSession::default()
        };
        let sandboxed = plan(&app, &host);
        assert_eq!(sandboxed.program, Path::new("/usr/bin/bwrap"));
        assert!(sandboxed.env.is_empty());
        assert!(has_run(
            &sandboxed.args,
            &["--setenv", "APPIMAGE_EXTRACT_AND_RUN", "1"]
        ));
        let home = "/home/u/.local/share/appimage-manager/sandboxes/demo";
        assert!(has_run(&sandboxed.args, &["--bind", home, "/home/u"]));
        assert!(has_run(&sandboxed.args, &["--ro-bind", "/sys", "/sys"]));
        assert!(has_run(
            &sandboxed.args,
            &["--", "/lib/x.AppImage", "file name"]
        ));
        assert!(!sandboxed.args.iter().any(|a| a == "--die-with-parent"));
        assert!(!sandboxed.args.iter().any(|a| a == "--unshare-net"));

        app.launch_profile.sandbox.allow_home_ro = true;
        app.launch_profile.sandbox.allow_network = false;
        let args = plan(&app, &host).args;
        assert!(has_run(&args, &["--ro-bind", "/home/u", "/home/u"]));
        assert!(!args.iter().any(|a| a == home));
        assert!(args.iter().any(|a| a == "--unshare-net"));
    }

    #[test]
    fn sandbox_exposes_only_the_sockets_that_exist() {
        let tmp = tempfile::TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        for name in ["bus", "wayland-7", "pulse", "xauth"] {
            assert!(fs::write(tmp.path().join(name), "").is_ok());
        }
        let mut app = app(InstallMode::ExtractUser, "/apps/demo", "/apps/demo/AppRun");
        app.launch_profile.sandbox.enabled = true;
        app.launch_profile.sandbox.extra_rw_paths = vec![tmp.path().into(), "/no/such".into()];
        let host = HostSession {
            bwrap: Some("bwrap".into()),
            fuse_available: false,
            runtime_dir: Some(tmp.path().into()),
            wayland_display: Some("wayland-7".into()),
            xauthority: Some(tmp.path().join("xauth")),
        };
        let bound = |plan: &LaunchPlan, flag: &str, name: &str| {
            let path = tmp.path().join(name).to_string_lossy().into_owned();
            has_run(&plan.args, &[flag, &path, &path])
        };

        let full = plan(&app, &host);
        for name in ["bus", "wayland-7", "pulse", "xauth"] {
            assert!(bound(&full, "--ro-bind", name), "{name}");
        }
        assert!(!bound(&full, "--ro-bind", "pipewire-0"));
        let shared = tmp.path().to_string_lossy();
        assert!(has_run(&full.args, &["--bind", &shared, &shared]));
        assert!(!full.args.iter().any(|a| a == "/no/such"));
        assert!(full.env.is_empty());
        assert!(!has_run(
            &full.args,
            &["--setenv", "APPIMAGE_EXTRACT_AND_RUN", "1"]
        ));
        assert!(has_run(&full.args, &["--setenv", "APPDIR", "/apps/demo"]));

        app.launch_profile.sandbox.allow_audio = false;
        assert!(!bound(&plan(&app, &host), "--ro-bind", "pulse"));
    }

    #[test]
    fn sandbox_passes_ld_preload_only_via_bwrap_setenv() {
        let mut app = app(InstallMode::Library, "/lib/x.AppImage", "/lib/x.AppImage");
        app.exec_env
            .insert("LD_PRELOAD".into(), "/tmp/from-app.so".into());
        app.launch_profile.sandbox.enabled = true;
        let host = HostSession {
            bwrap: Some("/usr/bin/bwrap".into()),
            fuse_available: true,
            ..HostSession::default()
        };
        let extra = vec![("ACTION_MODE".to_owned(), "private".to_owned())];
        let plan = plan_for_session(&app, &paths(), &[], &extra, &host)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        assert!(
            plan.env.is_empty(),
            "bwrap process environment must never receive untrusted variables: {:?}",
            plan.env
        );
        assert!(has_run(
            &plan.args,
            &["--setenv", "LD_PRELOAD", "/tmp/from-app.so"]
        ));
        assert!(has_run(&plan.args, &["--setenv", "ACTION_MODE", "private"]));
    }

    #[test]
    fn ensure_executable_sets_only_owner_execute_bit() {
        let tmp = tempfile::TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let file = tmp.path().join("private.AppImage");
        assert!(fs::write(&file, "x").is_ok());
        assert!(fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).is_ok());
        ensure_executable(&file);
        let mode = fs::metadata(&file)
            .map(|m| m.permissions().mode() & 0o777)
            .unwrap_or(0);
        assert_eq!(mode, 0o700);
    }

    #[test]
    fn unsandboxed_plan_bypasses_stale_sandbox_bin_wrapper() {
        let tmp = tempfile::TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let stale_bin = tmp.path().join("demo");
        assert!(
            fs::write(
                &stale_bin,
                "#!/bin/sh\n# Managed by AppImage Manager\nexec appimagemanager run 'demo' -- \"$@\"\n"
            )
            .is_ok()
        );
        let mut app = app(InstallMode::ExtractUser, "/apps/demo", "/apps/demo/AppRun");
        app.bin_symlink = Some(stale_bin);
        app.launch_profile.sandbox.enabled = false;

        let host = HostSession {
            fuse_available: true,
            ..HostSession::default()
        };
        let p = plan(&app, &host);
        assert_eq!(p.program, Path::new("/apps/demo/AppRun"));
        assert_eq!(p.env.get("APPDIR").map(String::as_str), Some("/apps/demo"));
        assert_eq!(
            p.env.get("DESKTOPINTEGRATION").map(String::as_str),
            Some("1")
        );
    }

    #[test]
    fn fuse_error_classification_ignores_refused_and_extracted_apps() {
        for matched in [
            "dlopen(): error loading libfuse.so.2",
            "AppImages require FUSE to run.",
            "fusermount: fuse device not found",
            "fuse: failed to open /dev/fuse: Permission denied",
            "Cannot mount AppImage, please check your FUSE setup.",
        ] {
            assert!(looks_like_fuse_error(matched), "should match: {matched}");
        }
        for unrelated in [
            "error: Connection refused by database",
            "permission refused",
            "confusion in config",
            "no fuse here",
        ] {
            assert!(
                !looks_like_fuse_error(unrelated),
                "must not match: {unrelated}"
            );
        }

        let tmp = tempfile::TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let paths = AppPaths::from_roots(
            tmp.path().to_path_buf(),
            &tmp.path().join("cfg"),
            &tmp.path().join("data"),
            &tmp.path().join("cache"),
        );
        let write_script = |name: &str, body: &str| {
            let p = tmp.path().join(name);
            assert!(fs::write(&p, body).is_ok());
            assert!(fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).is_ok());
            p
        };
        let host_with_fuse = HostSession {
            fuse_available: true,
            ..HostSession::default()
        };

        // 1) Unextracted app without APPIMAGE_EXTRACT_AND_RUN + real libfuse.so.2 error -> FuseUnavailable.
        let fuse_script = write_script(
            "fuse-fail.AppImage",
            "#!/bin/sh\necho 'dlopen(): error loading libfuse.so.2' >&2\nexit 127\n",
        );
        let lib_app = app(
            InstallMode::Library,
            &fuse_script.to_string_lossy(),
            &fuse_script.to_string_lossy(),
        );
        let err = launch_app_with_session(&lib_app, &paths, &[], &[], &host_with_fuse);
        assert!(
            matches!(err, Err(AimError::FuseUnavailable { ref detail, .. }) if detail.contains("libfuse.so.2")),
            "expected FuseUnavailable, got {err:?}"
        );

        // 2) Same app with extract_and_run=true -> ExitedImmediately (FUSE was bypassed).
        let mut extract_run_app = lib_app.clone();
        extract_run_app.launch_profile.extract_and_run = true;
        let err = launch_app_with_session(&extract_run_app, &paths, &[], &[], &host_with_fuse);
        assert!(
            matches!(err, Err(AimError::ExitedImmediately { .. })),
            "expected ExitedImmediately when extract_and_run=true, got {err:?}"
        );

        // 3) Extracted app printing libfuse.so.2 -> ExitedImmediately (extracted mode never uses FUSE).
        let extracted_app = app(
            InstallMode::ExtractUser,
            &tmp.path().to_string_lossy(),
            &fuse_script.to_string_lossy(),
        );
        let err = launch_app_with_session(&extracted_app, &paths, &[], &[], &host_with_fuse);
        assert!(
            matches!(err, Err(AimError::ExitedImmediately { .. })),
            "expected ExitedImmediately for extracted app, got {err:?}"
        );

        // 4) Unextracted app printing "Connection refused" -> ExitedImmediately, not FuseUnavailable.
        let refused_script = write_script(
            "refused.AppImage",
            "#!/bin/sh\necho 'error: Connection refused by database' >&2\nexit 1\n",
        );
        let refused_app = app(
            InstallMode::Library,
            &refused_script.to_string_lossy(),
            &refused_script.to_string_lossy(),
        );
        let err = launch_app_with_session(&refused_app, &paths, &[], &[], &host_with_fuse);
        assert!(
            matches!(
                err,
                Err(AimError::ExitedImmediately { ref detail, .. })
                    if detail.contains("Connection refused")
            ),
            "expected ExitedImmediately for Connection refused, got {err:?}"
        );
    }
}
