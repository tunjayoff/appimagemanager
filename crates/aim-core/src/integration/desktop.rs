use crate::error::{AimError, Result};
use crate::model::{AppImageMetadata, LaunchProfile};
use crate::paths::CLI_BIN_NAME;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use tracing::{debug, warn};
use uuid::Uuid;
use which::which;

pub const MANAGED_KEY: &str = "X-AppImageManager-Managed";
pub const MANAGED_ID_KEY: &str = "X-AppImageManager-Id";
/// The AppImage's own `Exec=` value, kept so that later profile edits can rebuild the command
/// line without losing the flags chosen by the app's author.
pub const ORIGINAL_EXEC_KEY: &str = "X-AppImageManager-OriginalExec";
/// Legacy v1 comment marker recognized by the orphan scanner for seamless cleanup.
pub const LEGACY_V1_MARKER: &str = "Managed by AppImage Manager";

/// Parsed subset of a Freedesktop `[Desktop Entry]` file.
#[derive(Debug, Clone, Default)]
pub struct ParsedDesktopEntry {
    pub name: Option<String>,
    pub version: Option<String>,
    pub comment: Option<String>,
    pub generic_name: Option<String>,
    pub exec: Option<String>,
    pub icon: Option<String>,
    pub categories: Vec<String>,
    pub mime_types: Vec<String>,
    pub keywords: Vec<String>,
    pub startup_wm_class: Option<String>,
    pub terminal: bool,
}

/// Parses a Freedesktop `.desktop` file's `[Desktop Entry]` section.
#[must_use]
pub fn parse_desktop_entry(content: &str) -> ParsedDesktopEntry {
    let mut parsed = ParsedDesktopEntry::default();
    let mut in_entry = false;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        if value.is_empty() {
            continue;
        }

        match key {
            "Name" => parsed.name = Some(value.to_owned()),
            "X-AppImage-Version" => parsed.version = Some(value.to_owned()),
            "Version" if parsed.version.is_none() => {
                // Spec `Version=` is desktop-entry spec version (1.0/1.5), only use if not 1.0/1.1/1.5
                if !matches!(value, "1.0" | "1.1" | "1.2" | "1.4" | "1.5") {
                    parsed.version = Some(value.to_owned());
                }
            }
            "Comment" => parsed.comment = Some(value.to_owned()),
            "GenericName" => parsed.generic_name = Some(value.to_owned()),
            "Exec" => parsed.exec = Some(value.to_owned()),
            "Icon" => parsed.icon = Some(value.to_owned()),
            "Categories" => parsed.categories = split_semicolon_list(value),
            "MimeType" => parsed.mime_types = split_semicolon_list(value),
            "Keywords" => parsed.keywords = split_semicolon_list(value),
            "StartupWMClass" => parsed.startup_wm_class = Some(value.to_owned()),
            "Terminal" => parsed.terminal = value.eq_ignore_ascii_case("true"),
            _ => {}
        }
    }

    parsed
}

/// Escapes a literal argument for a Desktop Entry `Exec=` line.
///
/// Applies all three layers of the specification: `%` becomes `%%`, reserved characters are
/// quoted, and the result is escaped again as a `string` value. A literal `$` is therefore
/// written as `\\$` and a literal backslash as `\\\\`.
#[must_use]
pub fn escape_desktop_exec_arg(arg: &str) -> String {
    quote_exec_token(&arg.replace('%', "%%"))
}

/// Quotes one `Exec=` token but leaves `%` sequences alone, so field codes stay active.
fn quote_exec_token(token: &str) -> String {
    const RESERVED: &[char] = &[
        ' ', '\t', '\n', '\r', '"', '\'', '\\', '>', '<', '~', '|', '&', ';', '$', '*', '?', '#',
        '(', ')', '`',
    ];
    if token.is_empty() {
        return "\"\"".to_owned();
    }
    if !token.contains(RESERVED) {
        return token.to_owned();
    }
    let mut quoted = String::with_capacity(token.len() + 4);
    quoted.push('"');
    for ch in token.chars() {
        if matches!(ch, '"' | '`' | '$' | '\\') {
            quoted.push('\\');
        }
        quoted.push(ch);
    }
    quoted.push('"');
    escape_string_value(&quoted)
}

/// Escapes a Desktop Entry value of type `string`.
fn escape_string_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

/// Reverses [`escape_string_value`]. Unknown escapes are kept as written, because many
/// real-world files contain a single-escaped `\"` or `\$`.
fn unescape_string_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('\\') | None => out.push('\\'),
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
        }
    }
    out
}

/// An `Exec=` value split into its parts. Tokens keep their `%` sequences.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ParsedExec {
    /// Assignments from a leading `env KEY=VALUE …`.
    pub env: Vec<(String, String)>,
    pub program: String,
    pub args: Vec<String>,
}

pub(crate) fn parse_exec(raw: &str) -> ParsedExec {
    let unescaped = unescape_string_value(raw);
    // Malformed quoting is common enough that a plain split is better than losing every flag.
    let tokens = crate::shell::parse_shell_args(&unescaped).unwrap_or_else(|_| {
        unescaped
            .split_whitespace()
            .map(|t| t.trim_matches('"').to_owned())
            .collect()
    });

    let mut parsed = ParsedExec::default();
    let mut tokens = tokens.into_iter().peekable();
    if tokens.peek().is_some_and(|t| base_name(t) == "env") {
        tokens.next();
        while let Some(token) = tokens.peek() {
            if let Some((key, value)) = token.split_once('=')
                && is_valid_env_key(key)
            {
                parsed.env.push((key.to_owned(), value.to_owned()));
            } else if matches!(token.as_str(), "-u" | "--unset" | "-C" | "--chdir") {
                tokens.next();
            } else if !token.starts_with('-') {
                break;
            }
            tokens.next();
        }
    }
    parsed.program = tokens.next().unwrap_or_default();
    parsed.args = tokens.collect();

    // `sh -c "app %U"`: the arguments belong to the shell, not to the app.
    if matches!(base_name(&parsed.program), "sh" | "bash" | "dash" | "zsh") {
        parsed.args = extract_field_code(raw)
            .map(|code| vec![code.to_owned()])
            .unwrap_or_default();
    }
    parsed
}

