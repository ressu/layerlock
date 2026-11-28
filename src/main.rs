//! CLI entrypoint: parses flags, loads config, asks Moonraker for the print state, and maps it
//! to an exit code.
//!
//! The check writes only to stderr; stdout stays clean. `--help` and `--version` print to stdout.

use std::fmt;
use std::process::exit;
use std::time::Duration;

use layerlock::config::{
    self, ApiKey, ApiKeySource, Config, DEFAULT_INSTANCE_ID, DEFAULT_TIMEOUT, Instance,
    parse_duration,
};
use layerlock::moonraker::{self, Client, State};

/// Exit code for errors: systemd's `ExecCondition=` treats 255 as a failure, not a skip.
const EXIT_ERROR: i32 = 255;

const USAGE: &str = "\
Usage: layerlock [flags]

Exits 0 when the printer is idle, 1 while it prints, 2 while it's paused, and 255 on errors.

Flags:
  --url <url>          Moonraker base URL (default: config, $MOONRAKER_URL, or http://localhost:7125)
  --api-key <key>      Moonraker API key (default: config or $MOONRAKER_API_KEY)
  --instance <id>      Configured printer instance ID to check (default: all configured instances)
  --timeout <duration> HTTP request timeout, for example 5s or 500ms (default: config or 5s)
  --fail-open          Exit 0 on errors and unknown states instead of 255 (default: config or off; --fail-open=false disables)
  -v, --verbose        Write the printer state to stderr
  -h, --help           Show this help
  --version            Show the version
";

#[derive(PartialEq)]
struct CliOptions {
    url: Option<String>,
    api_key: Option<String>,
    instance: Option<String>,
    timeout: Option<Duration>,
    verbose: bool,
    fail_open: Option<bool>,
}

impl fmt::Debug for CliOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CliOptions")
            .field("url", &self.url)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("instance", &self.instance)
            .field("timeout", &self.timeout)
            .field("verbose", &self.verbose)
            .field("fail_open", &self.fail_open)
            .finish()
    }
}

#[derive(Debug, PartialEq)]
enum Command {
    Check(CliOptions),
    Help,
    Version,
}

#[derive(Debug, PartialEq)]
struct RunPlan {
    targets: Vec<Instance>,
    timeout: Duration,
    verbose: bool,
    fail_open: bool,
}

#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Outcome {
    Idle = 0,
    Error = 1,
    Paused = 2,
    Printing = 3,
}

fn parse_bool_flag(name: &str, inline: Option<&str>) -> Result<bool, String> {
    match inline {
        None => Ok(true),
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        Some(v) => Err(format!("invalid value {v:?} for --{name}")),
    }
}

/// Parses the arguments like Go's `flag` package did, so that existing unit files keep working:
/// `-flag` and `--flag` are the same, and a value goes in the next argument or after `=`.
fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Command, String> {
    let mut opts = CliOptions {
        url: None,
        api_key: None,
        instance: None,
        timeout: None,
        verbose: false,
        fail_open: None,
    };

    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let Some(flag) = arg.strip_prefix("--").or_else(|| arg.strip_prefix('-')) else {
            return Err(format!("unexpected argument {arg:?}"));
        };
        let (name, inline) = match flag.split_once('=') {
            Some((name, value)) => (name, Some(value.to_string())),
            None => (flag, None),
        };
        let mut value = || {
            inline
                .clone()
                .or_else(|| args.next())
                .ok_or_else(|| format!("{arg} needs a value"))
        };
        match name {
            "url" => {
                let v = value()?;
                if v.trim().is_empty() {
                    return Err("--url cannot be empty".to_string());
                }
                if v.bytes().any(|b| b < 0x20 || b == 0x7f) {
                    return Err("--url contains invalid control characters".to_string());
                }
                opts.url = Some(v);
            }
            "api-key" => {
                let v = value()?;
                config::validate_api_key(&v).map_err(|msg| format!("invalid --api-key: {msg}"))?;
                opts.api_key = Some(v);
            }
            "instance" => {
                let v = value()?;
                if v.is_empty() {
                    return Err("--instance cannot be empty".to_string());
                }
                opts.instance = Some(v);
            }
            "timeout" => {
                let v = value()?;
                let dur = parse_duration(&v).ok_or_else(|| format!("invalid --timeout {v:?}"))?;
                opts.timeout = Some(dur);
            }
            "verbose" | "v" => opts.verbose = parse_bool_flag(name, inline.as_deref())?,
            "fail-open" => opts.fail_open = Some(parse_bool_flag(name, inline.as_deref())?),
            "help" | "h" => return Ok(Command::Help),
            "version" => return Ok(Command::Version),
            _ => {
                let flag_name = arg.split_once('=').map_or(arg.as_str(), |(k, _)| k);
                return Err(format!("unknown flag {flag_name}"));
            }
        }
    }

    Ok(Command::Check(opts))
}

