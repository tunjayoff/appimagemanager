use std::process::Command;
use tempfile::TempDir;

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_appimagemanager")
}

#[test]
fn cli_diagnostics_list_and_scan_work_in_isolated_xdg() {
    let tmp = match TempDir::new() {
        Ok(t) => t,
        Err(e) => panic!("tempdir failed: {e}"),
    };
    let home = tmp.path().join("home");
    let config = home.join(".config");
    let data = home.join(".local/share");
    let cache = home.join(".cache");

    // 1. diagnostics --json
    let diag_out = Command::new(bin_path())
        .args(["diagnostics", "--json"])
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &config)
        .env("XDG_DATA_HOME", &data)
        .env("XDG_CACHE_HOME", &cache)
        .output();
    let diag_out = match diag_out {
        Ok(o) => o,
        Err(e) => panic!("failed to run diagnostics: {e}"),
    };
    assert!(
        diag_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&diag_out.stderr)
    );
    let diag_json: serde_json::Value = match serde_json::from_slice(&diag_out.stdout) {
        Ok(v) => v,
        Err(e) => panic!("invalid JSON from diagnostics: {e}"),
    };
    assert!(diag_json.get("os_pretty_name").is_some());
    assert!(diag_json.get("has_pkexec").is_some());

    // 2. list --json (empty DB)
    let list_out = Command::new(bin_path())
        .args(["list", "--json"])
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &config)
        .env("XDG_DATA_HOME", &data)
        .env("XDG_CACHE_HOME", &cache)
        .output();
    let list_out = match list_out {
        Ok(o) => o,
        Err(e) => panic!("failed to run list: {e}"),
    };
    assert!(list_out.status.success());
    let list_json: serde_json::Value = match serde_json::from_slice(&list_out.stdout) {
        Ok(v) => v,
        Err(e) => panic!("invalid JSON from list: {e}"),
    };
    assert_eq!(list_json.as_array().map(Vec::len), Some(0));

    // 3. scan --json
    let scan_out = Command::new(bin_path())
        .args(["scan", "--json"])
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &config)
        .env("XDG_DATA_HOME", &data)
        .env("XDG_CACHE_HOME", &cache)
        .output();
    let scan_out = match scan_out {
        Ok(o) => o,
        Err(e) => panic!("failed to run scan: {e}"),
    };
    assert!(scan_out.status.success());
}

#[test]
fn privileged_exec_rejects_out_of_scope_manifest() {
    let tmp = match TempDir::new() {
        Ok(t) => t,
        Err(e) => panic!("tempdir failed: {e}"),
    };
    let evil_manifest = tmp.path().join("evil.json");
    let payload = serde_json::json!({
        "op": "remove_orphan_files",
        "paths": ["/etc/passwd"]
    });
    assert!(std::fs::write(&evil_manifest, payload.to_string()).is_ok());

    let out = Command::new(bin_path())
        .args(["__privileged-exec", "--manifest"])
        .arg(&evil_manifest)
        .output();
    let out = match out {
        Ok(o) => o,
        Err(e) => panic!("failed to invoke binary: {e}"),
    };
    assert!(!out.status.success(), "validator MUST reject /etc/passwd");
}

/// A CLI invocation with its own home and no way to reach the developer's display server.
struct Sandbox {
    tmp: TempDir,
}

impl Sandbox {
    fn new() -> Self {
        match TempDir::new() {
            Ok(tmp) => Self { tmp },
            Err(e) => panic!("tempdir failed: {e}"),
        }
    }

    fn command(&self) -> Command {
        let home = self.tmp.path().join("home");
        let mut cmd = Command::new(bin_path());
        cmd.current_dir(self.tmp.path())
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &home)
            // GTK falls back to `$XDG_RUNTIME_DIR/wayland-0` even without WAYLAND_DISPLAY.
            .env("XDG_RUNTIME_DIR", self.tmp.path().join("no-runtime-dir"));
        cmd
    }

    fn run(&self, args: &[&str]) -> std::process::Output {
        match self.command().args(args).output() {
            Ok(out) => out,
            Err(e) => panic!("failed to run {args:?}: {e}"),
        }
    }
}