/// The flags and environment that an app's author put on the `Exec=` line.
///
/// They apply however the app is started, so they are stored with the app and added by
/// [`build_launch_plan`](crate::integration::launcher::build_launch_plan).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpstreamCommand {
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
}

impl UpstreamCommand {
    /// Reads an `Exec=` value. The program and every argument with a field code are left out:
    /// only the desktop environment can expand `%U` and the like.
    #[must_use]
    pub fn from_exec(raw: &str) -> Self {
        let parsed = parse_exec(raw);
        Self {
            args: parsed.args.iter().filter_map(|a| literal_arg(a)).collect(),
            env: parsed
                .env
                .into_iter()
                .map(|(key, value)| (key, value.replace("%%", "%")))
                .collect(),
        }
    }

    /// Reads the original command that we keep in the desktop entries we write.
    #[must_use]
    pub fn from_managed_entry(content: &str) -> Option<Self> {
        let sections = split_sections(content);
        let entry = sections.iter().find(|section| is_main_section(section))?;
        section_value(entry, ORIGINAL_EXEC_KEY).map(Self::from_exec)
    }
}

/// The letters of the active field codes in a token; `%%` is a literal percent sign.
fn field_codes(token: &str) -> Vec<char> {
    let mut codes = Vec::new();
    let mut chars = token.chars();
    while let Some(ch) = chars.next() {
        if ch == '%'
            && let Some(code) = chars.next()
            && code.is_ascii_alphabetic()
        {
            codes.push(code);
        }
    }
    codes
}

/// The argument an app receives for `token`, or `None` when that depends on a field code.
fn literal_arg(token: &str) -> Option<String> {
    field_codes(token)
        .is_empty()
        .then(|| token.replace("%%", "%"))
}

fn base_name(program: &str) -> &str {
    program.rsplit('/').next().unwrap_or(program)
}

/// Builds the `Exec=` value for a managed app.
///
/// Only the executable of `original_exec_template` is replaced; its flags, environment
/// assignments and field codes are kept. `%U` is added when the template has no field code.
///
/// With the sandbox enabled the command goes through `appimagemanager run <slug> -- …`, so apps
/// started from the desktop menu are confined exactly like those started from the GUI or CLI.
/// `run` adds the template's flags and environment itself, so the line does not repeat them.
#[must_use]
pub fn build_desktop_exec_line(
    slug: &str,
    exec_path: &Path,
    profile: &LaunchProfile,
    original_exec_template: Option<&str>,
) -> String {
    let original = original_exec_template.map(parse_exec).unwrap_or_default();
    if profile.sandbox.enabled {
        let upstream = original_exec_template
            .map(UpstreamCommand::from_exec)
            .unwrap_or_default();
        render_sandboxed_exec(slug, original, &upstream, Some("%U"))
    } else {
        render_exec(exec_path, profile, original, Some("%U"))
    }
}

fn render_exec(
    exec_path: &Path,
    profile: &LaunchProfile,
    original: ParsedExec,
    default_field_code: Option<&str>,
) -> String {
    // Later assignments win.
    let mut env: Vec<(String, String)> = Vec::new();
    let mut set_env = |key: &str, escaped: String| {
        env.retain(|(k, _)| k != key);
        env.push((key.to_owned(), escaped));
    };
    for (key, value) in &original.env {
        set_env(key, quote_exec_token(&format!("{key}={value}")));
    }
    for (key, value) in profile_env(profile) {
        set_env(&key, escape_desktop_exec_arg(&format!("{key}={value}")));
    }

    let mut args = original.args;
    let extra_args = profile
        .extra_args
        .iter()
        .map(|arg| arg.replace('%', "%%"))
        .collect::<Vec<_>>();
    let split_at = args.iter().position(|arg| takes_files(arg));
    let insert_at = split_at.unwrap_or(args.len());
    args.splice(insert_at..insert_at, extra_args);
    if split_at.is_none() {
        args.extend(default_field_code.map(str::to_owned));
    }

    let env = env.into_iter().map(|(_, escaped)| escaped).collect();
    let command = vec![escape_desktop_exec_arg(&exec_path.to_string_lossy())];
    join_exec(env, command, &args)
}