fn apply_single_overrides(
    inst: &mut Instance,
    cli: &CliOptions,
    env_url: Option<String>,
    env_api_key: Option<String>,
) -> Result<(), String> {
    if let Some(u) = &cli.url {
        inst.url = u.clone();
        inst.url_explicit = true;
    } else if !inst.url_explicit
        && let Some(u) = env_url.filter(|v| !v.is_empty())
    {
        inst.url = u;
    }

    if let Some(value) = &cli.api_key {
        inst.api_key = Some(ApiKey {
            value: value.clone(),
            source: ApiKeySource::Flag,
        });
    } else if inst.api_key.is_none()
        && let Some(value) = env_api_key.filter(|v| !v.is_empty())
    {
        config::validate_api_key(&value)
            .map_err(|msg| format!("invalid $MOONRAKER_API_KEY: {msg}"))?;
        inst.api_key = Some(ApiKey {
            value,
            source: ApiKeySource::Env("MOONRAKER_API_KEY"),
        });
    }

    Ok(())
}

fn resolve_run(
    cli: &CliOptions,
    env_url: Option<String>,
    env_api_key: Option<String>,
    cfg: Config,
) -> Result<RunPlan, String> {
    let timeout = cli.timeout.or(cfg.timeout).unwrap_or(DEFAULT_TIMEOUT);
    let fail_open = cli.fail_open.or(cfg.fail_open).unwrap_or(false);

    let targets = if let Some(id) = &cli.instance {
        let Some(mut inst) = cfg.instances.iter().find(|i| i.id == *id).cloned() else {
            let available: Vec<&str> = cfg.instances.iter().map(|i| i.id.as_str()).collect();
            return Err(format!(
                "unknown instance {id:?} (configured: {})",
                available.join(", ")
            ));
        };
        apply_single_overrides(&mut inst, cli, env_url, env_api_key)?;
        vec![inst]
    } else if cfg.instances.len() > 1 {
        if cli.url.is_some() {
            return Err(
                "--url requires --instance when multiple instances are configured".to_string(),
            );
        }
        if cli.api_key.is_some() {
            return Err(
                "--api-key requires --instance when multiple instances are configured".to_string(),
            );
        }
        cfg.instances
    } else {
        let mut instances = cfg.instances;
        if let Some(inst) = instances.first_mut() {
            apply_single_overrides(inst, cli, env_url, env_api_key)?;
        }
        instances
    };

    Ok(RunPlan {
        targets,
        timeout,
        verbose: cli.verbose,
        fail_open,
    })
}

fn format_client_error(err: &moonraker::Error, api_key: Option<&ApiKey>) -> String {
    match err {
        moonraker::Error::Unauthorized(_) => match api_key {
            Some(key) => format!("{err}: API key from {} was rejected", key.source),
            None => format!(
                "{err}: no API key configured; set api_key in /etc/layerlock.toml or ~/.config/layerlock/config.toml, or use --api-key / $MOONRAKER_API_KEY"
            ),
        },
        _ => err.to_string(),
    }
}

