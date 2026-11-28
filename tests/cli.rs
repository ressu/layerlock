//! Runs the built binary against fake Moonraker servers and checks its exit code and output.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempConfigDir {
    root: PathBuf,
}

impl TempConfigDir {
    fn new(config_toml: &str) -> Self {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("layerlock-cli-test-{}-{n}", std::process::id()));
        let cfg_dir = root.join("layerlock");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(cfg_dir.join("config.toml"), config_toml).unwrap();
        Self { root }
    }

    fn config_path(&self) -> PathBuf {
        self.root.join("layerlock/config.toml")
    }
}

impl Drop for TempConfigDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.root).ok();
    }
}

fn run_in_xdg(args: &[&str], xdg_home: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_layerlock"))
        .args(args)
        .env_remove("MOONRAKER_URL")
        .env_remove("MOONRAKER_API_KEY")
        .env_remove("HOME")
        .env_remove("XDG_CONFIG_DIRS")
        .env("XDG_CONFIG_HOME", xdg_home)
        .output()
        .unwrap()
}

fn run(args: &[&str]) -> Output {
    let tmp = TempConfigDir::new("");
    run_in_xdg(args, &tmp.root)
}

fn run_with_config(args: &[&str], config_toml: &str) -> Output {
    let tmp = TempConfigDir::new(config_toml);
    run_in_xdg(args, &tmp.root)
}