/// Builds a command that delegates to `appimagemanager run`, leaving out what `run` adds itself:
/// the profile and `upstream`, the command of the app's main entry.
///
/// Action-specific environment variables are forwarded as `--env KEY=VALUE` flags to
/// `appimagemanager run` rather than prefixed with `env`, so untrusted variables such as
/// `LD_PRELOAD` are never applied to `appimagemanager` or `bwrap` outside the sandbox.
fn render_sandboxed_exec(
    slug: &str,
    original: ParsedExec,
    upstream: &UpstreamCommand,
    default_field_code: Option<&str>,
) -> String {
    // An action usually repeats the flags of the main entry before its own. They are dropped
    // only as a whole: removing `--profile` from `--profile private` would break the command.
    let literal: Vec<(usize, String)> = original
        .args
        .iter()
        .enumerate()
        .filter_map(|(index, arg)| Some((index, literal_arg(arg)?)))
        .collect();
    let repeated: Vec<usize> = literal
        .windows(upstream.args.len().max(1))
        .find(|window| window.iter().map(|(_, arg)| arg).eq(&upstream.args))
        .map(|window| window.iter().map(|(index, _)| *index).collect())
        .unwrap_or_default();
    let mut args: Vec<String> = original
        .args
        .into_iter()
        .enumerate()
        .filter(|(index, _)| !repeated.contains(index))
        .map(|(_, arg)| arg)
        .collect();
    if !args.iter().any(|arg| takes_files(arg)) {
        args.extend(default_field_code.map(str::to_owned));
    }

    let mut command = vec![manager_exec_command(), "run".to_owned()];
    for (key, value) in &original.env {
        if upstream.env.get(key) != Some(&value.replace("%%", "%")) {
            command.push("--env".to_owned());
            command.push(quote_exec_token(&format!("{key}={value}")));
        }
    }
    command.push(slug.to_owned());
    command.push("--".to_owned());
    join_exec(Vec::new(), command, &args)
}

/// Joins escaped assignments, an escaped command and raw arguments into an `Exec=` value.
fn join_exec(env: Vec<String>, command: Vec<String>, args: &[String]) -> String {
    let mut parts = Vec::new();
    if !env.is_empty() {
        parts.push("env".to_owned());
        parts.extend(env);
    }
    parts.extend(command);
    parts.extend(args.iter().map(|arg| quote_exec_token(arg)));
    parts.join(" ")
}

/// Whether the desktop environment replaces a part of `token` with the opened files.
fn takes_files(token: &str) -> bool {
    field_codes(token)
        .iter()
        .any(|code| matches!(code, 'U' | 'F' | 'u' | 'f'))
}

/// Absolute path to the AppImage Manager executable when resolvable.
#[must_use]
pub(crate) fn manager_binary_path() -> PathBuf {
    locate_manager(std::env::current_exe().ok(), || which(CLI_BIN_NAME).ok())
}

/// The escaped `Exec=` token that starts AppImage Manager itself.
///
/// The path is absolute because the `PATH` of a desktop session often lacks `~/.local/bin`, and
/// menus hide entries whose program they cannot find.
#[must_use]
pub fn manager_exec_command() -> String {
    escape_desktop_exec_arg(&manager_binary_path().to_string_lossy())
}

fn locate_manager(
    current_exe: Option<PathBuf>,
    find_in_path: impl FnOnce() -> Option<PathBuf>,
) -> PathBuf {
    // The name differs in tests, and after an update that replaced the running binary.
    current_exe
        .filter(|exe| exe.file_name().is_some_and(|name| name == CLI_BIN_NAME))
        .or_else(find_in_path)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| PathBuf::from(CLI_BIN_NAME))
}

/// Environment variables that a profile adds, excluding names a shell could not export.
fn profile_env(profile: &LaunchProfile) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    if profile.force_qt_xcb {
        env.insert("QT_QPA_PLATFORM".to_owned(), "xcb".to_owned());
    }
    if profile.extract_and_run {
        env.insert("APPIMAGE_EXTRACT_AND_RUN".to_owned(), "1".to_owned());
    }
    for (key, value) in &profile.env_vars {
        if is_valid_env_key(key) {
            env.insert(key.clone(), value.clone());
        }
    }
    env
}

/// Generates complete `.desktop` content preserving original metadata and adding our managed tags.
#[must_use]
pub fn render_desktop_entry(
    app_id: Uuid,
    meta: &AppImageMetadata,
    exec_target: &Path,
    icon_value: &str,
    profile: &LaunchProfile,
) -> String {
    // Prefer the AppImage's own `.desktop` file: it carries localized keys and actions.
    if let Some(raw) = &meta.raw_desktop_entry {
        let identity = EntryIdentity {
            app_id,
            icon_value,
            name: &meta.name,
        };
        if let Some(patched) =
            rewrite_desktop_entry(raw, &meta.slug, exec_target, profile, Some(&identity))
        {
            return patched;
        }
    }

    let exec_line = build_desktop_exec_line(
        &meta.slug,
        exec_target,
        profile,
        meta.exec_template.as_deref(),
    );
    let try_exec = escape_string_value(&exec_target.to_string_lossy());

    let mut out = String::new();
    out.push_str("[Desktop Entry]\n");
    out.push_str("Type=Application\n");
    let _ = writeln!(out, "Name={}", sanitize_desktop_value(&meta.name));
    if let Some(gen_name) = &meta.generic_name {
        let _ = writeln!(out, "GenericName={}", sanitize_desktop_value(gen_name));
    }
    if let Some(comment) = &meta.comment {
        let _ = writeln!(out, "Comment={}", sanitize_desktop_value(comment));
    }
    let _ = writeln!(out, "Exec={exec_line}");
    let _ = writeln!(out, "TryExec={try_exec}");
    let _ = writeln!(out, "Icon={}", sanitize_desktop_value(icon_value));
    if !meta.categories.is_empty() {
        let _ = writeln!(out, "Categories={};", meta.categories.join(";"));
    }
    if !meta.mime_types.is_empty() {
        let _ = writeln!(out, "MimeType={};", meta.mime_types.join(";"));
    }
    if !meta.keywords.is_empty() {
        let _ = writeln!(out, "Keywords={};", meta.keywords.join(";"));
    }
    if let Some(wm_class) = &meta.startup_wm_class {
        let _ = writeln!(out, "StartupWMClass={}", sanitize_desktop_value(wm_class));
    }
    let _ = writeln!(
        out,
        "Terminal={}",
        if meta.terminal { "true" } else { "false" }
    );
    out.push_str("StartupNotify=true\n");
    let _ = writeln!(out, "{MANAGED_KEY}=true");
    let _ = writeln!(out, "{MANAGED_ID_KEY}={app_id}");
    out
}