fn check_instance(
    inst: &Instance,
    timeout: Duration,
    verbose: bool,
    fail_open: bool,
    show_id: bool,
) -> Outcome {
    let prefix = if show_id {
        format!("[{}] ", inst.id)
    } else {
        String::new()
    };

    let mut client = Client::new(&inst.url, timeout);
    if let Some(key) = &inst.api_key {
        client = client.with_api_key(&key.value);
    }

    let state = match client.get_state() {
        Ok(state) => state,
        Err(e) => {
            let detail = format_client_error(&e, inst.api_key.as_ref());
            if fail_open {
                eprintln!("layerlock: warning: {prefix}{detail} (--fail-open set, allowing)");
            } else {
                eprintln!("layerlock: error: {prefix}{detail} (use --fail-open to allow)");
            }
            return Outcome::Error;
        }
    };

    match state {
        State::Printing => {
            if verbose {
                eprintln!("layerlock: {prefix}printer state: {state} — blocking");
            }
            Outcome::Printing
        }
        State::Paused => {
            if verbose {
                eprintln!("layerlock: {prefix}printer state: {state} — blocking");
            }
            Outcome::Paused
        }
        State::Standby | State::Complete => {
            if verbose {
                eprintln!("layerlock: {prefix}printer state: {state} — allowing");
            }
            Outcome::Idle
        }
        State::Error | State::Other(_) => {
            if fail_open {
                eprintln!(
                    "layerlock: warning: {prefix}unexpected printer state \"{state}\" (--fail-open set, allowing)"
                );
            } else {
                eprintln!(
                    "layerlock: error: {prefix}unexpected printer state \"{state}\" (use --fail-open to allow)"
                );
            }
            Outcome::Error
        }
    }
}