#[test]
fn m1_unknown_command_or_missing_file_exits_with_code_2() {
    let sandbox = Sandbox::new();
    assert!(std::fs::write(sandbox.tmp.path().join("real.AppImage"), "x").is_ok());
    for args in [
        &["bogus"][..],
        &["missing.AppImage"],
        &["real.AppImage", "missing.AppImage"],
        &["."],
    ] {
        let out = sandbox.run(args);
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        assert_eq!(out.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(
            stderr.starts_with("Unknown command or file not found: '"),
            "{stderr}"
        );
    }
    assert!(!sandbox.tmp.path().join("home").exists());
}

#[test]
fn m18_batch_install_reports_every_file_once() {
    let sandbox = Sandbox::new();
    for name in ["a.AppImage", "b.AppImage"] {
        assert!(std::fs::write(sandbox.tmp.path().join(name), "not an AppImage").is_ok());
    }
    let out = sandbox.run(&["install", "a.AppImage", "b.AppImage", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    let report: serde_json::Value = match serde_json::from_slice(&out.stdout) {
        Ok(v) => v,
        Err(e) => panic!("invalid JSON: {e}"),
    };
    let sources: Vec<_> = report
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| (&entry["status"], &entry["source_file"]))
        .collect();
    assert_eq!(sources.len(), 2);
    assert!(sources.iter().all(|(status, _)| *status == "failed"));
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(stderr.matches("a.AppImage").count(), 2, "{stderr}");
}

#[test]
fn errors_are_printed_once_and_a_closed_pipe_is_harmless() {
    let sandbox = Sandbox::new();
    let out = sandbox.run(&["run", "ghost"]);
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(stderr.matches("ghost").count(), 1, "{stderr}");

    let (reader, writer) = match std::io::pipe() {
        Ok(ends) => ends,
        Err(e) => panic!("pipe failed: {e}"),
    };
    drop(reader);
    let status = sandbox
        .command()
        .args(["list", "--json"])
        .stdout(writer)
        .status();
    assert!(status.is_ok_and(|s| s.success()));
}

#[test]
fn h9_helper_only_accepts_a_manifest() {
    let helper = env!("CARGO_BIN_EXE_appimagemanager-helper");
    for args in [
        &[][..],
        &["install", "x"],
        &["--manifest"],
        &["run", "a", "b"],
    ] {
        let status = Command::new(helper).args(args).status();
        assert_eq!(status.ok().and_then(|s| s.code()), Some(2), "{args:?}");
    }

    let sandbox = Sandbox::new();
    let manifest = sandbox.tmp.path().join("evil.json");
    let payload = serde_json::json!({ "op": "remove_orphan_files", "paths": ["/etc/passwd"] });
    assert!(std::fs::write(&manifest, payload.to_string()).is_ok());
    let out = Command::new(helper)
        .arg("--manifest")
        .arg(&manifest)
        .output();
    assert!(out.is_ok_and(|o| {
        o.status.code() == Some(1)
            && String::from_utf8_lossy(&o.stderr).contains("outside allowlist")
    }));
}

fn json(out: &std::process::Output) -> serde_json::Value {
    match serde_json::from_slice(&out.stdout) {
        Ok(value) => value,
        Err(e) => panic!(
            "invalid JSON: {e}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    }
}

#[test]
fn scan_clean_json_prints_only_a_report() {
    let sandbox = Sandbox::new();
    let data = sandbox.tmp.path().join("home/.local/share");
    let marked = data.join("appimage-manager/apps/ours");
    let private = data.join("appimage-manager/sandboxes/gone");
    for dir in [&marked, &private] {
        assert!(std::fs::create_dir_all(dir).is_ok());
    }
    assert!(std::fs::write(marked.join(".aim_managed"), "").is_ok());

    // The machine running this test may have system-wide leftovers of its own.
    let own = |report: &serde_json::Value| {
        let root = sandbox.tmp.path().to_string_lossy().into_owned();
        report["found"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|item| item["path"].as_str().is_some_and(|p| p.starts_with(&root)))
            .count()
    };
    let total = |report: &serde_json::Value| report["found"].as_array().map(Vec::len);
    let skipped = |report: &serde_json::Value| {
        report["skipped_count"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
    };

    // With an empty database, `scan --clean` refuses to auto-delete unless `--yes` is passed.
    let refused = sandbox.run(&["scan", "--clean", "--json"]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(marked.exists(), "empty DB guard must protect marked dirs");

    let out = sandbox.run(&["scan", "--clean", "--yes", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let report = json(&out);
    assert_eq!(own(&report), 2, "{report}");
    assert_eq!(report["removed_count"], 1);
    assert_eq!(report["failed_count"], 0);
    assert_eq!(report["skipped_in_use_count"], 0);
    assert_eq!(skipped(&report), total(&report).map(|n| n - 1));
    assert!(!marked.exists());
    assert!(private.exists(), "app data needs an explicit opt-in");

    let out = sandbox.run(&["scan", "--clean", "--include-unmarked", "--yes", "--json"]);
    assert_eq!(json(&out)["removed_count"], 1);
    assert!(!private.exists());

    let out = sandbox.run(&["scan", "--clean", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let report = json(&out);
    assert_eq!((own(&report), &report["removed_count"]), (0, &0.into()));
}

/// The smallest installable file: a Type 1 AppImage is never opened beyond its ELF header.
fn write_type1_appimage(path: &std::path::Path) {
    let mut elf = [0u8; 64];
    elf[..4].copy_from_slice(b"\x7fELF");
    elf[4..7].copy_from_slice(&[2, 1, 1]);
    elf[8..11].copy_from_slice(b"AI\x01");
    elf[40..48].copy_from_slice(&64u64.to_le_bytes());
    assert!(std::fs::write(path, elf).is_ok());
}

#[test]
fn n4_parallel_processes_install_the_same_app_once() {
    let sandbox = Sandbox::new();
    write_type1_appimage(&sandbox.tmp.path().join("Demo.AppImage"));
    let children: Vec<_> = (0..10)
        .map(|_| {
            sandbox
                .command()
                .args(["install", "Demo.AppImage"])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
        })
        .collect();
    for child in children {
        let out = match child.and_then(std::process::Child::wait_with_output) {
            Ok(out) => out,
            Err(e) => panic!("failed to run install: {e}"),
        };
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.success(), "{stderr}");
    }
    let apps = json(&sandbox.run(&["list", "--json", "--check-health"]));
    assert_eq!(apps.as_array().map(Vec::len), Some(1), "{apps}");
    assert_eq!(apps[0]["health"]["status"], "ok", "{apps}");
}

#[test]
fn logs_have_no_color_codes_outside_a_terminal() {
    let sandbox = Sandbox::new();
    write_type1_appimage(&sandbox.tmp.path().join("Demo.AppImage"));
    let out = sandbox
        .command()
        .env("RUST_LOG", "info")
        .args(["install", "Demo.AppImage"])
        .output();
    let out = match out {
        Ok(out) => out,
        Err(e) => panic!("failed to run install: {e}"),
    };
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(stderr.contains("INFO"), "{stderr}");
    assert!(!stderr.contains('\u{1b}'), "{stderr:?}");
}

#[test]
fn l3_waiting_for_another_process_is_announced_once() {
    use std::io::{BufRead, BufReader};

    const NOTICE: &str = "Waiting for another AppImage Manager operation to finish…";
    let sandbox = Sandbox::new();
    write_type1_appimage(&sandbox.tmp.path().join("Demo.AppImage"));
    let data_dir = sandbox
        .tmp
        .path()
        .join("home/.local/share/appimage-manager");
    assert!(std::fs::create_dir_all(&data_dir).is_ok());
    let lock = match std::fs::File::create(data_dir.join(".aim.lock")) {
        Ok(file) => file,
        Err(e) => panic!("lock file: {e}"),
    };
    assert!(lock.lock().is_ok());

    let child = sandbox
        .command()
        .args(["install", "Demo.AppImage", "--json"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(e) => panic!("failed to run install: {e}"),
    };
    let (tx, lines) = std::sync::mpsc::channel();
    let stderr = child.stderr.take();
    std::thread::spawn(move || {
        for line in stderr.into_iter().flat_map(|s| BufReader::new(s).lines()) {
            let _ = tx.send(line.unwrap_or_default());
        }
    });
    let first = lines.recv_timeout(std::time::Duration::from_secs(30));
    assert_eq!(first.as_deref(), Ok(NOTICE));
    assert!(matches!(child.try_wait(), Ok(None)), "did not wait");

    assert!(lock.unlock().is_ok());
    let out = match child.wait_with_output() {
        Ok(out) => out,
        Err(e) => panic!("install did not finish: {e}"),
    };
    assert!(out.status.success());
    assert_eq!(json(&out)[0]["status"], "installed");
    assert_eq!(lines.iter().count(), 0, "announced more than once");

    // Nobody holds the lock any more.
    let out = sandbox.run(&["remove", "demo"]);
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");
}

#[test]
fn completions_are_generated_for_every_shell_without_touching_user_data() {
    let sandbox = Sandbox::new();
    for (shell, marker) in [
        ("bash", "complete -F _appimagemanager"),
        ("zsh", "#compdef appimagemanager"),
        ("fish", "complete -c appimagemanager"),
    ] {
        let out = sandbox.run(&["completions", shell]);
        assert_eq!(out.status.code(), Some(0), "{shell}");
        assert_eq!(String::from_utf8_lossy(&out.stderr), "", "{shell}");
        let script = String::from_utf8_lossy(&out.stdout).into_owned();
        for expected in [marker, "install", "diagnostics", "check-only"] {
            assert!(script.contains(expected), "{shell}: no {expected}");
        }
        assert!(!script.contains("privileged"), "{shell}: internal command");
        assert_valid_script(shell, &script);
    }
    assert!(!sandbox.tmp.path().join("home/.local").exists());
    assert_eq!(sandbox.run(&["completions", "tcsh"]).status.code(), Some(2));
}

/// Lets the shell itself parse the script, if it is installed.
fn assert_valid_script(shell: &str, script: &str) {
    use std::io::Write;
    let child = Command::new(shell)
        .arg("-n")
        .stdin(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn();
    let Ok(mut child) = child else { return };
    if let Some(mut stdin) = child.stdin.take() {
        assert!(stdin.write_all(script.as_bytes()).is_ok(), "{shell}");
    }
    let out = match child.wait_with_output() {
        Ok(out) => out,
        Err(e) => panic!("{shell}: {e}"),
    };
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{shell}: {stderr}");
}

#[test]
fn completions_survive_a_closed_pipe() {
    let sandbox = Sandbox::new();
    let (reader, writer) = match std::io::pipe() {
        Ok(pipe) => pipe,
        Err(e) => panic!("pipe: {e}"),
    };
    drop(reader);
    let out = sandbox
        .command()
        .args(["completions", "bash"])
        .stdout(writer)
        .stderr(std::process::Stdio::piped())
        .spawn()
        .and_then(std::process::Child::wait_with_output);
    let out = match out {
        Ok(out) => out,
        Err(e) => panic!("failed to run completions: {e}"),
    };
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");
}

#[test]
fn remove_purge_data_non_tty_only_purges_sandbox_unless_yes() {
    let sandbox = Sandbox::new();
    let appimage = sandbox.tmp.path().join("Demo.AppImage");
    write_type1_appimage(&appimage);

    assert!(sandbox.run(&["install", "Demo.AppImage"]).status.success());
    let home = sandbox.tmp.path().join("home");
    let sandbox_dir = home.join(".local/share/appimage-manager/sandboxes/demo");
    let xdg_cfg_dir = home.join(".config/demo");
    assert!(std::fs::create_dir_all(&sandbox_dir).is_ok());
    assert!(std::fs::write(sandbox_dir.join("state"), "1").is_ok());
    assert!(std::fs::create_dir_all(&xdg_cfg_dir).is_ok());
    assert!(std::fs::write(xdg_cfg_dir.join("prefs"), "keep").is_ok());

    // Non-interactive without --yes: purges only sandbox_home, keeps name-matched XDG config dir.
    let out = sandbox.run(&["remove", "demo", "--purge-data"]);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!sandbox_dir.exists());
    assert!(
        xdg_cfg_dir.exists(),
        "non-TTY remove --purge-data without --yes must not delete guessed XDG dirs"
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("--yes"));

    // Re-install and pass --yes: both sandbox_home and matched XDG config dir are purged.
    assert!(sandbox.run(&["install", "Demo.AppImage"]).status.success());
    assert!(std::fs::create_dir_all(&sandbox_dir).is_ok());
    let out = sandbox.run(&["remove", "demo", "--purge-data", "--yes"]);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!sandbox_dir.exists());
    assert!(!xdg_cfg_dir.exists());
}

#[test]
fn run_accepts_env_flags_before_passthrough_and_rejects_malformed_env() {
    let sandbox = Sandbox::new();
    let bad = sandbox.run(&["run", "--env", "NO_EQUALS", "ghost", "--", "--flag"]);
    assert_eq!(bad.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&bad.stderr).contains("expected KEY=VALUE"),
        "stderr: {}",
        String::from_utf8_lossy(&bad.stderr)
    );

    // Valid --env syntax reaches app lookup (not clap usage error 2).
    let missing = sandbox.run(&["run", "--env", "MODE=private", "ghost", "--", "--new"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("ghost"),
        "stderr: {}",
        String::from_utf8_lossy(&missing.stderr)
    );
}

#[test]
fn install_uses_default_mode_and_gates_default_sandbox_on_bwrap() {
    use std::os::unix::fs::PermissionsExt;

    let sandbox = Sandbox::new();
    let cfg_dir = sandbox.tmp.path().join("home/.config/appimage-manager");
    assert!(std::fs::create_dir_all(&cfg_dir).is_ok());
    assert!(
        std::fs::write(
            cfg_dir.join("settings.toml"),
            "default_install_mode = \"register_in_place\"\ndefault_sandbox = true\n"
        )
        .is_ok()
    );

    let first = sandbox.tmp.path().join("First.AppImage");
    write_type1_appimage(&first);

    // Without bwrap in PATH: default_install_mode is applied, but default_sandbox stays disabled.
    let empty_bin = sandbox.tmp.path().join("empty-bin");
    assert!(std::fs::create_dir_all(&empty_bin).is_ok());
    let out = sandbox
        .command()
        .env("PATH", &empty_bin)
        .args(["install", "First.AppImage", "--json"])
        .output();
    let out = match out {
        Ok(o) => o,
        Err(e) => panic!("install without bwrap: {e}"),
    };
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = json(&out);
    assert_eq!(report[0]["install_mode"]["type"], "register_in_place");
    assert_eq!(report[0]["launch_profile"]["sandbox"]["enabled"], false);

    // With bwrap available in PATH: default_sandbox is enabled on new installs.
    let fake_bin = sandbox.tmp.path().join("fake-bin");
    assert!(std::fs::create_dir_all(&fake_bin).is_ok());
    let fake_bwrap = fake_bin.join("bwrap");
    assert!(std::fs::write(&fake_bwrap, "#!/bin/sh\nexit 0\n").is_ok());
    assert!(std::fs::set_permissions(&fake_bwrap, std::fs::Permissions::from_mode(0o755)).is_ok());

    let second = sandbox.tmp.path().join("Second.AppImage");
    write_type1_appimage(&second);
    let out = sandbox
        .command()
        .env("PATH", &fake_bin)
        .args(["install", "Second.AppImage", "--json"])
        .output();
    let out = match out {
        Ok(o) => o,
        Err(e) => panic!("install with bwrap: {e}"),
    };
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = json(&out);
    assert_eq!(report[0]["install_mode"]["type"], "register_in_place");
    assert_eq!(report[0]["launch_profile"]["sandbox"]["enabled"], true);
}

#[test]
fn install_rejects_dir_unless_mode_is_custom() {
    let sandbox = Sandbox::new();
    write_type1_appimage(&sandbox.tmp.path().join("Demo.AppImage"));
    let custom_dir = sandbox.tmp.path().join("custom");
    assert!(std::fs::create_dir_all(&custom_dir).is_ok());
    let dir_str = custom_dir.to_string_lossy().into_owned();

    // --dir without --mode custom must fail explicitly instead of silently falling back.
    for args in [
        vec!["install", "Demo.AppImage", "--dir", &dir_str],
        vec![
            "install",
            "Demo.AppImage",
            "--mode",
            "library",
            "--dir",
            &dir_str,
        ],
    ] {
        let out = sandbox.run(&args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("--mode custom"), "stderr: {stderr}");
    }

    // --mode custom without --dir must also fail explicitly.
    let out = sandbox.run(&["install", "Demo.AppImage", "--mode", "custom"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--dir"));
}

#[test]
fn update_conflicts_app_with_all_and_reports_empty_library() {
    let sandbox = Sandbox::new();
    let conflict = sandbox.run(&["update", "demo", "--all"]);
    assert_eq!(
        conflict.status.code(),
        Some(2),
        "stderr: {}",
        String::from_utf8_lossy(&conflict.stderr)
    );

    let empty = sandbox.run(&["update"]);
    assert!(
        empty.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&empty.stderr)
    );
    let stdout = String::from_utf8_lossy(&empty.stdout);
    assert!(
        stdout.contains("No managed AppImages to update."),
        "stdout: {stdout}"
    );
}

#[test]
fn info_distinguishes_installed_apps_from_files_and_missing_paths() {
    let sandbox = Sandbox::new();
    write_type1_appimage(&sandbox.tmp.path().join("Demo.AppImage"));
    assert!(sandbox.run(&["install", "Demo.AppImage"]).status.success());

    // A random non-AppImage file named `demo` in CWD must NOT shadow installed app `demo`.
    assert!(std::fs::write(sandbox.tmp.path().join("demo"), "plain text").is_ok());
    let installed_info = sandbox.run(&["info", "demo"]);
    assert!(
        installed_info.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&installed_info.stderr)
    );
    let stdout = String::from_utf8_lossy(&installed_info.stdout);
    assert!(stdout.contains("ID:"), "stdout: {stdout}");
    assert!(stdout.contains("Slug:        demo"), "stdout: {stdout}");

    // Explicit path `./demo` inspects the file instead of the installed app.
    let explicit_file = sandbox.run(&["info", "./demo"]);
    assert_eq!(explicit_file.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&explicit_file.stderr).contains("invalid AppImage"),
        "stderr: {}",
        String::from_utf8_lossy(&explicit_file.stderr)
    );

    // Missing file paths report file-not-found rather than "application not found".
    for missing in ["./missing.AppImage", "missing.AppImage"] {
        let out = sandbox.run(&["info", missing]);
        assert_eq!(out.status.code(), Some(1), "{missing}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("file not found"),
            "{missing} stderr: {stderr}"
        );
        assert!(
            !stderr.contains("application not found"),
            "{missing} stderr: {stderr}"
        );
    }

    // Existing .AppImage file is inspected directly.
    let file_info = sandbox.run(&["info", "Demo.AppImage"]);
    assert!(file_info.status.success());
    assert!(String::from_utf8_lossy(&file_info.stdout).contains("Type1Iso9660"));
}

#[test]
fn human_cli_output_escapes_terminal_sequences_while_json_stays_intact() {
    let sandbox = Sandbox::new();
    let evil_name = "Evil\x1b]0;OWNED\x07App.AppImage";
    let evil_path = sandbox.tmp.path().join(evil_name);
    write_type1_appimage(&evil_path);

    let info_human = sandbox.run(&["info", evil_name]);
    assert!(
        info_human.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&info_human.stderr)
    );
    let stdout = String::from_utf8_lossy(&info_human.stdout);
    assert!(!stdout.contains('\x1b'), "raw ESC leaked: {stdout:?}");
    assert!(!stdout.contains('\x07'), "raw BEL leaked: {stdout:?}");
    assert!(stdout.contains("Evil") && stdout.contains("App"));

    let info_json = sandbox.run(&["info", evil_name, "--json"]);
    assert!(info_json.status.success());
    let parsed = json(&info_json);
    assert_eq!(parsed["name"], "Evil\x1b]0;OWNED\x07App");

    // Installing and listing in human-readable mode must also never leak raw ESC/BEL.
    let installed = sandbox.run(&["install", evil_name]);
    assert!(
        installed.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&installed.stderr)
    );
    let inst_out = String::from_utf8_lossy(&installed.stdout);
    assert!(!inst_out.contains('\x1b'), "raw ESC leaked: {inst_out:?}");
    assert!(!inst_out.contains('\x07'), "raw BEL leaked: {inst_out:?}");

    let list_out = sandbox.run(&["list"]);
    assert!(list_out.status.success());
    let list_text = String::from_utf8_lossy(&list_out.stdout);
    assert!(!list_text.contains('\x1b'), "raw ESC leaked: {list_text:?}");
    assert!(!list_text.contains('\x07'), "raw BEL leaked: {list_text:?}");
}

#[test]
fn diagnostics_text_reports_desktop_and_icon_cache_tools() {
    let sandbox = Sandbox::new();
    let out = sandbox.run(&["diagnostics"]);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("update-desktop-database="),
        "stdout: {stdout}"
    );
    assert!(
        stdout.contains("gtk-update-icon-cache="),
        "stdout: {stdout}"
    );
}

#[test]
fn install_falls_back_to_library_for_type1_when_default_mode_is_extract() {
    let sandbox = Sandbox::new();
    let cfg_dir = sandbox.tmp.path().join("home/.config/appimage-manager");
    assert!(std::fs::create_dir_all(&cfg_dir).is_ok());
    assert!(
        std::fs::write(
            cfg_dir.join("settings.toml"),
            "default_install_mode = \"extract_user\"\n"
        )
        .is_ok()
    );

    write_type1_appimage(&sandbox.tmp.path().join("Legacy.AppImage"));

    // Without explicit --mode, a Type 1 AppImage falls back to Library with a notice.
    let out = sandbox.run(&["install", "Legacy.AppImage", "--json"]);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = json(&out);
    assert_eq!(report[0]["install_mode"]["type"], "library");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("Type 1 AppImage"),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Explicit --mode extract still rejects Type 1 AppImages.
    let explicit = sandbox.run(&["install", "--mode", "extract", "Legacy.AppImage"]);
    assert_eq!(explicit.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&explicit.stderr).contains("unsupported AppImage format"),
        "stderr: {}",
        String::from_utf8_lossy(&explicit.stderr)
    );
}