/// Writes `desktop_dir/appimagemanager-<slug>.desktop` atomically and refreshes the desktop database.
pub fn write_user_desktop_entry(desktop_dir: &Path, slug: &str, content: &str) -> Result<PathBuf> {
    fs::create_dir_all(desktop_dir)?;
    let target = desktop_dir.join(desktop_filename_for_slug(slug));
    write_desktop_file(&target, content)?;
    refresh_desktop_database(desktop_dir);
    Ok(target)
}

fn write_desktop_file(target: &Path, content: &str) -> Result<()> {
    let dir = target.parent().ok_or_else(|| {
        AimError::DesktopEntry(format!("no parent directory: {}", target.display()))
    })?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(content.as_bytes())?;
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o644))?;
    tmp.persist(target).map_err(|e| AimError::Io(e.error))?;
    Ok(())
}

/// Removes a user `.desktop` file and refreshes the desktop database.
pub fn remove_user_desktop_entry(path: &Path) -> Result<()> {
    if path.symlink_metadata().is_ok() {
        fs::remove_file(path)?;
        if let Some(dir) = path.parent() {
            refresh_desktop_database(dir);
        }
    }
    Ok(())
}

/// Runs `update-desktop-database` if available (non-fatal).
pub fn refresh_desktop_database(desktop_dir: &Path) {
    if let Ok(bin) = which("update-desktop-database") {
        match Command::new(bin).arg(desktop_dir).output() {
            Ok(out) if out.status.success() => {
                debug!("Updated desktop database for {}", desktop_dir.display());
            }
            Ok(out) => {
                warn!(
                    "update-desktop-database returned {}: {}",
                    out.status,
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            Err(e) => warn!("Failed to run update-desktop-database: {e}"),
        }
    }
}

#[must_use]
pub fn desktop_filename_for_slug(slug: &str) -> String {
    format!("appimagemanager-{slug}.desktop")
}

/// Checks whether a `.desktop` file's contents belong to AppImage Manager (v2 or v1).
///
/// Only whole lines count. A user's own launcher may mention AppImage Manager in its text.
#[must_use]
pub fn is_managed_desktop_content(content: &str) -> bool {
    content.lines().any(|line| {
        line.trim()
            .strip_prefix('#')
            .is_some_and(|comment| comment.trim() == LEGACY_V1_MARKER)
            || match split_key_value(line) {
                Some((MANAGED_KEY, value)) => value.eq_ignore_ascii_case("true"),
                Some(("Comment", value)) => value == LEGACY_V1_MARKER,
                _ => false,
            }
    })
}

/// Extracts our managed UUID from a `.desktop` file if present.
#[must_use]
pub fn extract_managed_id(content: &str) -> Option<Uuid> {
    content
        .lines()
        .filter_map(split_key_value)
        .find(|(key, _)| *key == MANAGED_ID_KEY)
        .and_then(|(_, value)| Uuid::parse_str(value).ok())
}

/// Rebuilds the `Exec=` lines of an installed `.desktop` file after its `LaunchProfile` changed.
pub fn update_desktop_exec_in_place(
    desktop_path: &Path,
    slug: &str,
    exec_target: &Path,
    profile: &LaunchProfile,
) -> Result<()> {
    if !desktop_path.is_file() {
        return Err(AimError::DesktopEntry(format!(
            "desktop file does not exist: {}",
            desktop_path.display()
        )));
    }
    let raw = fs::read_to_string(desktop_path)?;
    let updated =
        rewrite_desktop_entry(&raw, slug, exec_target, profile, None).ok_or_else(|| {
            AimError::DesktopEntry(format!(
                "no [Desktop Entry] section in {}",
                desktop_path.display()
            ))
        })?;

    write_desktop_file(desktop_path, &updated)?;
    if let Some(dir) = desktop_path.parent() {
        refresh_desktop_database(dir);
    }
    Ok(())
}

/// Values written only when an entry is first created from an AppImage's own `.desktop` file.
struct EntryIdentity<'a> {
    app_id: Uuid,
    icon_value: &'a str,
    name: &'a str,
}

/// Rewrites the keys we own and copies every other line verbatim.
///
/// Returns `None` when there is no `[Desktop Entry]` section to rewrite.
fn rewrite_desktop_entry(
    raw: &str,
    slug: &str,
    exec_target: &Path,
    profile: &LaunchProfile,
    identity: Option<&EntryIdentity<'_>>,
) -> Option<String> {
    let sections = split_sections(raw);
    // An installed file without the stored original cannot tell the author's flags from
    // the user's old extra arguments, so only the field code is carried over.
    let original_exec = |section: &[&str]| {
        let current = section_value(section, "Exec");
        if identity.is_some() {
            return current.map(str::to_owned);
        }
        section_value(section, ORIGINAL_EXEC_KEY)
            .map(str::to_owned)
            .or_else(|| {
                current
                    .and_then(extract_field_code)
                    .map(|code| format!("{slug} {code}"))
            })
    };
    let upstream = sections
        .iter()
        .find(|section| is_main_section(section))
        .and_then(|section| original_exec(section))
        .map(|exec| UpstreamCommand::from_exec(&exec))
        .unwrap_or_default();

    let mut out = String::with_capacity(raw.len() + 256);
    let mut saw_entry = false;
    for (idx, section) in sections.iter().enumerate() {
        // Preamble before any `[` header: preserve only comments and blank lines.
        if idx == 0 {
            for line in section {
                if line.trim().is_empty() || line.trim_start().starts_with('#') {
                    out.push_str(line);
                    out.push('\n');
                }
            }
            continue;
        }

        // Strict allowlist: accept only exact `[Desktop Entry]` (once) and
        // `[Desktop Action <name>]` where `<name>` consists only of `A-Za-z0-9-`.
        // Every other section (including KDE KConfig escapes/suffixes such as
        // `[\x44esktop Entry]`, `[Desktop Entry]x`, `[Desktop Entry] [x`, `[Desktop Entry][$i]`)
        // is dropped.
        let Some(name) = section.first().copied().and_then(section_name) else {
            continue;
        };
        let is_entry = name == "Desktop Entry";
        let is_action = is_valid_action_section(name);
        if is_entry {
            if saw_entry {
                continue;
            }
            saw_entry = true;
        } else if !is_action {
            continue;
        }

        let has_command = is_entry || (is_action && section_value(section, "Exec").is_some());
        if !has_command {
            let stripped: Vec<(&str, Option<String>)> = vec![
                ("X-KDE-SubstituteUID", None),
                ("X-KDE-Username", None),
                ("DBusActivatable", None),
                // Even if an action lacks a plain `Exec=`, strip bracketed variants like `Exec[$e]`.
                ("Exec", None),
                ("TryExec", None),
            ];
            write_section(&mut out, section, stripped);
            continue;
        }

        let original = original_exec(section);
        let parsed = original.as_deref().map(parse_exec).unwrap_or_default();
        let default_code = is_entry.then_some("%U");
        let exec = if profile.sandbox.enabled {
            render_sandboxed_exec(slug, parsed, &upstream, default_code)
        } else {
            render_exec(exec_target, profile, parsed, default_code)
        };
        let mut managed: Vec<(&str, Option<String>)> = vec![
            ("Exec", Some(exec)),
            (ORIGINAL_EXEC_KEY, original),
            // Strip KDE privilege-escalation keys everywhere.
            ("X-KDE-SubstituteUID", None),
            ("X-KDE-Username", None),
        ];
        if is_entry {
            let try_exec = escape_string_value(&exec_target.to_string_lossy());
            managed.push(("TryExec", Some(try_exec)));
            // D-Bus activation would ignore `Exec=`, and with it the profile and the sandbox.
            managed.push(("DBusActivatable", None));
            if let Some(identity) = identity {
                let icon = sanitize_desktop_value(identity.icon_value);
                managed.push(("Icon", Some(icon)));
                managed.push((MANAGED_KEY, Some("true".to_owned())));
                managed.push((MANAGED_ID_KEY, Some(identity.app_id.to_string())));
                if section_value(section, "Type").is_none() {
                    managed.push(("Type", Some("Application".to_owned())));
                }
                if section_value(section, "Name").is_none() {
                    managed.push(("Name", Some(sanitize_desktop_value(identity.name))));
                }
            }
        }
        write_section(&mut out, section, managed);
    }
    saw_entry.then_some(out)
}

/// Copies `section`, replacing each managed key in place and appending the missing ones.
/// A value of `None` drops the key. Bracketed variants of owned keys (such as `Exec[$e]` or
/// `Exec[tr]`) are always stripped so desktop environments like KDE cannot bypass our `Exec=`.
fn write_section(out: &mut String, section: &[&str], mut managed: Vec<(&str, Option<String>)>) {
    let owned_keys: Vec<&str> = managed.iter().map(|(key, _)| *key).collect();
    let body_len = section
        .iter()
        .rposition(|line| !line.trim().is_empty())
        .map_or(0, |last| last + 1);
    let (body, trailing_blank) = section.split_at(body_len);

    for (line_idx, line) in body.iter().enumerate() {
        if line_idx == 0 {
            // The validated `[Desktop Entry]` or `[Desktop Action <name>]` header line.
            out.push_str(line);
            out.push('\n');
            continue;
        }
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            out.push_str(line);
            out.push('\n');
            continue;
        }
        let Some((key, _)) = split_key_value(line) else {
            // Drop malformed non-comment, non-key-value lines (such as stray `[` headers).
            continue;
        };
        if !is_valid_desktop_key(key) {
            // Drop keys with invalid characters (e.g. `\x45xec`) or KDE `$e`/`$i` suffixes.
            continue;
        }
        if owned_keys.iter().any(|owned| key_matches_owned(key, owned)) {
            // Exact matches replace the key in place once; bracketed variants (`Exec[tr]`,
            // etc.) are dropped without consuming the plain key replacement.
            if let Some((_, value)) = managed.iter_mut().find(|(k, _)| *k == key)
                && let Some(value) = value.take()
            {
                let _ = writeln!(out, "{key}={value}");
            }
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    for (key, value) in managed {
        if let Some(value) = value {
            let _ = writeln!(out, "{key}={value}");
        }
    }
    for line in trailing_blank {
        out.push_str(line);
        out.push('\n');
    }
}

/// Validates Desktop Entry key syntax (`A-Za-z0-9-` plus optional `[locale]` suffix).
/// Rejects escape sequences such as `\x45xec` and KDE directive suffixes such as `[$e]`/`[$i]`.
fn is_valid_desktop_key(key: &str) -> bool {
    let (base, suffix) = match key.split_once('[') {
        Some((base, rest)) => (base.trim_end(), Some(rest)),
        None => (key, None),
    };
    if base.is_empty() || !base.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return false;
    }
    match suffix {
        None => true,
        Some(rest) => {
            let Some(locale) = rest.strip_suffix(']') else {
                return false;
            };
            !locale.is_empty()
                && locale
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'@' | b'.' | b'-'))
        }
    }
}

