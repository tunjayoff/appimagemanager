use aim_core::appimage::elf::inspect_elf_header;
use aim_core::appimage::inspect_appimage;
use aim_core::integration::launcher::launch_app_with_env;
use aim_core::model::{
    APP_VERSION, AppImageFormat, AppRecord, DefaultInstallMode, InstallMode, LeftoverItem,
    LeftoverKind, ProgressEvent, ProgressStage, UpdateStatus,
};
use aim_core::ops::{
    InstallOptions, PurgeMode, check_app_health, check_app_update, download_update_asset,
    find_user_data_leftovers, install_appimage, remove_leftovers_detailed, remove_stale_downloads,
    scan_maintenance, uninstall_app_with_purge,
};
use aim_core::privilege::execute_manifest_as_root;
use aim_core::{
    AimError, AppPaths, Database, Result, collect_diagnostics, i18n, load_settings,
    migrate_v1_if_present, set_wait_handler,
};
use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use serde::Serialize;
use std::fmt;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use tracing::info;

const BIN_NAME: &str = "appimagemanager";

#[derive(Debug, Parser)]
#[command(
    name = BIN_NAME,
    version = APP_VERSION,
    about = "Install, update, and remove AppImages on Linux",
    args_conflicts_with_subcommands = true
)]
struct Cli {
    /// Optional .AppImage file(s) to open directly in the GUI installer (supports desktop %F).
    #[arg(value_name = "APPIMAGE_FILE")]
    files: Vec<PathBuf>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliInstallMode {
    Library,
    Extract,
    System,
    Custom,
    Register,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CompletionShell {
    Bash,
    Zsh,
    Fish,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Install or upgrade one or more .AppImage files.
    Install {
        /// Path(s) to .AppImage files.
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// Installation mode (defaults to your configured preference).
        #[arg(short, long, value_enum)]
        mode: Option<CliInstallMode>,
        /// Target directory when --mode custom is selected.
        #[arg(short, long)]
        dir: Option<PathBuf>,
        /// Output machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// List all managed applications.
    List {
        /// Output machine-readable JSON.
        #[arg(long)]
        json: bool,
        /// Verify that files, symlinks, and desktop entries exist on disk.
        #[arg(long)]
        check_health: bool,
    },
    /// Inspect an .AppImage file safely (without executing it) or show details for a managed app.
    Info {
        /// Path to an .AppImage file, or slug/name/UUID of a managed app.
        target: String,
        /// Output machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Launch a managed application using its configured launch profile.
    Run {
        /// Slug, name, or UUID of the managed app.
        app: String,
        /// Extra environment variables (KEY=VALUE) passed safely inside the sandbox.
        #[arg(long = "env", value_name = "KEY=VALUE")]
        env: Vec<String>,
        /// Extra arguments passed through to the application.
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Uninstall a managed application cleanly.
    Remove {
        /// Slug, name, or UUID of the managed app.
        app: String,
        /// Also remove matching user configuration/cache directories.
        #[arg(long)]
        purge_data: bool,
        /// Confirm destructive operations (such as purging guessed XDG directories) without prompting.
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Check for and optionally apply updates via GitHub Releases / embedded .upd_info.
    Update {
        /// Specific app slug/name/UUID (omit or pass --all to check all apps).
        #[arg(conflicts_with = "all")]
        app: Option<String>,
        /// Check all managed applications.
        #[arg(long)]
        all: bool,
        /// Only check and report available updates without downloading.
        #[arg(long)]
        check_only: bool,
        /// Apply the update even if the app was renamed in the new version.
        #[arg(long)]
        force: bool,
    },
    /// Scan for orphaned .desktop files, untracked installations and leftover sandbox data.
    Scan {
        /// Remove leftovers that AppImage Manager is certain it created for you.
        #[arg(long)]
        clean: bool,
        /// With --clean, also remove files of unknown origin and the sandbox data of removed apps.
        #[arg(long, requires = "clean")]
        include_unmarked: bool,
        /// With --clean, also remove system-wide items, which may belong to another user.
        #[arg(long, requires = "clean")]
        include_system: bool,
        /// Confirm cleaning even when the database has no registered applications.
        #[arg(short = 'y', long, requires = "clean")]
        yes: bool,
        /// Output machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Print system environment diagnostics (FUSE, bwrap, pkexec, session).
    Diagnostics {
        /// Output machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Print a shell completion script to standard output.
    Completions {
        /// Shell to generate the script for.
        #[arg(value_enum)]
        shell: CompletionShell,
    },
    /// Internal privileged helper invoked via PolicyKit (`pkexec`).
    #[command(name = "__privileged-exec", hide = true)]
    PrivilegedExec {
        #[arg(long)]
        manifest: PathBuf,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    // Handle hidden privileged helper immediately without touching user config/DB.
    if let Some(Commands::PrivilegedExec { manifest }) = cli.command {
        return match execute_manifest_as_root(&manifest) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("privileged-exec error: {e}");
                ExitCode::FAILURE
            }
        };
    }

    // Packages generate completions at build time, where there is no user state to touch either.
    if let Some(Commands::Completions { shell }) = cli.command {
        return report(print_completions(shell));
    }

    init_logging(cli.command.is_none());

    let Some(command) = cli.command else {
        // A mistyped subcommand is parsed as a file name; never answer it with a window.
        if let Some(bogus) = cli.files.iter().find(|path| !path.is_file()) {
            print_error(format_args!(
                "Unknown command or file not found: '{}'. Run with --help for usage.",
                bogus.display()
            ));
            return ExitCode::from(2);
        }
        return run_gui(&cli.files);
    };
    report(run_cli(command))
}

fn report(result: Result<ExitCode>) -> ExitCode {
    result.unwrap_or_else(|e| {
        print_error(format_args!("Error: {e}"));
        ExitCode::FAILURE
    })
}

fn init_logging(is_gui: bool) {
    let default_level = if is_gui { "info" } else { "warn" };
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default_level));
    // `with_ansi` replaces the default check of NO_COLOR, so both are checked here.
    let use_color =
        io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty());
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .with_ansi(use_color)
        // Standard output carries command results, possibly as JSON.
        .with_writer(io::stderr)
        .try_init();
}

/// Like `println!`, but a closed pipe (`appimagemanager list | head -1`) is not an error.
macro_rules! outln {
    ($($arg:tt)*) => { print_line(format_args!($($arg)*))? };
}

fn print_line(line: fmt::Arguments<'_>) -> Result<()> {
    ignore_closed_pipe(writeln!(io::stdout(), "{line}"))
}

fn ignore_closed_pipe(written: io::Result<()>) -> Result<()> {
    match written {
        Err(e) if e.kind() != io::ErrorKind::BrokenPipe => Err(e.into()),
        _ => Ok(()),
    }
}

fn print_completions(shell: CompletionShell) -> Result<ExitCode> {
    let generator = match shell {
        CompletionShell::Bash => clap_complete::Shell::Bash,
        CompletionShell::Zsh => clap_complete::Shell::Zsh,
        CompletionShell::Fish => clap_complete::Shell::Fish,
    };
    // The generators also list hidden subcommands, so the internal ones are left out by hand.
    let cli = Cli::command();
    let mut command = clap::Command::new(BIN_NAME)
        .version(APP_VERSION)
        .args(cli.get_arguments())
        .subcommands(cli.get_subcommands().filter(|cmd| !cmd.is_hide_set()));
    // Generating straight to standard output would panic when the pipe is closed.
    let mut script = Vec::new();
    clap_complete::generate(generator, &mut command, BIN_NAME, &mut script);
    let mut stdout = io::stdout().lock();
    ignore_closed_pipe(stdout.write_all(&script).and_then(|()| stdout.flush()))?;
    Ok(ExitCode::SUCCESS)
}

const fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}' | '\u{061C}'
    )
}

/// Escapes all terminal control characters and Unicode bidi overrides in single-line output.
fn sanitize_terminal(text: &str) -> String {
    if !text.chars().any(|c| c.is_control() || is_bidi_control(c)) {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control() || is_bidi_control(c) {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    out
}

/// Like [`sanitize_terminal`], preserving `\n` so multi-line error messages keep line breaks.
fn sanitize_terminal_multiline(text: &str) -> String {
    if !text
        .chars()
        .any(|c| (c.is_control() && c != '\n') || is_bidi_control(c))
    {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if (c.is_control() && c != '\n') || is_bidi_control(c) {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    out
}

fn sanitize_path(path: &Path) -> String {
    sanitize_terminal(&path.to_string_lossy())
}

fn print_error(line: fmt::Arguments<'_>) {
    // There is nowhere left to report a failure to write to stderr.
    let rendered = sanitize_terminal_multiline(&line.to_string());
    let _ = writeln!(io::stderr(), "{rendered}");
}

fn print_json(value: &impl Serialize) -> Result<()> {
    let json =
        serde_json::to_string_pretty(value).map_err(|e| AimError::Serialization(e.to_string()))?;
    print_line(format_args!("{json}"))
}

/// Serializes `value` as a JSON object with additional fields.
fn json_with_fields(
    value: &impl Serialize,
    fields: impl IntoIterator<Item = (&'static str, serde_json::Value)>,
) -> Result<serde_json::Value> {
    let mut json =
        serde_json::to_value(value).map_err(|e| AimError::Serialization(e.to_string()))?;
    if let Some(object) = json.as_object_mut() {
        object.extend(fields.into_iter().map(|(k, v)| (k.to_owned(), v)));
    }
    Ok(json)
}

#[cfg(feature = "gui")]
fn run_gui(initial_files: &[PathBuf]) -> ExitCode {
    aim_gui::run(initial_files)
}

#[cfg(not(feature = "gui"))]
fn run_gui(_initial_files: &[PathBuf]) -> ExitCode {
    eprintln!(
        "AppImage Manager was built without GUI support (CLI-only). Run with --help for subcommands."
    );
    ExitCode::FAILURE
}

fn run_cli(cmd: Commands) -> Result<ExitCode> {
    set_wait_handler(|notice| print_error(format_args!("{notice}")));
    let paths = AppPaths::resolve()?;
    paths.ensure_base_dirs()?;
    let db = Database::open(&paths.database_file)?;
    if let Err(e) = migrate_v1_if_present(&paths, &db) {
        print_error(format_args!("Warning: {e}"));
    }
    let settings = load_settings(&paths.settings_file)?;
    i18n::set_language_from_setting(&settings.language);

    match cmd {
        Commands::Install {
            files,
            mode,
            dir,
            json,
        } => {
            let mode_explicit = mode.is_some();
            let install_mode = resolve_install_mode(mode, dir, settings.default_install_mode)?;
            let enable_default_sandbox =
                settings.default_sandbox && collect_diagnostics().has_bwrap;
            let options = InstallOptions {
                enable_default_sandbox,
                ..InstallOptions::new(install_mode)
            };
            return install_files(&paths, &db, &files, &options, mode_explicit, json);
        }
        Commands::List { json, check_health } => list_apps(&db, json, check_health)?,
        Commands::Info { target, json } => show_info(&db, &target, json)?,
        Commands::Run { app, env, args } => {
            let extra_env = parse_cli_env_vars(&env)?;
            launch_app_with_env(&find_app(&db, &app)?, &paths, &args, &extra_env)?;
        }
        Commands::Remove {
            app,
            purge_data,
            yes,
        } => {
            let record = find_app(&db, &app)?;
            let purge_mode = resolve_purge_mode(&paths, &record, purge_data, yes)?;
            let res = uninstall_app_with_purge(&paths, &db, &record, purge_mode)?;
            outln!("Removed '{}'", sanitize_terminal(&record.name));
            for path in res.removed_user_data {
                outln!("Purged {}", sanitize_path(&path));
            }
        }
        Commands::Update {
            app,
            all: _,
            check_only,
            force,
        } => {
            remove_stale_downloads(&paths);
            let targets = match app {
                Some(query) => vec![find_app(&db, &query)?],
                None => db.list_apps()?,
            };
            return update_apps(&paths, &db, &targets, check_only, force);
        }
        Commands::Scan {
            clean,
            include_unmarked,
            include_system,
            yes,
            json,
        } => {
            let items = scan_maintenance(&paths, &db)?;
            if !clean {
                if json {
                    print_json(&items)?;
                } else {
                    print_leftovers(&items)?;
                }
                return Ok(ExitCode::SUCCESS);
            }
            if !json {
                print_leftovers(&items)?;
            }
            let cleanup = clean_leftovers(
                &paths,
                &db,
                items,
                CleanOptions {
                    include_unmarked,
                    include_system,
                    yes,
                    json,
                },
            )?;
            if json {
                print_json(&cleanup)?;
            } else if !cleanup.found.is_empty() {
                outln!("Removed {} item(s).", cleanup.removed_count);
                if cleanup.skipped_in_use_count > 0 {
                    outln!(
                        "Skipped {} item(s) currently in use.",
                        cleanup.skipped_in_use_count
                    );
                }
                if cleanup.skipped_count > 0 {
                    outln!(
                        "Kept {} item(s) of uncertain origin or with app data. See --include-unmarked and --include-system.",
                        cleanup.skipped_count
                    );
                }
                if cleanup.failed_count > 0 {
                    print_error(format_args!(
                        "Failed to remove {} item(s).",
                        cleanup.failed_count
                    ));
                }
                if let Some(err) = &cleanup.error {
                    print_error(format_args!("Privileged cleanup error: {err}"));
                }
            }
            return Ok(exit_code(
                cleanup.failed_count + usize::from(cleanup.error.is_some()),
            ));
        }
        Commands::Diagnostics { json } => {
            let diag = collect_diagnostics();
            if json {
                print_json(&diag)?;
            } else {
                outln!("OS:      {}", sanitize_terminal(&diag.os_pretty_name));
                outln!(
                    "Kernel:  {} ({})",
                    sanitize_terminal(&diag.kernel),
                    diag.arch
                );
                outln!(
                    "Session: {} ({})",
                    sanitize_terminal(&diag.session_type),
                    sanitize_terminal(&diag.desktop_env)
                );
                outln!("FUSE2:   {} | FUSE3: {}", diag.has_fuse2, diag.has_fuse3);
                outln!("bwrap:   {} | pkexec: {}", diag.has_bwrap, diag.has_pkexec);
                outln!(
                    "Desktop: update-desktop-database={} | gtk-update-icon-cache={}",
                    diag.has_update_desktop_db,
                    diag.has_icon_cache_tool
                );
            }
        }
        // Handled in `main` before any user state is touched.
        Commands::Completions { .. } | Commands::PrivilegedExec { .. } => {}
    }
    Ok(ExitCode::SUCCESS)
}

fn find_app(db: &Database, query: &str) -> Result<AppRecord> {
    db.find_by_query(query)?
        .ok_or_else(|| AimError::NotFound(query.to_owned()))
}

fn parse_cli_env_vars(raw: &[String]) -> Result<Vec<(String, String)>> {
    let mut parsed = Vec::with_capacity(raw.len());
    for entry in raw {
        let Some((key, value)) = entry.split_once('=') else {
            return Err(AimError::Operation(format!(
                "invalid --env value '{entry}': expected KEY=VALUE"
            )));
        };
        parsed.push((key.to_owned(), value.to_owned()));
    }
    Ok(parsed)
}

fn confirm_prompt(question: &str) -> Result<bool> {
    let mut stderr = io::stderr().lock();
    write!(stderr, "{question} [y/N]: ")?;
    stderr.flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

fn resolve_purge_mode(
    paths: &AppPaths,
    record: &AppRecord,
    purge_data: bool,
    yes: bool,
) -> Result<PurgeMode> {
    if !purge_data {
        return Ok(PurgeMode::None);
    }
    let sandbox_home = paths.sandbox_home(&record.slug);
    let xdg_candidates: Vec<PathBuf> = find_user_data_leftovers(paths, &record.name, &record.slug)
        .into_iter()
        .map(|item| item.path)
        .filter(|path| *path != sandbox_home)
        .collect();
    if xdg_candidates.is_empty() || yes {
        return Ok(PurgeMode::AllUserData);
    }
    if io::stdin().is_terminal() {
        print_error(format_args!(
            "The following XDG user data directories matched '{}' by name:",
            record.name
        ));
        for path in &xdg_candidates {
            print_error(format_args!("  {}", path.display()));
        }
        if confirm_prompt("Remove these user data directories as well?")? {
            Ok(PurgeMode::AllUserData)
        } else {
            Ok(PurgeMode::SandboxOnly)
        }
    } else {
        print_error(format_args!(
            "Skipping name-matched XDG data directories in non-interactive mode (pass --yes to purge them):"
        ));
        for path in &xdg_candidates {
            print_error(format_args!("  {}", path.display()));
        }
        Ok(PurgeMode::SandboxOnly)
    }
}

fn resolve_install_mode(
    mode: Option<CliInstallMode>,
    dir: Option<PathBuf>,
    default_mode: DefaultInstallMode,
) -> Result<InstallMode> {
    match (mode, dir) {
        (Some(CliInstallMode::Custom), Some(dir)) => Ok(InstallMode::Custom { dir }),
        (Some(CliInstallMode::Custom), None) => Err(AimError::Operation(
            "--dir <PATH> is required when using --mode custom".into(),
        )),
        (_, Some(_)) => Err(AimError::Operation(
            "--dir <PATH> can only be used with --mode custom".into(),
        )),
        (Some(CliInstallMode::Library), None) => Ok(InstallMode::Library),
        (Some(CliInstallMode::Extract), None) => Ok(InstallMode::ExtractUser),
        (Some(CliInstallMode::System), None) => Ok(InstallMode::ExtractSystem),
        (Some(CliInstallMode::Register), None) => Ok(InstallMode::RegisterInPlace),
        (None, None) => Ok(default_mode.to_install_mode()),
    }
}

fn looks_like_appimage_path(target: &str) -> bool {
    target.contains('/')
        || target.starts_with('.')
        || target.to_ascii_lowercase().ends_with(".appimage")
}

fn show_info(db: &Database, target: &str, json: bool) -> Result<()> {
    let path = PathBuf::from(target);
    if looks_like_appimage_path(target) {
        if !path.is_file() {
            return Err(AimError::Io(io::Error::new(
                io::ErrorKind::NotFound,
                format!("file not found: {}", path.display()),
            )));
        }
        return show_file_info(&path, json);
    }
    if let Some(app) = db.find_by_query(target)? {
        return show_app_info(&app, json);
    }
    if path.is_file() {
        return show_file_info(&path, json);
    }
    Err(AimError::NotFound(target.to_owned()))
}

/// Installs every file, even after one of them fails.
fn install_files(
    paths: &AppPaths,
    db: &Database,
    files: &[PathBuf],
    options: &InstallOptions,
    mode_explicit: bool,
    json: bool,
) -> Result<ExitCode> {
    let mut report = Vec::new();
    let mut failures = 0usize;
    for file in files {
        let mut effective = options.clone();
        if !mode_explicit
            && effective.mode.is_extracted()
            && inspect_elf_header(file).is_ok_and(|elf| elf.format == AppImageFormat::Type1Iso9660)
        {
            effective.mode = InstallMode::Library;
            print_error(format_args!(
                "Note: {} is a Type 1 AppImage and cannot be extracted; installing into the library instead.",
                sanitize_path(file)
            ));
        }
        let result = install_appimage(paths, db, file, &effective, |ev| {
            info!("[{:>3.0}%] {}", ev.fraction * 100.0, ev.message);
        });
        let source = ("source_file", file.to_string_lossy().into());
        match result {
            Ok(res) => {
                let (status, verb) = if res.was_upgrade {
                    ("upgraded", "Upgraded")
                } else {
                    ("installed", "Installed")
                };
                if json {
                    let fields = [("status", status.into()), source];
                    report.push(json_with_fields(&res.record, fields)?);
                } else {
                    outln!(
                        "{verb} {} v{} [{}] -> {}",
                        sanitize_terminal(&res.record.name),
                        sanitize_terminal(&res.record.version),
                        sanitize_terminal(&res.record.install_mode.to_string()),
                        sanitize_path(&res.record.install_path)
                    );
                }
            }
            Err(e) => {
                failures += 1;
                print_error(format_args!("Failed to install {}: {e}", file.display()));
                if json {
                    let fields = [
                        ("status", "failed".into()),
                        source,
                        ("error", e.to_string().into()),
                    ];
                    report.push(json_with_fields(&serde_json::Map::new(), fields)?);
                }
            }
        }
    }
    if json {
        print_json(&report)?;
    } else if files.len() > 1 {
        outln!("{} installed, {failures} failed", files.len() - failures);
    }
    Ok(exit_code(failures))
}

fn exit_code(failures: usize) -> ExitCode {
    if failures == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn list_apps(db: &Database, json: bool, check_health: bool) -> Result<()> {
    let apps = db.list_apps()?;
    if json {
        if !check_health {
            return print_json(&apps);
        }
        let mut entries = Vec::new();
        for app in &apps {
            let health = serde_json::to_value(check_app_health(app))
                .map_err(|e| AimError::Serialization(e.to_string()))?;
            entries.push(json_with_fields(app, [("health", health)])?);
        }
        return print_json(&entries);
    }
    if apps.is_empty() {
        return print_line(format_args!("No managed AppImages."));
    }
    outln!(
        "{:<24} {:<14} {:<16} {:<10} PATH",
        "SLUG",
        "VERSION",
        "MODE",
        "STATUS"
    );
    for app in apps {
        let status = if !check_health {
            "-"
        } else if check_app_health(&app).is_ok() {
            "OK"
        } else {
            "MISSING"
        };
        outln!(
            "{:<24} {:<14} {:<16} {:<10} {}",
            sanitize_terminal(&app.slug),
            sanitize_terminal(&app.version),
            app.install_mode.as_key(),
            status,
            sanitize_path(&app.install_path)
        );
    }
    Ok(())
}

fn show_file_info(path: &Path, json: bool) -> Result<()> {
    let meta = inspect_appimage(path)?;
    if json {
        return print_json(&serde_json::json!({
            "name": meta.name,
            "slug": meta.slug,
            "version": meta.version,
            "comment": meta.comment,
            "format": meta.format,
            "file_size": meta.file_size,
            "sha256": meta.sha256,
            "icons_found": meta.icons.len(),
            "update_info": meta.update_info,
            "qt5_needs_xcb_fallback": meta.qt5_needs_xcb_fallback,
        }));
    }
    outln!("Name:        {}", sanitize_terminal(&meta.name));
    outln!("Slug:        {}", sanitize_terminal(&meta.slug));
    outln!(
        "Version:     {}",
        sanitize_terminal(meta.version.as_deref().unwrap_or("unknown"))
    );
    outln!("Format:      {:?}", meta.format);
    outln!("Size:        {} bytes", meta.file_size);
    outln!("SHA-256:     {}", sanitize_terminal(&meta.sha256));
    outln!("Icons:       {} embedded", meta.icons.len());
    outln!("Qt5 XCB:     {}", meta.qt5_needs_xcb_fallback);
    if let Some(upd) = meta.update_info {
        outln!("Update Info: {}", sanitize_terminal(&upd));
    }
    Ok(())
}

fn show_app_info(app: &AppRecord, json: bool) -> Result<()> {
    if json {
        return print_json(app);
    }
    let health = if check_app_health(app).is_ok() {
        "OK"
    } else {
        "Missing files"
    };
    outln!("ID:          {}", app.id);
    outln!("Name:        {}", sanitize_terminal(&app.name));
    outln!("Slug:        {}", sanitize_terminal(&app.slug));
    outln!("Version:     {}", sanitize_terminal(&app.version));
    outln!(
        "Mode:        {}",
        sanitize_terminal(&app.install_mode.to_string())
    );
    outln!("Health:      {health}");
    outln!("InstallPath: {}", sanitize_path(&app.install_path));
    if let Some(desk) = &app.desktop_file {
        outln!("DesktopFile: {}", sanitize_path(desk));
    }
    if let Some(sha) = &app.source_sha256 {
        outln!("SHA-256:     {}", sanitize_terminal(sha));
    }
    outln!("Sandbox:     {}", app.launch_profile.sandbox.enabled);
    Ok(())
}

struct CliProgress {
    is_tty: bool,
    last_stage: Option<ProgressStage>,
    last_bucket: u8,
    wrote_inline: bool,
}

impl CliProgress {
    fn new() -> Self {
        Self {
            is_tty: io::stderr().is_terminal(),
            last_stage: None,
            last_bucket: u8::MAX,
            wrote_inline: false,
        }
    }

    fn report(&mut self, ev: &ProgressEvent) {
        let fraction = ev.fraction.clamp(0.0, 1.0);
        let pct = fraction * 100.0;
        let msg = sanitize_terminal(&ev.message);
        if ev.stage == ProgressStage::Download {
            let bucket = u8::from(fraction >= 0.25)
                + u8::from(fraction >= 0.50)
                + u8::from(fraction >= 0.75)
                + u8::from(fraction >= 1.0);
            let stage_changed = self.last_stage != Some(ev.stage);
            if self.is_tty {
                if stage_changed || bucket != self.last_bucket || fraction >= 1.0 {
                    let mut stderr = io::stderr().lock();
                    let _ = write!(stderr, "\r  [{pct:>3.0}%] {msg}");
                    let _ = stderr.flush();
                    self.wrote_inline = true;
                }
            } else if stage_changed || bucket != self.last_bucket {
                let _ = writeln!(io::stderr(), "  [{pct:>3.0}%] {msg}");
            }
            self.last_stage = Some(ev.stage);
            self.last_bucket = bucket;
            return;
        }
        if self.last_stage != Some(ev.stage) {
            self.finish();
            let _ = writeln!(io::stderr(), "  [{pct:>3.0}%] {msg}");
            self.last_stage = Some(ev.stage);
            self.last_bucket = u8::MAX;
        }
    }

    fn finish(&mut self) {
        if self.wrote_inline {
            let _ = writeln!(io::stderr());
            self.wrote_inline = false;
        }
    }
}

/// Checks every app and applies the available updates, even after one of them fails.
fn update_apps(
    paths: &AppPaths,
    db: &Database,
    apps: &[AppRecord],
    check_only: bool,
    force: bool,
) -> Result<ExitCode> {
    if apps.is_empty() {
        outln!("No managed AppImages to update.");
        return Ok(ExitCode::SUCCESS);
    }
    let rt = tokio::runtime::Runtime::new()?;
    update_apps_with(
        paths,
        db,
        apps,
        check_only,
        force,
        |app| rt.block_on(check_app_update(app)),
        |candidate, dest_dir, on_progress| {
            rt.block_on(download_update_asset(candidate, dest_dir, on_progress))
        },
    )
}

fn update_apps_with<C, D>(
    paths: &AppPaths,
    db: &Database,
    apps: &[AppRecord],
    check_only: bool,
    force: bool,
    mut check_update: C,
    mut download_asset: D,
) -> Result<ExitCode>
where
    C: FnMut(&AppRecord) -> Result<UpdateStatus>,
    D: FnMut(
        &aim_core::model::UpdateCandidate,
        &Path,
        &mut dyn FnMut(ProgressEvent),
    ) -> Result<PathBuf>,
{
    if apps.is_empty() {
        outln!("No managed AppImages to update.");
        return Ok(ExitCode::SUCCESS);
    }
    let mut failures = 0usize;
    for (idx, app) in apps.iter().enumerate() {
        let candidate = match check_update(app) {
            Ok(UpdateStatus::NoSource) => {
                outln!("No update source: {}", sanitize_terminal(&app.name));
                continue;
            }
            Ok(UpdateStatus::UpToDate) => {
                outln!(
                    "Up to date: {} {}",
                    sanitize_terminal(&app.name),
                    sanitize_terminal(&app.version)
                );
                continue;
            }
            Ok(UpdateStatus::Available(candidate)) => candidate,
            Err(e @ AimError::RateLimited { .. }) => {
                failures += 1;
                print_error(format_args!(
                    "Update check failed for {}: {e}",
                    sanitize_terminal(&app.name)
                ));
                let skipped = apps.len().saturating_sub(idx + 1);
                if skipped > 0 {
                    print_error(format_args!(
                        "Stopping remaining update checks due to GitHub API rate limit ({skipped} skipped)."
                    ));
                }
                break;
            }
            Err(e) => {
                failures += 1;
                print_error(format_args!(
                    "Update check failed for {}: {e}",
                    sanitize_terminal(&app.name)
                ));
                continue;
            }
        };
        outln!(
            "Update available: {} {} -> {} ({})",
            sanitize_terminal(&candidate.app_name),
            sanitize_terminal(&candidate.current_version),
            sanitize_terminal(&candidate.latest_version),
            sanitize_terminal(&candidate.asset_name)
        );
        if check_only {
            continue;
        }

        let options = InstallOptions {
            force_target: force,
            ..InstallOptions::for_upgrade(app)
        };
        let mut progress = CliProgress::new();
        let result = {
            let mut on_download = |ev: ProgressEvent| progress.report(&ev);
            download_asset(&candidate, &paths.downloads_dir(), &mut on_download)
        }
        .and_then(|file| {
            let result = install_appimage(paths, db, &file, &options, |ev| {
                progress.report(&ev);
            });
            let _ = std::fs::remove_file(&file);
            result
        });
        progress.finish();
        match result {
            Ok(res) => outln!(
                "Updated {} to v{}",
                sanitize_terminal(&res.record.name),
                sanitize_terminal(&res.record.version)
            ),
            Err(e) => {
                failures += 1;
                print_error(format_args!(
                    "Update failed for {}: {e}",
                    sanitize_terminal(&app.name)
                ));
                if matches!(e, AimError::AppMismatch { .. }) {
                    print_error(format_args!(
                        "If the app was renamed, run: appimagemanager update {} --force",
                        sanitize_terminal(&app.slug)
                    ));
                }
            }
        }
    }
    Ok(exit_code(failures))
}

fn print_leftovers(items: &[LeftoverItem]) -> Result<()> {
    if items.is_empty() {
        return print_line(format_args!("No leftovers or orphaned files found."));
    }
    for item in items {
        let note = if item.may_belong_to_other_user {
            " [system-wide, may belong to another user]"
        } else {
            ""
        };
        outln!(
            "[{:?}] {} ({}){note}",
            item.kind,
            sanitize_terminal(&item.label),
            sanitize_path(&item.path)
        );
    }
    Ok(())
}

/// What `scan --clean` did; the output of `scan --clean --json`.
#[derive(Debug, Serialize)]
struct CleanupReport {
    found: Vec<LeftoverItem>,
    removed: Vec<PathBuf>,
    skipped_in_use: Vec<PathBuf>,
    failed: Vec<PathBuf>,
    removed_count: usize,
    /// Items that need an explicit `--include-…` option.
    skipped_count: usize,
    skipped_in_use_count: usize,
    failed_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Debug, Clone, Copy)]
struct CleanOptions {
    include_unmarked: bool,
    include_system: bool,
    yes: bool,
    json: bool,
}

/// Removes the certain leftovers, plus the uncertain ones that the user opted into.
fn clean_leftovers(
    paths: &AppPaths,
    db: &Database,
    found: Vec<LeftoverItem>,
    opts: CleanOptions,
) -> Result<CleanupReport> {
    let selected: Vec<LeftoverItem> = found
        .iter()
        .filter(|item| {
            let known_origin = matches!(
                item.kind,
                LeftoverKind::MarkedInstallDir | LeftoverKind::OrphanDesktopFile
            );
            (known_origin || opts.include_unmarked)
                && (!item.may_belong_to_other_user || opts.include_system)
        })
        .cloned()
        .collect();

    if !selected.is_empty() && !opts.yes && db.list_apps()?.is_empty() {
        if !opts.json && io::stdin().is_terminal() {
            print_error(format_args!(
                "Warning: the database has no registered apps. Cleaning would delete {} detected item(s).",
                selected.len()
            ));
            if !confirm_prompt("Continue cleaning anyway?")? {
                return Err(AimError::Operation(
                    "cleaning cancelled because the database has no registered apps".into(),
                ));
            }
        } else {
            return Err(AimError::Operation(
                "database has no registered apps; refusing to clean without --yes to prevent accidental data loss".into(),
            ));
        }
    }

    let outcome = if selected.is_empty() {
        aim_core::ops::LeftoverRemovalOutcome::default()
    } else {
        remove_leftovers_detailed(paths, db, &selected)?
    };
    Ok(CleanupReport {
        removed_count: outcome.removed.len(),
        skipped_count: found.len() - selected.len(),
        skipped_in_use_count: outcome.skipped_in_use.len(),
        failed_count: outcome.failed.len(),
        removed: outcome.removed,
        skipped_in_use: outcome.skipped_in_use,
        failed: outcome.failed,
        error: outcome.privileged_error,
        found,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_terminal_escapes_control_and_bidi_chars_preserving_utf8() {
        let evil = "Good\x1b]0;OWNED\x07\nLine\u{009b}31m\u{202E}App";
        let clean = sanitize_terminal(evil);
        assert!(!clean.contains('\x1b'));
        assert!(!clean.contains('\x07'));
        assert!(!clean.contains('\n'));
        assert!(!clean.contains('\u{009b}'));
        assert!(!clean.contains('\u{202E}'));
        assert!(clean.contains("Good"));
        assert!(clean.contains("App"));

        assert_eq!(sanitize_terminal("Işık İzle 2.0"), "Işık İzle 2.0");
        assert_eq!(
            sanitize_terminal_multiline("Line 1\nLine 2\x1b[31m"),
            "Line 1\nLine 2\\u{1b}[31m"
        );
    }

    #[test]
    fn resolve_install_mode_uses_default_and_rejects_dir_mismatch() {
        assert_eq!(
            resolve_install_mode(None, None, DefaultInstallMode::ExtractUser).ok(),
            Some(InstallMode::ExtractUser)
        );
        assert_eq!(
            resolve_install_mode(
                Some(CliInstallMode::Custom),
                Some(PathBuf::from("/tmp/apps")),
                DefaultInstallMode::Library
            )
            .ok(),
            Some(InstallMode::Custom {
                dir: PathBuf::from("/tmp/apps"),
            })
        );
        assert!(
            resolve_install_mode(
                Some(CliInstallMode::Library),
                Some(PathBuf::from("/tmp/apps")),
                DefaultInstallMode::Library
            )
            .is_err()
        );
        assert!(
            resolve_install_mode(
                None,
                Some(PathBuf::from("/tmp/apps")),
                DefaultInstallMode::Library
            )
            .is_err()
        );
        assert!(
            resolve_install_mode(
                Some(CliInstallMode::Custom),
                None,
                DefaultInstallMode::Library
            )
            .is_err()
        );
    }

    #[test]
    fn update_apps_stops_after_rate_limit() {
        let tmp = tempfile::TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let paths = AppPaths::from_roots(
            tmp.path().to_path_buf(),
            &tmp.path().join("cfg"),
            &tmp.path().join("data"),
            &tmp.path().join("cache"),
        );
        paths
            .ensure_base_dirs()
            .unwrap_or_else(|e| panic!("dirs: {e}"));
        let db = Database::open(&paths.database_file).unwrap_or_else(|e| panic!("db: {e}"));
        let mut elf = [0u8; 64];
        elf[..4].copy_from_slice(b"\x7fELF");
        elf[4..7].copy_from_slice(&[2, 1, 1]);
        elf[8..11].copy_from_slice(b"AI\x01");
        elf[40..48].copy_from_slice(&64u64.to_le_bytes());

        for name in ["First.AppImage", "Second.AppImage", "Third.AppImage"] {
            let file = tmp.path().join(name);
            std::fs::write(&file, elf).unwrap_or_else(|e| panic!("write {name}: {e}"));
            install_appimage(
                &paths,
                &db,
                &file,
                &InstallOptions::new(InstallMode::Library),
                |_| {},
            )
            .unwrap_or_else(|e| panic!("install {name}: {e}"));
        }
        let apps = db.list_apps().unwrap_or_else(|e| panic!("list: {e}"));
        assert_eq!(apps.len(), 3);
        let mut checked = 0usize;
        let code = update_apps_with(
            &paths,
            &db,
            &apps,
            true,
            false,
            |_| {
                checked += 1;
                Err(AimError::RateLimited {
                    repo: "owner/repo".into(),
                    retry_after_secs: Some(60),
                })
            },
            |_, _, _| unreachable!("check_only never downloads"),
        )
        .unwrap_or_else(|e| panic!("update_apps_with: {e}"));
        assert_eq!(code, ExitCode::FAILURE);
        assert_eq!(
            checked, 1,
            "must stop checking remaining apps on RateLimited"
        );
    }
}