fn code(args: &[&str]) -> i32 {
    run(args).status.code().unwrap()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn exit_codes() {
    let cases = [
        ("printing", 1),
        ("paused", 2),
        ("standby", 0),
        ("complete", 0),
        ("error", 255),
        ("some_new_state", 255),
    ];
    for (state, want) in cases {
        let url = common::moonraker(state);
        assert_eq!(code(&["--url", &url]), want, "{state}");
    }
}

#[test]
fn unreachable_fails() {
    assert_eq!(code(&["--url", &common::unreachable()]), 255);
}

#[test]
fn fail_open_allows_errors_and_unknown_states() {
    assert_eq!(code(&["--url", &common::unreachable(), "--fail-open"]), 0);
    for state in ["error", "some_new_state"] {
        let url = common::moonraker(state);
        assert_eq!(code(&["--url", &url, "--fail-open"]), 0, "{state}");
    }
}

#[test]
fn fail_open_still_blocks() {
    for (state, want) in [("printing", 1), ("paused", 2)] {
        let url = common::moonraker(state);
        assert_eq!(code(&["--url", &url, "--fail-open"]), want, "{state}");
    }
}

#[test]
fn error_always_on_stderr() {
    let out = run(&["--url", &common::unreachable()]);
    assert_eq!(out.status.code(), Some(255));
    assert!(
        stderr(&out).contains("layerlock: error: moonraker unreachable"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn fail_open_warning_always_on_stderr() {
    let out = run(&["--url", &common::unreachable(), "--fail-open"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(
        stderr(&out).contains("layerlock: warning:"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn printing_is_silent_without_verbose() {
    let out = run(&["--url", &common::moonraker("printing")]);
    assert_eq!(stderr(&out), "");
    assert!(out.stdout.is_empty());
}

#[test]
fn verbose_shows_state() {
    let url = common::moonraker("printing");
    for flag in ["--verbose", "-v"] {
        let out = run(&["--url", &url, flag]);
        assert_eq!(
            stderr(&out),
            "layerlock: printer state: printing — blocking\n",
            "{flag}"
        );
        assert!(out.stdout.is_empty());
    }
}

#[test]
fn url_from_environment() {
    let tmp = TempConfigDir::new("");
    let status = Command::new(env!("CARGO_BIN_EXE_layerlock"))
        .env("MOONRAKER_URL", common::moonraker("printing"))
        .env("XDG_CONFIG_HOME", &tmp.root)
        .env_remove("MOONRAKER_API_KEY")
        .env_remove("HOME")
        .env_remove("XDG_CONFIG_DIRS")
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(1));
}

#[test]
fn timeout_flag() {
    let start = std::time::Instant::now();
    assert_eq!(
        code(&["--url", &common::silent(), "--timeout", "200ms"]),
        255
    );
    assert!(start.elapsed() < std::time::Duration::from_secs(2));
}

#[test]
fn usage_error_fails() {
    let out = run(&["--no-such-flag"]);
    assert_eq!(out.status.code(), Some(255));
    assert!(
        stderr(&out).contains("unknown flag --no-such-flag"),
        "{}",
        stderr(&out)
    );
    assert!(stderr(&out).contains("Usage:"));
}

#[test]
fn help_and_version() {
    let out = run(&["--help"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("Usage: layerlock"));

    let out = run(&["--version"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!("layerlock {}\n", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn config_auto_discovered_with_api_key() {
    let url = common::moonraker_with_api_key("printing", "my-secret-token");
    let cfg = format!("url = \"{url}\"\napi_key = \"my-secret-token\"\n");
    let out = run_with_config(&[], &cfg);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stderr(&out), "");
}

#[test]
fn config_api_key_file_relative() {
    let url = common::moonraker_with_api_key("standby", "file-secret-42");
    let tmp = TempConfigDir::new(&format!("url = \"{url}\"\napi_key_file = \"api-key\"\n"));
    std::fs::write(tmp.root.join("layerlock/api-key"), "file-secret-42\n").unwrap();

    let out = run_in_xdg(&["--verbose"], &tmp.root);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        stderr(&out),
        "layerlock: printer state: standby — allowing\n"
    );
}

#[test]
fn unauthorized_without_key_gives_clear_guidance() {
    let url = common::moonraker_with_api_key("standby", "expected");
    let out = run(&["--url", &url]);
    assert_eq!(out.status.code(), Some(255));
    let err = stderr(&out);
    assert!(err.contains("HTTP 401"), "{err}");
    assert!(err.contains("no API key configured"), "{err}");
    assert!(err.contains("/etc/layerlock.toml"), "{err}");
}

#[test]
fn unauthorized_with_wrong_key_reports_source_without_leaking_key() {
    let secret = "super-secret-do-not-print";
    let url = common::moonraker_with_api_key("standby", "right-key");
    let tmp = TempConfigDir::new(&format!("url = \"{url}\"\napi_key = \"{secret}\"\n"));
    let out = run_in_xdg(&[], &tmp.root);
    assert_eq!(out.status.code(), Some(255));
    let err = stderr(&out);
    assert!(err.contains("HTTP 401"), "{err}");
    assert!(
        err.contains(&tmp.config_path().display().to_string()),
        "{err}"
    );
    assert!(err.contains("was rejected"), "{err}");
    assert!(!err.contains(secret), "secret leaked in stderr: {err}");
}

#[test]
fn unauthorized_with_fail_open_allows_and_warns() {
    let url = common::moonraker_with_api_key("standby", "expected");
    let out = run(&["--url", &url, "--fail-open"]);
    assert_eq!(out.status.code(), Some(0));
    let err = stderr(&out);
    assert!(err.contains("layerlock: warning:"), "{err}");
    assert!(err.contains("HTTP 401"), "{err}");
}

#[test]
fn invalid_config_fails_closed_even_with_fail_open_but_help_still_works() {
    let tmp = TempConfigDir::new("bad_key = \"oops\"\n");

    let out = run_in_xdg(&["--fail-open"], &tmp.root);
    assert_eq!(out.status.code(), Some(255));
    let err = stderr(&out);
    assert!(err.contains(":1:"), "{err}");
    assert!(err.contains("unknown key"), "{err}");

    let help = run_in_xdg(&["--help"], &tmp.root);
    assert_eq!(help.status.code(), Some(0));

    let ver = run_in_xdg(&["--version"], &tmp.root);
    assert_eq!(ver.status.code(), Some(0));
}

#[test]
fn multi_instance_aggregation_and_instance_flag() {
    let idle1 = common::moonraker_with_api_key("standby", "k1");
    let idle2 = common::moonraker_with_api_key("complete", "k2");
    let printing = common::moonraker("printing");
    let paused = common::moonraker("paused");
    let down = common::unreachable();

    // All idle -> 0
    let cfg_idle = format!(
        "[printers.v2]\nurl = \"{idle1}\"\napi_key = \"k1\"\n\
         [printers.mini]\nurl = \"{idle2}\"\napi_key = \"k2\"\n"
    );
    let out = run_with_config(&["--verbose"], &cfg_idle);
    assert_eq!(out.status.code(), Some(0));
    let err = stderr(&out);
    assert!(
        err.contains("[v2] printer state: standby — allowing"),
        "{err}"
    );
    assert!(
        err.contains("[mini] printer state: complete — allowing"),
        "{err}"
    );

    // Printing + paused -> 1 (printing wins over paused)
    let cfg_pp = format!(
        "[printers.a]\nurl = \"{paused}\"\n\
         [printers.b]\nurl = \"{printing}\"\n"
    );
    assert_eq!(run_with_config(&[], &cfg_pp).status.code(), Some(1));

    // Paused only -> 2
    let cfg_paused = format!(
        "[printers.a]\nurl = \"{idle1}\"\napi_key = \"k1\"\n\
         [printers.b]\nurl = \"{paused}\"\n"
    );
    assert_eq!(run_with_config(&[], &cfg_paused).status.code(), Some(2));

    // Printing + unreachable -> 1 (printing wins, error still logged)
    let cfg_pu = format!(
        "[printers.a]\nurl = \"{down}\"\n\
         [printers.b]\nurl = \"{printing}\"\n"
    );
    let out = run_with_config(&[], &cfg_pu);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("[a] moonraker unreachable"),
        "{}",
        stderr(&out)
    );

    // Paused + unreachable -> 2 (paused wins over error, error still logged)
    let cfg_pause_err = format!(
        "[printers.a]\nurl = \"{down}\"\n\
         [printers.b]\nurl = \"{paused}\"\n"
    );
    let out = run_with_config(&[], &cfg_pause_err);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        stderr(&out).contains("[a] moonraker unreachable"),
        "{}",
        stderr(&out)
    );

    // Idle + unreachable -> 255, or 0 with --fail-open
    let cfg_iu = format!(
        "[printers.a]\nurl = \"{idle1}\"\napi_key = \"k1\"\n\
         [printers.b]\nurl = \"{down}\"\n"
    );
    assert_eq!(run_with_config(&[], &cfg_iu).status.code(), Some(255));
    assert_eq!(
        run_with_config(&["--fail-open"], &cfg_iu).status.code(),
        Some(0)
    );

    // --instance targets a single idle printer while another is printing
    let cfg_mix = format!(
        "[printers.v2]\nurl = \"{idle1}\"\napi_key = \"k1\"\n\
         [printers.mini]\nurl = \"{printing}\"\n"
    );
    let out = run_with_config(&["--instance", "v2", "--verbose"], &cfg_mix);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        stderr(&out),
        "layerlock: [v2] printer state: standby — allowing\n"
    );

    // --instance + --url overrides URL while keeping the instance's API key
    let idle1_other = common::moonraker_with_api_key("standby", "k1");
    let out = run_with_config(&["--instance", "v2", "--url", &idle1_other], &cfg_mix);
    assert_eq!(out.status.code(), Some(0));

    // --instance + --api-key overrides key while keeping the instance's URL
    let cfg_key_override = format!(
        "[printers.v2]\nurl = \"{idle1}\"\napi_key = \"wrong\"\n\
         [printers.mini]\nurl = \"{printing}\"\n"
    );
    let out = run_with_config(&["--instance", "v2", "--api-key", "k1"], &cfg_key_override);
    assert_eq!(out.status.code(), Some(0));

    // Ambient MOONRAKER_URL / MOONRAKER_API_KEY do not apply across multi-instance runs
    let tmp_mix = TempConfigDir::new(&cfg_idle);
    let out = Command::new(env!("CARGO_BIN_EXE_layerlock"))
        .env("MOONRAKER_URL", &printing)
        .env("MOONRAKER_API_KEY", "wrong-ambient-key")
        .env("XDG_CONFIG_HOME", &tmp_mix.root)
        .env_remove("HOME")
        .env_remove("XDG_CONFIG_DIRS")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));

    // --url or --api-key without --instance on multi-instance config -> 255
    let out = run_with_config(&["--url", &idle1], &cfg_mix);
    assert_eq!(out.status.code(), Some(255));
    assert!(
        stderr(&out).contains("--url requires --instance"),
        "{}",
        stderr(&out)
    );
    let out = run_with_config(&["--api-key", "k1"], &cfg_mix);
    assert_eq!(out.status.code(), Some(255));
    assert!(
        stderr(&out).contains("--api-key requires --instance"),
        "{}",
        stderr(&out)
    );

    // Hybrid top-level default + named printer: --instance default works and omits [default] prefix
    let cfg_hybrid = format!(
        "url = \"{idle1}\"\napi_key = \"k1\"\n\
         [printers.mini]\nurl = \"{printing}\"\n"
    );
    let out = run_with_config(&["--instance", "default", "--verbose"], &cfg_hybrid);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        stderr(&out),
        "layerlock: printer state: standby — allowing\n"
    );

    // Unknown --instance -> 255
    let out = run_with_config(&["--instance", "nope"], &cfg_mix);
    assert_eq!(out.status.code(), Some(255));
    assert!(
        stderr(&out).contains("unknown instance \"nope\""),
        "{}",
        stderr(&out)
    );
}

#[test]
fn api_key_flag_and_env() {
    let url = common::moonraker_with_api_key("printing", "flag-or-env-secret");
    let wrong_url = common::moonraker_with_api_key("standby", "other");
    let empty_cfg = TempConfigDir::new("");

    // --api-key works without config
    let out = run_in_xdg(
        &["--url", &url, "--api-key", "flag-or-env-secret"],
        &empty_cfg.root,
    );
    assert_eq!(out.status.code(), Some(1));

    // MOONRAKER_API_KEY works without config
    let out = Command::new(env!("CARGO_BIN_EXE_layerlock"))
        .args(["--url", &url])
        .env("MOONRAKER_API_KEY", "flag-or-env-secret")
        .env("XDG_CONFIG_HOME", &empty_cfg.root)
        .env_remove("MOONRAKER_URL")
        .env_remove("HOME")
        .env_remove("XDG_CONFIG_DIRS")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));

    // Config beats env vars, and CLI flags beat config (flag > config > env)
    let cfg = TempConfigDir::new(&format!(
        "url = \"{url}\"\napi_key = \"flag-or-env-secret\"\n"
    ));
    let out = Command::new(env!("CARGO_BIN_EXE_layerlock"))
        .env("MOONRAKER_URL", &wrong_url)
        .env("MOONRAKER_API_KEY", "wrong-env-key")
        .env("XDG_CONFIG_HOME", &cfg.root)
        .env_remove("HOME")
        .env_remove("XDG_CONFIG_DIRS")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));

    let cfg_wrong =
        TempConfigDir::new(&format!("url = \"{wrong_url}\"\napi_key = \"wrong-cfg\"\n"));
    let out = Command::new(env!("CARGO_BIN_EXE_layerlock"))
        .args(["--url", &url, "--api-key", "flag-or-env-secret"])
        .env("MOONRAKER_URL", &wrong_url)
        .env("MOONRAKER_API_KEY", "wrong-env-key")
        .env("XDG_CONFIG_HOME", &cfg_wrong.root)
        .env_remove("HOME")
        .env_remove("XDG_CONFIG_DIRS")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn unauthorized_with_flag_or_env_key_reports_source_without_leaking() {
    let secret = "top-secret-flag-or-env-value";
    let url = common::moonraker_with_api_key("standby", "expected");
    let empty_cfg = TempConfigDir::new("");

    let out = run_in_xdg(&["--url", &url, "--api-key", secret], &empty_cfg.root);
    assert_eq!(out.status.code(), Some(255));
    let err = stderr(&out);
    assert!(err.contains("API key from --api-key was rejected"), "{err}");
    assert!(!err.contains(secret), "secret leaked in stderr: {err}");

    let out = Command::new(env!("CARGO_BIN_EXE_layerlock"))
        .args(["--url", &url])
        .env("MOONRAKER_API_KEY", secret)
        .env("XDG_CONFIG_HOME", &empty_cfg.root)
        .env_remove("MOONRAKER_URL")
        .env_remove("HOME")
        .env_remove("XDG_CONFIG_DIRS")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(255));
    let err = stderr(&out);
    assert!(
        err.contains("API key from $MOONRAKER_API_KEY was rejected"),
        "{err}"
    );
    assert!(!err.contains(secret), "secret leaked in stderr: {err}");
}

#[test]
fn config_fail_open_timeout_and_override() {
    let down = common::unreachable();
    let cfg = format!("url = \"{down}\"\nfail_open = true\n");
    assert_eq!(run_with_config(&[], &cfg).status.code(), Some(0));
    assert_eq!(
        run_with_config(&["--fail-open=false"], &cfg).status.code(),
        Some(255)
    );

    let silent = common::silent();
    let start = std::time::Instant::now();
    let cfg_timeout = format!("url = \"{silent}\"\ntimeout = \"200ms\"\n");
    assert_eq!(run_with_config(&[], &cfg_timeout).status.code(), Some(255));
    assert!(start.elapsed() < std::time::Duration::from_secs(2));
}

#[test]
fn api_key_file_error_reports_key_file_path_and_403_fails_closed() {
    let url = common::moonraker_with_api_key("standby", "expected");
    let tmp = TempConfigDir::new(&format!("url = \"{url}\"\napi_key_file = \"secret.key\"\n"));
    let key_path = tmp.root.join("layerlock/secret.key");
    let secret = "wrong-file-secret";
    std::fs::write(&key_path, format!("{secret}\n")).unwrap();

    let out = run_in_xdg(&[], &tmp.root);
    assert_eq!(out.status.code(), Some(255));
    let err = stderr(&out);
    assert!(err.contains(&key_path.display().to_string()), "{err}");
    assert!(!err.contains(secret), "{err}");

    let forbidden = common::serve(403, "forbidden".to_string());
    let out = run(&["--url", &forbidden]);
    assert_eq!(out.status.code(), Some(255));
    assert!(stderr(&out).contains("HTTP 403"), "{}", stderr(&out));
}

#[test]
fn bad_env_or_keyfile_or_typoed_flag_fails_closed_without_leaking() {
    let secret = "do-not-leak-me";
    let out = run(&[&format!("--apikey={secret}")]);
    assert_eq!(out.status.code(), Some(255));
    let err = stderr(&out);
    assert!(err.contains("unknown flag --apikey"), "{err}");
    assert!(!err.contains(secret), "{err}");

    let empty_cfg = TempConfigDir::new("");
    let url = common::moonraker("standby");
    let out = Command::new(env!("CARGO_BIN_EXE_layerlock"))
        .args(["--url", &url, "--fail-open"])
        .env("MOONRAKER_API_KEY", "line1\nline2")
        .env("XDG_CONFIG_HOME", &empty_cfg.root)
        .env_remove("MOONRAKER_URL")
        .env_remove("HOME")
        .env_remove("XDG_CONFIG_DIRS")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(255));
    assert!(
        stderr(&out).contains("invalid $MOONRAKER_API_KEY"),
        "{}",
        stderr(&out)
    );

    let missing_kf = TempConfigDir::new("api_key_file = \"missing.key\"\n");
    assert_eq!(
        run_in_xdg(&["--fail-open"], &missing_kf.root).status.code(),
        Some(255)
    );
}