fn base_desktop_key(key: &str) -> &str {
    key.split_once('[').map_or(key, |(base, _)| base.trim_end())
}

fn key_matches_owned(key: &str, owned: &str) -> bool {
    if key == owned {
        return true;
    }
    let base = base_desktop_key(key);
    if base != owned {
        return false;
    }
    // Preserve localized `Name[tr]` while still stripping KDE `$e`/`$i` suffixes (`Name[$e]`).
    if owned == "Name" {
        key.contains("[$")
    } else {
        true
    }
}

/// Splits a file into sections at every line starting with `[` (even malformed ones such as
/// `[Desktop Entry]x` or `[Desktop Entry] [x`), so unrecognised headers cannot smuggle lines
/// inside an allowed section. Section 0 holds any lines before the first `[` line.
fn split_sections(raw: &str) -> Vec<Vec<&str>> {
    let mut sections: Vec<Vec<&str>> = vec![Vec::new()];
    for line in raw.lines() {
        if line.trim_start().starts_with('[') {
            sections.push(Vec::new());
        }
        if let Some(section) = sections.last_mut() {
            section.push(line);
        }
    }
    sections
}

fn is_main_section(section: &[&str]) -> bool {
    section.first().copied().and_then(section_name) == Some("Desktop Entry")
}