fn main() {
    let cli = match parse_args(std::env::args().skip(1)) {
        Ok(Command::Check(opts)) => opts,
        Ok(Command::Help) => {
            print!("{USAGE}");
            exit(0)
        }
        Ok(Command::Version) => {
            println!("layerlock {}", env!("CARGO_PKG_VERSION"));
            exit(0)
        }
        Err(e) => {
            eprint!("layerlock: error: {e}\n\n{USAGE}");
            exit(EXIT_ERROR)
        }
    };

    let cfg = match config::load_default() {
        Ok(cfg) => cfg,
        Err(e) => {
            eprintln!("layerlock: error: {e}");
            exit(EXIT_ERROR)
        }
    };

    let plan = match resolve_run(
        &cli,
        std::env::var("MOONRAKER_URL").ok(),
        std::env::var("MOONRAKER_API_KEY").ok(),
        cfg,
    ) {
        Ok(plan) => plan,
        Err(e) => {
            eprintln!("layerlock: error: {e}");
            exit(EXIT_ERROR)
        }
    };

    let show_id = plan.targets.len() > 1 || plan.targets[0].id != DEFAULT_INSTANCE_ID;
    let mut overall = Outcome::Idle;
    for inst in &plan.targets {
        let outcome = check_instance(inst, plan.timeout, plan.verbose, plan.fail_open, show_id);
        overall = overall.max(outcome);
    }

    let code = match overall {
        Outcome::Idle => 0,
        Outcome::Printing => 1,
        Outcome::Paused => 2,
        Outcome::Error if plan.fail_open => 0,
        Outcome::Error => EXIT_ERROR,
    };
    exit(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use layerlock::config::DEFAULT_URL;
    use std::path::PathBuf;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    fn check(a: &[&str]) -> CliOptions {
        match parse_args(args(a)) {
            Ok(Command::Check(opts)) => opts,
            other => panic!("expected options for {a:?}, got {other:?}"),
        }
    }

    #[test]
    fn defaults() {
        assert_eq!(
            check(&[]),
            CliOptions {
                url: None,
                api_key: None,
                instance: None,
                timeout: None,
                verbose: false,
                fail_open: None,
            }
        );
    }

    #[test]
    fn go_flag_spellings() {
        for a in [
            &["--url", "http://x"][..],
            &["-url", "http://x"],
            &["--url=http://x"],
            &["-url=http://x"],
        ] {
            assert_eq!(check(a).url.as_deref(), Some("http://x"), "{a:?}");
        }
        for a in [
            &["--api-key", "secret"][..],
            &["-api-key", "secret"],
            &["--api-key=secret"],
            &["-api-key=secret"],
        ] {
            let opts = check(a);
            assert_eq!(opts.api_key.as_deref(), Some("secret"), "{a:?}");
            assert!(!format!("{opts:?}").contains("secret"));
        }
        for a in [
            &["--instance", "voron"][..],
            &["-instance", "voron"],
            &["--instance=voron"],
            &["-instance=voron"],
        ] {
            assert_eq!(check(a).instance.as_deref(), Some("voron"), "{a:?}");
        }
        assert!(check(&["-v"]).verbose);
        assert!(check(&["--verbose"]).verbose);
        assert!(!check(&["--verbose=false"]).verbose);
        assert_eq!(check(&["-fail-open"]).fail_open, Some(true));
        assert_eq!(check(&["--fail-open=true"]).fail_open, Some(true));
        assert_eq!(check(&["--fail-open=false"]).fail_open, Some(false));
        assert_eq!(
            check(&["--timeout", "250ms"]).timeout,
            Some(Duration::from_millis(250))
        );
    }

    #[test]
    fn precedence_flag_config_env_default() {
        let cfg = Config {
            source: Some(PathBuf::from("/etc/layerlock.toml")),
            timeout: Some(Duration::from_secs(12)),
            fail_open: Some(true),
            instances: vec![Instance {
                id: "default".to_string(),
                url: "http://from-config:7125".to_string(),
                url_explicit: true,
                api_key: Some(ApiKey {
                    value: "cfg-key".to_string(),
                    source: ApiKeySource::File(PathBuf::from("/etc/layerlock.toml")),
                }),
            }],
        };

        // Config beats env vars (flag > config > env > default)
        let plan = resolve_run(
            &check(&[]),
            Some("http://from-env:7125".to_string()),
            Some("env-key".to_string()),
            cfg.clone(),
        )
        .unwrap();
        assert_eq!(plan.timeout, Duration::from_secs(12));
        assert!(plan.fail_open);
        assert_eq!(plan.targets[0].url, "http://from-config:7125");
        assert_eq!(plan.targets[0].api_key.as_ref().unwrap().value, "cfg-key");

        // CLI --url, --api-key, --timeout, and --fail-open=false override config
        let plan = resolve_run(
            &check(&[
                "--url",
                "http://from-cli:7125",
                "--api-key",
                "cli-key",
                "--timeout",
                "1s",
                "--fail-open=false",
            ]),
            Some("http://from-env:7125".to_string()),
            Some("env-key".to_string()),
            cfg,
        )
        .unwrap();
        assert_eq!(plan.targets[0].url, "http://from-cli:7125");
        assert_eq!(plan.targets[0].api_key.as_ref().unwrap().value, "cli-key");
        assert_eq!(
            plan.targets[0].api_key.as_ref().unwrap().source,
            ApiKeySource::Flag
        );
        assert_eq!(plan.timeout, Duration::from_secs(1));
        assert!(!plan.fail_open);

        // When config omits url/api_key, env fills them in
        let cfg_key_only = Config {
            source: Some(PathBuf::from("/etc/layerlock.toml")),
            timeout: None,
            fail_open: None,
            instances: vec![Instance {
                id: "default".to_string(),
                url: DEFAULT_URL.to_string(),
                url_explicit: false,
                api_key: Some(ApiKey {
                    value: "cfg-key".to_string(),
                    source: ApiKeySource::File(PathBuf::from("/etc/layerlock.toml")),
                }),
            }],
        };
        let plan = resolve_run(
            &check(&[]),
            Some("http://from-env:7125".to_string()),
            Some("env-key".to_string()),
            cfg_key_only,
        )
        .unwrap();
        assert_eq!(plan.targets[0].url, "http://from-env:7125");
        assert_eq!(plan.targets[0].api_key.as_ref().unwrap().value, "cfg-key");

        // No config -> env vars override built-in defaults
        let plan = resolve_run(
            &check(&[]),
            Some("http://from-env:7125".to_string()),
            Some("env-key".to_string()),
            Config::default(),
        )
        .unwrap();
        assert_eq!(plan.targets[0].url, "http://from-env:7125");
        assert_eq!(plan.targets[0].api_key.as_ref().unwrap().value, "env-key");
        assert_eq!(
            plan.targets[0].api_key.as_ref().unwrap().source,
            ApiKeySource::Env("MOONRAKER_API_KEY")
        );

        // Empty env vars fall back to built-in defaults
        let plan = resolve_run(
            &check(&[]),
            Some(String::new()),
            Some(String::new()),
            Config::default(),
        )
        .unwrap();
        assert_eq!(plan.targets[0].url, DEFAULT_URL);
        assert_eq!(plan.targets[0].api_key, None);
        assert_eq!(plan.timeout, DEFAULT_TIMEOUT);
        assert!(!plan.fail_open);
    }

    #[test]
    fn multi_instance_resolution_and_overrides() {
        let cfg = Config {
            source: Some(PathBuf::from("/etc/layerlock.toml")),
            timeout: None,
            fail_open: None,
            instances: vec![
                Instance {
                    id: "v2".to_string(),
                    url: "http://localhost:7125".to_string(),
                    url_explicit: true,
                    api_key: Some(ApiKey {
                        value: "k1".to_string(),
                        source: ApiKeySource::File(PathBuf::from("/etc/layerlock.toml")),
                    }),
                },
                Instance {
                    id: "mini".to_string(),
                    url: "http://localhost:7126".to_string(),
                    url_explicit: true,
                    api_key: None,
                },
            ],
        };

        // No flags -> all instances; ambient MOONRAKER_URL/MOONRAKER_API_KEY do not apply across multi-instance
        let plan = resolve_run(
            &check(&[]),
            Some("http://ignored:7125".to_string()),
            Some("ignored-key".to_string()),
            cfg.clone(),
        )
        .unwrap();
        assert_eq!(plan.targets.len(), 2);
        assert_eq!(plan.targets[0].url, "http://localhost:7125");
        assert_eq!(plan.targets[0].api_key.as_ref().unwrap().value, "k1");
        assert_eq!(plan.targets[1].url, "http://localhost:7126");
        assert!(plan.targets[1].api_key.is_none());

        // Multi-instance without --instance rejects --url and --api-key
        let err = resolve_run(&check(&["--url", "http://x"]), None, None, cfg.clone()).unwrap_err();
        assert!(err.contains("--url requires --instance"), "{err}");
        let err = resolve_run(&check(&["--api-key", "k"]), None, None, cfg.clone()).unwrap_err();
        assert!(err.contains("--api-key requires --instance"), "{err}");

        // --instance + --url overrides only url and keeps instance's api_key
        let plan = resolve_run(
            &check(&["--instance", "v2", "--url", "http://override:7125"]),
            None,
            None,
            cfg.clone(),
        )
        .unwrap();
        assert_eq!(plan.targets.len(), 1);
        assert_eq!(plan.targets[0].id, "v2");
        assert_eq!(plan.targets[0].url, "http://override:7125");
        assert_eq!(plan.targets[0].api_key.as_ref().unwrap().value, "k1");

        // --instance + --api-key overrides only api_key and keeps instance's url
        let plan = resolve_run(
            &check(&["--instance", "v2", "--api-key", "override-k"]),
            None,
            None,
            cfg.clone(),
        )
        .unwrap();
        assert_eq!(plan.targets[0].url, "http://localhost:7125");
        assert_eq!(
            plan.targets[0].api_key.as_ref().unwrap().value,
            "override-k"
        );

        // --instance on instance without api_key falls back to MOONRAKER_API_KEY
        let plan = resolve_run(
            &check(&["--instance", "mini"]),
            None,
            Some("env-for-mini".to_string()),
            cfg.clone(),
        )
        .unwrap();
        assert_eq!(
            plan.targets[0].api_key.as_ref().unwrap().value,
            "env-for-mini"
        );

        // Unknown --instance fails with configured list
        let err = resolve_run(&check(&["--instance", "nope"]), None, None, cfg).unwrap_err();
        assert!(err.contains("unknown instance \"nope\""), "{err}");
        assert!(err.contains("v2, mini"), "{err}");
    }

    #[test]
    fn help_and_version() {
        assert_eq!(parse_args(args(&["-h"])), Ok(Command::Help));
        assert_eq!(parse_args(args(&["--help"])), Ok(Command::Help));
        assert_eq!(parse_args(args(&["--version"])), Ok(Command::Version));
    }

    #[test]
    fn usage_errors_and_secret_redaction() {
        for a in [
            &["--nope"][..],
            &["--url"],
            &["--url="],
            &["--api-key"],
            &["--api-key="],
            &["--api-key", "   "],
            &["--api-key", "bad\nkey"],
            &["--instance"],
            &["--instance="],
            &["--fail-open=maybe"],
            &["--verbose=1"],
            &["--timeout", "5"],
            &["positional"],
        ] {
            assert!(parse_args(args(a)).is_err(), "{a:?}");
        }

        let err = parse_args(args(&["--apikey=do-not-leak"])).unwrap_err();
        assert_eq!(err, "unknown flag --apikey");
        assert!(!err.contains("do-not-leak"));

        let err = parse_args(args(&["--api-key=bad\nsecret"])).unwrap_err();
        assert!(!err.contains("secret"));
    }
}