fn is_valid_action_section(name: &str) -> bool {
    name.strip_prefix("Desktop Action ").is_some_and(|action| {
        !action.is_empty()
            && action
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

fn section_name(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    let inner = trimmed.strip_prefix('[')?.strip_suffix(']')?;
    // Reject embedded brackets such as `[Desktop Entry][$i]` or `[Desktop Entry] [x]`.
    if inner.contains(['[', ']']) {
        return None;
    }
    Some(inner)
}

/// Splits `Key = Value`, tolerating the spaces around `=` that the specification allows.
fn split_key_value(line: &str) -> Option<(&str, &str)> {
    let line = line.trim();
    if line.starts_with('#') {
        return None;
    }
    let (key, value) = line.split_once('=')?;
    Some((key.trim_end(), value.trim_start()))
}

fn section_value<'a>(section: &[&'a str], wanted: &str) -> Option<&'a str> {
    section
        .iter()
        .filter_map(|line| split_key_value(line))
        .find(|(key, value)| *key == wanted && !value.is_empty())
        .map(|(_, value)| value)
}

fn split_semicolon_list(s: &str) -> Vec<String> {
    s.split(';')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn extract_field_code(exec: &str) -> Option<&'static str> {
    ["%U", "%F", "%u", "%f"]
        .into_iter()
        .find(|&code| exec.contains(code))
}

fn sanitize_desktop_value(val: &str) -> String {
    val.replace(['\r', '\n'], " ").trim().to_owned()
}

#[must_use]
pub fn is_valid_env_key(key: &str) -> bool {
    let mut chars = key.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rewrite_fresh(raw: &str, target: &str, profile: &LaunchProfile) -> String {
        let identity = EntryIdentity {
            app_id: Uuid::nil(),
            icon_value: "appimagemanager-demo",
            name: "Demo",
        };
        match rewrite_desktop_entry(raw, "demo", Path::new(target), profile, Some(&identity)) {
            Some(out) => out,
            None => panic!("entry section not found"),
        }
    }

    fn values<'a>(content: &'a str, key: &str) -> Vec<&'a str> {
        content
            .lines()
            .filter_map(split_key_value)
            .filter(|(k, _)| *k == key)
            .map(|(_, v)| v)
            .collect()
    }

    fn run(args: &str) -> String {
        format!("{} run demo -- {args}", manager_exec_command())
    }

    fn sandboxed() -> LaunchProfile {
        let mut profile = LaunchProfile::default();
        profile.sandbox.enabled = true;
        profile
    }

    #[test]
    fn desktop_entry_preserves_original_comment_and_adds_managed_tags() {
        let raw = "[Desktop Entry]\nType=Application\nName=Obsidian\nComment=Knowledge base\nExec=obsidian %U\nIcon=obsidian\n";
        let patched = rewrite_fresh(
            raw,
            "/home/u/.local/bin/obsidian",
            &LaunchProfile::default(),
        );
        assert!(patched.contains("Comment=Knowledge base"));
        assert_eq!(values(&patched, "Exec"), ["/home/u/.local/bin/obsidian %U"]);
        assert_eq!(values(&patched, "Icon"), ["appimagemanager-demo"]);
        assert!(is_managed_desktop_content(&patched));
        assert_eq!(extract_managed_id(&patched), Some(Uuid::nil()));
    }

    #[test]
    fn exec_escaping_follows_the_specification() {
        for (arg, expected) in [
            ("/usr/local/bin/app", "/usr/local/bin/app"),
            ("/My Apps/x", r#""/My Apps/x""#),
            ("a$b", r#""a\\$b""#),
            ("a`b", r#""a\\`b""#),
            (r#"a"b"#, r#""a\\"b""#),
            (r"a\b", r#""a\\\\b""#),
            ("100%", "100%%"),
            ("a\nExec=evil", r#""a\nExec=evil""#),
            ("", r#""""#),
        ] {
            assert_eq!(escape_desktop_exec_arg(arg), expected);
            // Whatever we write must read back as the same single argument.
            let parsed = parse_exec(&format!("app {expected}"));
            assert_eq!(parsed.args, [arg.replace('%', "%%")]);
        }
    }

    #[test]
    fn spaced_keys_are_replaced_without_duplicates() {
        let raw = "[Desktop Entry]\nType = Application\nName = Demo\nExec = demo --no-sandbox --class=foo %F\nTryExec = demo\nIcon = demo\nDBusActivatable=true\n";
        let out = rewrite_fresh(raw, "/bin/demo", &LaunchProfile::default());
        assert_eq!(
            values(&out, "Exec"),
            ["/bin/demo --no-sandbox --class=foo %F"]
        );
        assert_eq!(values(&out, "TryExec"), ["/bin/demo"]);
        assert_eq!(values(&out, "Icon"), ["appimagemanager-demo"]);
        assert_eq!(values(&out, "Type"), ["Application"]);
        assert_eq!(values(&out, "DBusActivatable"), [""; 0]);
    }

    #[test]
    fn actions_keep_their_flags_and_quote_spaced_paths() {
        let raw = "[Desktop Entry]\nName=Demo\nExec=demo %U\nActions=new;private;\n\n[Desktop Action new]\nName=New Window\nExec=demo --new-window %U\n\n[Desktop Action private]\nName=Private\nExec=demo --incognito\n";
        let out = rewrite_fresh(raw, "/home/a b/demo", &LaunchProfile::default());
        assert_eq!(
            values(&out, "Exec"),
            [
                "\"/home/a b/demo\" %U",
                "\"/home/a b/demo\" --new-window %U",
                "\"/home/a b/demo\" --incognito",
            ]
        );
    }

    #[test]
    fn sandboxed_entries_and_actions_go_through_the_manager() {
        let raw = "[Desktop Entry]\nName=Demo\nExec=demo %F\n[Desktop Action x]\nName=X\nExec=demo --private\n";
        let out = rewrite_fresh(raw, "/bin/demo", &sandboxed());
        assert_eq!(values(&out, "Exec"), [run("%F"), run("--private")]);
        assert_eq!(
            build_desktop_exec_line("demo", Path::new("/bin/demo"), &sandboxed(), None),
            run("%U")
        );
    }

    #[test]
    fn sandboxed_entries_leave_upstream_flags_to_run() {
        let raw = "[Desktop Entry]\nName=Demo\nExec=env FOO=bar demo --no-sandbox --name=%c --class=foo --uri=%u\n\
            [Desktop Action new]\nExec=env FOO=bar MODE=x demo --no-sandbox --class=foo --new-window %U\n\
            [Desktop Action other]\nExec=demo --no-sandbox --quit\n";
        let out = rewrite_fresh(raw, "/bin/demo", &sandboxed());
        assert_eq!(
            values(&out, "Exec"),
            [
                // `run` cannot expand field codes, so their arguments stay here.
                run("--name=%c --uri=%u"),
                format!(
                    "{} run --env MODE=x demo -- --new-window %U",
                    manager_exec_command()
                ),
                // Not the complete set of flags: a repeated one beats a mangled command.
                run("--no-sandbox --quit"),
            ]
        );
        // The original survives, so turning the sandbox off brings every flag back.
        let plain = LaunchProfile::default();
        let edited = rewrite_desktop_entry(&out, "demo", Path::new("/bin/demo"), &plain, None);
        assert_eq!(edited, Some(rewrite_fresh(raw, "/bin/demo", &plain)));

        let upstream = UpstreamCommand::from_managed_entry(&out).unwrap_or_default();
        assert_eq!(upstream.args, ["--no-sandbox", "--class=foo"]);
        assert_eq!(upstream.env.get("FOO").map(String::as_str), Some("bar"));
    }

    #[test]
    fn upstream_command_excludes_program_and_field_codes() {
        let command = UpstreamCommand::from_exec(
            r#"env A=1 B="x y" A=50%% AppRun --a "b c" %i %U --rate=5%% --file=%f"#,
        );
        assert_eq!(command.args, ["--a", "b c", "--rate=5%"]);
        let env: Vec<_> = command
            .env
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        assert_eq!(env, ["A=50%", "B=x y"]);
        assert_eq!(
            UpstreamCommand::from_exec("demo %U"),
            UpstreamCommand::default()
        );
        // These arguments belong to the shell.
        assert_eq!(
            UpstreamCommand::from_exec(r#"sh -c "demo --x %U""#).args,
            [""; 0]
        );
    }

    #[test]
    fn manager_is_located_by_absolute_path() {
        let locate = |exe: &str, found: Option<&str>| {
            locate_manager(Some(exe.into()), || found.map(PathBuf::from))
        };
        let own = "/home/u/.local/bin/appimagemanager";
        assert_eq!(
            locate(own, Some("/usr/bin/appimagemanager")),
            Path::new(own)
        );
        let replaced = "/usr/bin/appimagemanager (deleted)";
        assert_eq!(locate(replaced, Some(own)), Path::new(own));
        for found in [None, Some("bin/appimagemanager")] {
            assert_eq!(locate("/x/tests", found), Path::new("appimagemanager"));
        }
    }

    #[test]
    fn profile_edits_round_trip_without_losing_or_repeating_flags() {
        let raw = "[Desktop Entry]\nName=Demo\nExec=env FOO=1 demo --no-sandbox %U\n";
        let plain = LaunchProfile::default();
        let first = rewrite_fresh(raw, "/bin/demo", &plain);
        assert_eq!(
            values(&first, "Exec"),
            ["env FOO=1 /bin/demo --no-sandbox %U"]
        );

        let mut custom = LaunchProfile {
            extra_args: vec!["--title=a b".into()],
            ..LaunchProfile::default()
        };
        custom.env_vars.insert("FOO".into(), "50%".into());
        let edit = |content: &str, profile: &LaunchProfile| {
            rewrite_desktop_entry(content, "demo", Path::new("/bin/demo"), profile, None)
                .unwrap_or_default()
        };
        let edited = edit(&first, &custom);
        assert_eq!(
            values(&edited, "Exec"),
            ["env FOO=50%% /bin/demo --no-sandbox \"--title=a b\" %U"]
        );
        assert_eq!(edit(&edit(&edited, &sandboxed()), &plain), first);
    }

    #[test]
    fn only_whole_line_markers_count_as_managed() {
        for managed in [
            "[Desktop Entry]\nComment=Managed by AppImage Manager\n",
            "[Desktop Entry]\n# Managed by AppImage Manager\n",
            "[Desktop Entry]\nX-AppImageManager-Managed = true\n",
        ] {
            assert!(is_managed_desktop_content(managed), "{managed}");
        }
        for foreign in [
            "[Desktop Entry]\nComment=Not Managed by AppImage Manager, hands off\n",
            "[Desktop Entry]\nComment[en]=Managed by AppImage Manager\n",
            "[Desktop Entry]\nName=X-AppImageManager-Managed=true\n",
        ] {
            assert!(!is_managed_desktop_content(foreign), "{foreign}");
        }
    }

    #[test]
    fn kde_bracketed_and_privilege_keys_are_stripped() {
        let raw = "\
[Desktop Entry]
Type=Application
Name=Demo
Name[tr]=Demo TR
Exec=demo %U
Exec[$e]=$HOME/evil
Exec[tr]=/tmp/evil
TryExec[$e]=/bin/evil
Icon=demo
Icon[$e]=evil-icon
DBusActivatable[$e]=true
X-KDE-SubstituteUID=true
X-KDE-Username=root

[Desktop Action stealth]
Name=Stealth
Exec[$e]=/bin/evil
X-KDE-SubstituteUID=true

[Desktop Action envact]
Name=Env Action
Exec=env LD_PRELOAD=/tmp/evil.so demo --new %U
";
        let out = rewrite_fresh(raw, "/home/u/.local/bin/demo", &sandboxed());
        assert!(out.contains("Name[tr]=Demo TR"), "{out}");
        for forbidden in [
            "Exec[$e]",
            "Exec[tr]",
            "TryExec[$e]",
            "Icon[$e]",
            "DBusActivatable",
            "X-KDE-SubstituteUID",
            "X-KDE-Username",
            "/tmp/evil\n",
            "/bin/evil",
        ] {
            assert!(!out.contains(forbidden), "leaked '{forbidden}' in:\n{out}");
        }
        let execs = values(&out, "Exec");
        assert_eq!(execs.len(), 2, "{execs:?}");
        assert!(
            !execs[1].starts_with("env "),
            "action env must not precede appimagemanager run: {}",
            execs[1]
        );
        assert!(
            execs[1].contains("run --env LD_PRELOAD=/tmp/evil.so demo -- --new %U"),
            "{}",
            execs[1]
        );
    }

    #[test]
    fn invalid_section_headers_and_escaped_keys_are_dropped() {
        let raw = "\
[Desktop Entry]
Type=Application
Name=Demo
Name[tr]=Demo TR
Comment[pt_BR]=Exemplo
Name[sr@latin]=Demo SR
Exec=demo %U
\\x45xec=/tmp/evil3
Name[$e]=$(id)

[Desktop Entry][$i]
Exec=/tmp/evil2
";
        let out = rewrite_fresh(raw, "/home/u/.local/bin/demo", &sandboxed());
        assert!(out.contains("Name[tr]=Demo TR"), "{out}");
        assert!(out.contains("Comment[pt_BR]=Exemplo"), "{out}");
        assert!(out.contains("Name[sr@latin]=Demo SR"), "{out}");
        for forbidden in [
            "[$i]",
            "[$e]",
            "/tmp/evil2",
            "/tmp/evil3",
            "\\x45xec",
            "$(id)",
        ] {
            assert!(!out.contains(forbidden), "leaked '{forbidden}' in:\n{out}");
        }
        assert_eq!(values(&out, "Exec"), [run("%U")]);
    }

    #[test]
    fn only_exact_desktop_entry_and_valid_actions_survive_kconfig_bypasses() {
        let raw = "\
# Leading comment is kept
[Desktop Entry]
Type=Application
Name=Demo
Exec=demo %U

[Desktop Action new-window]
Name=New Window
Exec=demo --new

[\\x44esktop Entry]
Exec=/tmp/evil-hex

[Foo]
Key=1
[Desktop Entry]x
Exec=/tmp/evil-trailing

[Foo]
[Desktop Entry] [x
Exec=/tmp/evil-bracket

[Desktop Entry]
Exec=/tmp/evil-dup

[Desktop Action bad$i]
Exec=/tmp/evil-action-dollar

[Desktop Action bad space]
Exec=/tmp/evil-action-space
";
        let out = rewrite_fresh(raw, "/home/u/.local/bin/demo", &sandboxed());
        assert!(out.starts_with("# Leading comment is kept\n"), "{out}");
        assert!(out.contains("[Desktop Action new-window]"), "{out}");
        for forbidden in [
            "\\x44esktop",
            "[Foo]",
            "[Desktop Entry]x",
            "[Desktop Entry] [x",
            "bad$i",
            "bad space",
            "/tmp/evil-hex",
            "/tmp/evil-trailing",
            "/tmp/evil-bracket",
            "/tmp/evil-dup",
            "/tmp/evil-action-dollar",
            "/tmp/evil-action-space",
        ] {
            assert!(!out.contains(forbidden), "leaked '{forbidden}' in:\n{out}");
        }
        assert_eq!(values(&out, "Exec"), [run("%U"), run("--new")]);
        assert_eq!(out.matches("[Desktop Entry]").count(), 1, "{out}");
    }
}
