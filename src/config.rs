//! Configuration discovery and parsing for layerlock.
//!
//! Searches standard user and system paths for `config.toml` / `/etc/layerlock.toml` using a
//! small, strict TOML subset so the binary keeps zero extra crate dependencies.

use std::ffi::OsStr;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const DEFAULT_URL: &str = "http://localhost:7125";
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);
pub const DEFAULT_INSTANCE_ID: &str = "default";

/// Parses a Go duration string such as `5s`, `500ms` or `1m30s`.
pub fn parse_duration(s: &str) -> Option<Duration> {
    let s = s.strip_prefix('+').unwrap_or(s);
    if s == "0" {
        return Some(Duration::ZERO);
    }
    if s.is_empty() {
        return None;
    }
    let mut rest = s;
    let mut secs = 0.0;
    while !rest.is_empty() {
        let num_len = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(rest.len());
        let num: f64 = rest[..num_len].parse().ok()?;
        rest = &rest[num_len..];
        let unit_len = rest
            .find(|c: char| c.is_ascii_digit() || c == '.')
            .unwrap_or(rest.len());
        let scale = match &rest[..unit_len] {
            "ns" => 1e-9,
            "us" | "µs" | "μs" => 1e-6,
            "ms" => 1e-3,
            "s" => 1.0,
            "m" => 60.0,
            "h" => 3600.0,
            _ => return None,
        };
        rest = &rest[unit_len..];
        secs += num * scale;
    }
    Duration::try_from_secs_f64(secs).ok()
}

/// Where an API key was loaded from (for safe error messages without leaking the key).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiKeySource {
    File(PathBuf),
    Env(&'static str),
    Flag,
}

impl fmt::Display for ApiKeySource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ApiKeySource::File(p) => write!(f, "{}", p.display()),
            ApiKeySource::Env(name) => write!(f, "${name}"),
            ApiKeySource::Flag => f.write_str("--api-key"),
        }
    }
}

/// Validates that an API key is non-empty and free of ASCII control characters (so it is safe to
/// send in an HTTP header).
pub fn validate_api_key(key: &str) -> Result<(), &'static str> {
    if key.trim().is_empty() {
        return Err("API key cannot be empty");
    }
    if key.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("API key contains invalid control characters");
    }
    Ok(())
}

/// An API key together with where it came from (for safe error messages).
#[derive(Clone, PartialEq, Eq)]
pub struct ApiKey {
    pub value: String,
    pub source: ApiKeySource,
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiKey")
            .field("value", &"<redacted>")
            .field("source", &self.source)
            .finish()
    }
}

/// A configured Moonraker instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instance {
    pub id: String,
    pub url: String,
    pub url_explicit: bool,
    pub api_key: Option<ApiKey>,
}

/// Parsed configuration loaded from disk or defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub source: Option<PathBuf>,
    pub timeout: Option<Duration>,
    pub fail_open: Option<bool>,
    pub instances: Vec<Instance>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            source: None,
            timeout: None,
            fail_open: None,
            instances: vec![Instance {
                id: DEFAULT_INSTANCE_ID.to_string(),
                url: DEFAULT_URL.to_string(),
                url_explicit: false,
                api_key: None,
            }],
        }
    }
}

/// Why loading or parsing configuration failed.
#[derive(Debug)]
pub enum ConfigError {
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    Parse {
        path: PathBuf,
        line: usize,
        message: String,
    },
    EmptyKeyFile {
        path: PathBuf,
    },
    InvalidKeyFile {
        path: PathBuf,
        message: &'static str,
    },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Io { path, source } => {
                write!(f, "config {}: {source}", path.display())
            }
            ConfigError::Parse {
                path,
                line,
                message,
            } => write!(f, "config {}:{line}: {message}", path.display()),
            ConfigError::EmptyKeyFile { path } => {
                write!(f, "config key file {} is empty", path.display())
            }
            ConfigError::InvalidKeyFile { path, message } => {
                write!(f, "config key file {}: {message}", path.display())
            }
        }
    }
}

impl std::error::Error for ConfigError {}

/// Returns the ordered list of config file paths to probe in this environment.
pub fn search_paths() -> Vec<PathBuf> {
    search_paths_from(
        std::env::var_os("XDG_CONFIG_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
        std::env::var_os("XDG_CONFIG_DIRS").as_deref(),
    )
}

/// Builds the ordered, deduplicated config search list from explicit environment values.
pub fn search_paths_from(
    xdg_config_home: Option<&OsStr>,
    home: Option<&OsStr>,
    xdg_config_dirs: Option<&OsStr>,
) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if !paths.contains(&p) {
            paths.push(p);
        }
    };

    if let Some(dir) = xdg_config_home.filter(|v| !v.is_empty()) {
        push_unique(PathBuf::from(dir).join("layerlock/config.toml"));
    } else if let Some(home_dir) = home.filter(|v| !v.is_empty()) {
        push_unique(PathBuf::from(home_dir).join(".config/layerlock/config.toml"));
    }

    push_unique(PathBuf::from("/etc/layerlock.toml"));
    push_unique(PathBuf::from("/etc/layerlock/config.toml"));

    let xdg_dirs = xdg_config_dirs.filter(|v| !v.is_empty());
    if let Some(dirs) = xdg_dirs {
        for dir in std::env::split_paths(dirs) {
            if !dir.as_os_str().is_empty() {
                push_unique(dir.join("layerlock/config.toml"));
            }
        }
    } else {
        push_unique(PathBuf::from("/etc/xdg/layerlock/config.toml"));
    }

    paths
}

/// Loads the first existing config file from [`search_paths`], or returns [`Config::default`].
pub fn load_default() -> Result<Config, ConfigError> {
    load_from_paths(&search_paths())
}

/// Loads the first existing config file from `paths`, or returns [`Config::default`].
pub fn load_from_paths(paths: &[PathBuf]) -> Result<Config, ConfigError> {
    for path in paths {
        match std::fs::read_to_string(path) {
            Ok(content) => return parse(&content, path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(source) => {
                return Err(ConfigError::Io {
                    path: path.clone(),
                    source,
                });
            }
        }
    }
    Ok(Config::default())
}

#[derive(Debug)]
enum Value {
    Str(String),
    Bool(bool),
}

struct RawPrinter {
    id: String,
    header_line: usize,
    url: Option<String>,
    api_key: Option<String>,
    api_key_file: Option<String>,
    seen_keys: Vec<String>,
}

/// Parses a config string as if it were located at `path` (used to resolve relative `api_key_file`).
pub fn parse(content: &str, path: &Path) -> Result<Config, ConfigError> {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);

    let mut timeout: Option<Duration> = None;
    let mut fail_open: Option<bool> = None;
    let mut top_url: Option<String> = None;
    let mut top_api_key: Option<String> = None;
    let mut top_api_key_file: Option<String> = None;
    let mut top_seen_keys: Vec<String> = Vec::new();
    let mut printers: Vec<RawPrinter> = Vec::new();
    let mut current: Option<usize> = None;

    let parse_err = |line: usize, message: &str| ConfigError::Parse {
        path: path.to_path_buf(),
        line,
        message: message.to_string(),
    };

    for (idx, raw_line) in content.lines().enumerate() {
        let line_num = idx + 1;
        let line = raw_line.trim_end_matches('\r').trim_start();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        if line.starts_with("[[") {
            return Err(parse_err(
                line_num,
                "array tables like [[printers]] are not supported; use [printers.<id>]",
            ));
        }

        if let Some(after_open) = line.strip_prefix('[') {
            let id = parse_printer_section(after_open).map_err(|msg| parse_err(line_num, &msg))?;
            if printers.iter().any(|p| p.id == id) {
                return Err(parse_err(line_num, &format!("duplicate [printers.{id}]")));
            }
            if id == DEFAULT_INSTANCE_ID
                && (top_url.is_some() || top_api_key.is_some() || top_api_key_file.is_some())
            {
                return Err(parse_err(
                    line_num,
                    "cannot define [printers.default] when top-level url, api_key, or api_key_file is set",
                ));
            }
            printers.push(RawPrinter {
                id,
                header_line: line_num,
                url: None,
                api_key: None,
                api_key_file: None,
                seen_keys: Vec::new(),
            });
            current = Some(printers.len() - 1);
            continue;
        }

        let (key, val) = parse_key_value(line).map_err(|msg| parse_err(line_num, &msg))?;

        match current {
            None => {
                if top_seen_keys.iter().any(|k| k == key) {
                    return Err(parse_err(line_num, &format!("duplicate key {key:?}")));
                }
                top_seen_keys.push(key.to_string());
                match key {
                    "url" => {
                        let s = expect_nonempty_str(val, key, line_num, path)?;
                        top_url = Some(s);
                    }
                    "api_key" => {
                        if top_api_key_file.is_some() {
                            return Err(parse_err(
                                line_num,
                                "api_key and api_key_file cannot both be set",
                            ));
                        }
                        let s = expect_nonempty_str(val, key, line_num, path)?;
                        validate_api_key(&s).map_err(|m| parse_err(line_num, m))?;
                        top_api_key = Some(s);
                    }
                    "api_key_file" => {
                        if top_api_key.is_some() {
                            return Err(parse_err(
                                line_num,
                                "api_key and api_key_file cannot both be set",
                            ));
                        }
                        let s = expect_nonempty_str(val, key, line_num, path)?;
                        top_api_key_file = Some(s);
                    }
                    "timeout" => {
                        let s = expect_nonempty_str(val, key, line_num, path)?;
                        let dur = parse_duration(&s).ok_or_else(|| {
                            parse_err(line_num, &format!("invalid timeout duration {s:?}"))
                        })?;
                        timeout = Some(dur);
                    }
                    "fail_open" => match val {
                        Value::Bool(b) => fail_open = Some(b),
                        Value::Str(_) => {
                            return Err(parse_err(line_num, "fail_open must be a boolean"));
                        }
                    },
                    _ => return Err(parse_err(line_num, &format!("unknown key {key:?}"))),
                }
            }
            Some(p_idx) => {
                let p = &mut printers[p_idx];
                if p.seen_keys.iter().any(|k| k == key) {
                    return Err(parse_err(
                        line_num,
                        &format!("duplicate key {key:?} in [printers.{}]", p.id),
                    ));
                }
                p.seen_keys.push(key.to_string());
                match key {
                    "url" => {
                        let s = expect_nonempty_str(val, key, line_num, path)?;
                        p.url = Some(s);
                    }
                    "api_key" => {
                        if p.api_key_file.is_some() {
                            return Err(parse_err(
                                line_num,
                                "api_key and api_key_file cannot both be set",
                            ));
                        }
                        let s = expect_nonempty_str(val, key, line_num, path)?;
                        validate_api_key(&s).map_err(|m| parse_err(line_num, m))?;
                        p.api_key = Some(s);
                    }
                    "api_key_file" => {
                        if p.api_key.is_some() {
                            return Err(parse_err(
                                line_num,
                                "api_key and api_key_file cannot both be set",
                            ));
                        }
                        let s = expect_nonempty_str(val, key, line_num, path)?;
                        p.api_key_file = Some(s);
                    }
                    _ => {
                        return Err(parse_err(
                            line_num,
                            &format!("unknown key {key:?} in [printers.{}]", p.id),
                        ));
                    }
                }
            }
        }
    }

    let has_named_tables = !printers.is_empty();
    let has_top_instance = top_url.is_some() || top_api_key.is_some() || top_api_key_file.is_some();

    let mut instances = Vec::new();
    if !has_named_tables || has_top_instance {
        let url_explicit = top_url.is_some();
        instances.push(Instance {
            id: DEFAULT_INSTANCE_ID.to_string(),
            url: top_url.unwrap_or_else(|| DEFAULT_URL.to_string()),
            url_explicit,
            api_key: resolve_api_key(top_api_key, top_api_key_file, path)?,
        });
    }

    for p in printers {
        let url_explicit = p.url.is_some();
        let url = match p.url {
            Some(u) => u,
            None if p.id == DEFAULT_INSTANCE_ID => DEFAULT_URL.to_string(),
            None => {
                return Err(parse_err(
                    p.header_line,
                    &format!("printer {:?} is missing required key \"url\"", p.id),
                ));
            }
        };
        let api_key = resolve_api_key(p.api_key, p.api_key_file, path)?;
        instances.push(Instance {
            id: p.id,
            url,
            url_explicit,
            api_key,
        });
    }

    Ok(Config {
        source: Some(path.to_path_buf()),
        timeout,
        fail_open,
        instances,
    })
}

fn expect_nonempty_str(
    val: Value,
    key: &str,
    line: usize,
    path: &Path,
) -> Result<String, ConfigError> {
    match val {
        Value::Str(s) if s.trim().is_empty() => Err(ConfigError::Parse {
            path: path.to_path_buf(),
            line,
            message: format!("{key} cannot be empty"),
        }),
        Value::Str(s) if s.bytes().any(|b| b < 0x20 || b == 0x7f) => Err(ConfigError::Parse {
            path: path.to_path_buf(),
            line,
            message: format!("{key} contains invalid control characters"),
        }),
        Value::Str(s) => Ok(s),
        Value::Bool(_) => Err(ConfigError::Parse {
            path: path.to_path_buf(),
            line,
            message: format!("{key} must be a string"),
        }),
    }
}

fn resolve_api_key(
    api_key: Option<String>,
    api_key_file: Option<String>,
    config_path: &Path,
) -> Result<Option<ApiKey>, ConfigError> {
    if let Some(value) = api_key {
        return Ok(Some(ApiKey {
            value,
            source: ApiKeySource::File(config_path.to_path_buf()),
        }));
    }
    if let Some(file_str) = api_key_file {
        let key_path = Path::new(&file_str);
        let resolved = if key_path.is_absolute() {
            key_path.to_path_buf()
        } else {
            config_path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."))
                .join(key_path)
        };
        let raw = std::fs::read_to_string(&resolved).map_err(|source| ConfigError::Io {
            path: resolved.clone(),
            source,
        })?;
        let trimmed = raw.trim().to_string();
        if trimmed.is_empty() {
            return Err(ConfigError::EmptyKeyFile { path: resolved });
        }
        if let Err(message) = validate_api_key(&trimmed) {
            return Err(ConfigError::InvalidKeyFile {
                path: resolved,
                message,
            });
        }
        return Ok(Some(ApiKey {
            value: trimmed,
            source: ApiKeySource::File(resolved),
        }));
    }
    Ok(None)
}

fn is_bare_key_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn parse_bare_key(s: &str) -> Option<(&str, &str)> {
    let len = s.bytes().take_while(|&b| is_bare_key_char(b)).count();
    if len == 0 {
        None
    } else {
        Some((&s[..len], &s[len..]))
    }
}

fn parse_printer_section(after_open: &str) -> Result<String, String> {
    let s = after_open.trim_start();
    let Some((table, rest)) = parse_bare_key(s) else {
        return Err("invalid section header; only [printers.<id>] is supported".to_string());
    };
    let rest = rest.trim_start();
    if table != "printers" || !rest.starts_with('.') {
        return Err(format!(
            "unknown section [{table}...]; only [printers.<id>] is supported"
        ));
    }
    let rest = rest[1..].trim_start();
    let (id, rest) = if rest.starts_with('"') {
        parse_basic_string(rest)?
    } else if rest.starts_with('\'') {
        parse_literal_string(rest)?
    } else if let Some((bare, r)) = parse_bare_key(rest) {
        (bare.to_string(), r)
    } else {
        return Err("expected printer id in [printers.<id>]".to_string());
    };

    if id.trim().is_empty() {
        return Err("printer id cannot be empty".to_string());
    }
    if id.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("printer id contains invalid control characters".to_string());
    }

    let rest = rest.trim_start();
    let Some(rest) = rest.strip_prefix(']') else {
        return Err("expected closing ']' in section header".to_string());
    };
    let rest = rest.trim_start();
    if !rest.is_empty() && !rest.starts_with('#') {
        return Err("unexpected trailing characters after section header".to_string());
    }
    Ok(id)
}

fn parse_key_value(line: &str) -> Result<(&str, Value), String> {
    let Some((key, rest)) = parse_bare_key(line) else {
        return Err("expected key = value".to_string());
    };
    let rest = rest.trim_start();
    let Some(rest) = rest.strip_prefix('=') else {
        return Err(format!("expected '=' after key {key:?}"));
    };
    let rest = rest.trim_start();
    let (val, rest) = if rest.starts_with('"') {
        let (s, r) = parse_basic_string(rest)?;
        (Value::Str(s), r)
    } else if rest.starts_with('\'') {
        let (s, r) = parse_literal_string(rest)?;
        (Value::Str(s), r)
    } else if let Some(r) = rest.strip_prefix("true") {
        if r.is_empty() || r.starts_with(|c: char| c.is_ascii_whitespace()) || r.starts_with('#') {
            (Value::Bool(true), r)
        } else {
            return Err("invalid value; expected a string or boolean".to_string());
        }
    } else if let Some(r) = rest.strip_prefix("false") {
        if r.is_empty() || r.starts_with(|c: char| c.is_ascii_whitespace()) || r.starts_with('#') {
            (Value::Bool(false), r)
        } else {
            return Err("invalid value; expected a string or boolean".to_string());
        }
    } else {
        return Err("expected a string or boolean value".to_string());
    };

    let rest = rest.trim_start();
    if !rest.is_empty() && !rest.starts_with('#') {
        return Err("unexpected trailing characters after value".to_string());
    }
    Ok((key, val))
}

fn parse_literal_string(s: &str) -> Result<(String, &str), String> {
    let inner = &s[1..];
    let Some(end) = inner.find('\'') else {
        return Err("unterminated single-quoted string".to_string());
    };
    Ok((inner[..end].to_string(), &inner[end + 1..]))
}

fn parse_basic_string(s: &str) -> Result<(String, &str), String> {
    let mut out = String::new();
    let mut chars = s[1..].char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Ok((out, &s[1 + i + 1..])),
            '\\' => {
                let Some((_, esc)) = chars.next() else {
                    return Err("unterminated escape sequence in string".to_string());
                };
                match esc {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    'b' => out.push('\u{0008}'),
                    'f' => out.push('\u{000c}'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    'u' => out.push(parse_unicode_escape(&mut chars, 4)?),
                    'U' => out.push(parse_unicode_escape(&mut chars, 8)?),
                    other => return Err(format!("unknown escape sequence \\{other}")),
                }
            }
            c => out.push(c),
        }
    }
    Err("unterminated double-quoted string".to_string())
}

fn parse_unicode_escape(
    chars: &mut std::str::CharIndices<'_>,
    digits: usize,
) -> Result<char, String> {
    let mut hex = String::with_capacity(digits);
    for _ in 0..digits {
        let Some((_, c)) = chars.next() else {
            return Err("incomplete unicode escape in string".to_string());
        };
        hex.push(c);
    }
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("invalid hex in unicode escape: {hex}"));
    }
    let code = u32::from_str_radix(&hex, 16)
        .map_err(|_| format!("invalid hex in unicode escape: {hex}"))?;
    char::from_u32(code).ok_or_else(|| format!("invalid unicode scalar value U+{code:04X}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "layerlock-config-test-{label}-{}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn durations() {
        let ok = [
            ("0", Duration::ZERO),
            ("5s", Duration::from_secs(5)),
            ("500ms", Duration::from_millis(500)),
            ("1.5s", Duration::from_millis(1500)),
            ("1m30s", Duration::from_secs(90)),
            ("2h", Duration::from_secs(7200)),
            ("100us", Duration::from_micros(100)),
            ("100µs", Duration::from_micros(100)),
            ("+3s", Duration::from_secs(3)),
        ];
        for (s, want) in ok {
            let got = parse_duration(s).unwrap_or_else(|| panic!("{s} didn't parse"));
            assert!(
                got.abs_diff(want) < Duration::from_nanos(10),
                "{s}: {got:?}"
            );
        }
        for s in ["", "5", "s", "-5s", "5x", "1..5s", "5 s"] {
            assert_eq!(parse_duration(s), None, "{s}");
        }
    }

    #[test]
    fn search_path_ordering_and_dedup() {
        let paths = search_paths_from(
            Some(OsStr::new("/home/u/.custom")),
            Some(OsStr::new("/home/u")),
            Some(OsStr::new("/etc/xdg:/etc:/etc/xdg")),
        );
        assert_eq!(
            paths,
            vec![
                PathBuf::from("/home/u/.custom/layerlock/config.toml"),
                PathBuf::from("/etc/layerlock.toml"),
                PathBuf::from("/etc/layerlock/config.toml"),
                PathBuf::from("/etc/xdg/layerlock/config.toml"),
            ]
        );

        let fallback = search_paths_from(None, Some(OsStr::new("/home/u")), None);
        assert_eq!(
            fallback,
            vec![
                PathBuf::from("/home/u/.config/layerlock/config.toml"),
                PathBuf::from("/etc/layerlock.toml"),
                PathBuf::from("/etc/layerlock/config.toml"),
                PathBuf::from("/etc/xdg/layerlock/config.toml"),
            ]
        );

        let empty_env = search_paths_from(
            Some(OsStr::new("")),
            Some(OsStr::new("")),
            Some(OsStr::new("")),
        );
        assert_eq!(
            empty_env,
            vec![
                PathBuf::from("/etc/layerlock.toml"),
                PathBuf::from("/etc/layerlock/config.toml"),
                PathBuf::from("/etc/xdg/layerlock/config.toml"),
            ]
        );
    }

    #[test]
    fn load_from_paths_first_existing_wins() {
        let dir = temp_dir("first-wins");
        let missing = dir.join("missing.toml");
        let first = dir.join("first.toml");
        let second = dir.join("second.toml");
        std::fs::write(&first, "api_key = \"first-secret\"\n").unwrap();
        std::fs::write(&second, "api_key = \"second-secret\"\n").unwrap();

        let cfg = load_from_paths(&[missing, first.clone(), second]).unwrap();
        assert_eq!(cfg.source.as_deref(), Some(first.as_path()));
        assert_eq!(cfg.instances.len(), 1);
        assert_eq!(cfg.instances[0].id, "default");
        assert_eq!(cfg.instances[0].url, DEFAULT_URL);
        assert_eq!(
            cfg.instances[0].api_key.as_ref().unwrap().value,
            "first-secret"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn load_from_paths_none_existing_returns_default() {
        let dir = temp_dir("none");
        let cfg = load_from_paths(&[dir.join("a.toml"), dir.join("b.toml")]).unwrap();
        assert_eq!(cfg, Config::default());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn load_from_paths_unreadable_file_errors() {
        use std::os::unix::fs::PermissionsExt;
        // Root bypasses mode 000 reads; skip in root containers.
        let uid = std::fs::metadata("/proc/self")
            .map(|_| unsafe_uid_check())
            .unwrap_or(1000);
        if uid == 0 {
            return;
        }
        let dir = temp_dir("perm");
        let locked = dir.join("locked.toml");
        std::fs::write(&locked, "api_key = \"x\"\n").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();

        let err = load_from_paths(std::slice::from_ref(&locked)).unwrap_err();
        assert!(matches!(err, ConfigError::Io { .. }), "{err:?}");

        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o600)).ok();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    fn unsafe_uid_check() -> u32 {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata("/proc/self")
            .map(|m| m.uid())
            .unwrap_or(1000)
    }

    #[test]
    fn parse_flat_config_with_comments_and_escapes() {
        let path = Path::new("/etc/layerlock.toml");
        let input = "\u{feff}# top comment\n\
            url = 'http://127.0.0.1:7125/' # inline\r\n\
            api_key = \"sec\\\"ret\\u0021\\U0000003F\" # another\n\
            timeout = \"1m30s\"\n\
            fail_open = true\n";
        let cfg = parse(input, path).unwrap();
        assert_eq!(cfg.source.as_deref(), Some(path));
        assert_eq!(cfg.timeout, Some(Duration::from_secs(90)));
        assert_eq!(cfg.fail_open, Some(true));
        assert_eq!(cfg.instances.len(), 1);
        assert_eq!(cfg.instances[0].id, "default");
        assert_eq!(cfg.instances[0].url, "http://127.0.0.1:7125/");
        assert!(cfg.instances[0].url_explicit);
        let key = cfg.instances[0].api_key.as_ref().unwrap();
        assert_eq!(key.value, "sec\"ret!?");
        assert_eq!(key.source, ApiKeySource::File(path.to_path_buf()));
        assert!(!format!("{key:?}").contains("sec\"ret!?"));
    }

    #[test]
    fn parse_api_key_file_relative_and_absolute() {
        let dir = temp_dir("keyfile");
        let cfg_path = dir.join("config.toml");
        let rel_key = dir.join("secret.key");
        let abs_key = dir.join("abs.key");
        std::fs::write(&rel_key, "  rel-key-value \n").unwrap();
        std::fs::write(&abs_key, "abs-key-value\n").unwrap();

        let input = format!(
            "api_key_file = \"secret.key\"\n\
             [printers.voron]\n\
             url = \"http://localhost:7126\"\n\
             api_key_file = \"{}\"\n",
            abs_key.display()
        );
        let cfg = parse(&input, &cfg_path).unwrap();
        assert_eq!(cfg.instances.len(), 2);
        assert_eq!(cfg.instances[0].id, "default");
        assert!(!cfg.instances[0].url_explicit);
        assert!(cfg.instances[1].url_explicit);
        assert_eq!(
            cfg.instances[0].api_key.as_ref().unwrap().value,
            "rel-key-value"
        );
        assert_eq!(
            cfg.instances[0].api_key.as_ref().unwrap().source,
            ApiKeySource::File(rel_key)
        );
        assert_eq!(cfg.instances[1].id, "voron");
        assert_eq!(
            cfg.instances[1].api_key.as_ref().unwrap().value,
            "abs-key-value"
        );
        assert_eq!(
            cfg.instances[1].api_key.as_ref().unwrap().source,
            ApiKeySource::File(abs_key)
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn empty_key_file_fails() {
        let dir = temp_dir("empty-keyfile");
        let cfg_path = dir.join("config.toml");
        let key_path = dir.join("empty.key");
        std::fs::write(&key_path, "   \n\t\n").unwrap();

        let err = parse("api_key_file = \"empty.key\"\n", &cfg_path).unwrap_err();
        assert!(matches!(err, ConfigError::EmptyKeyFile { .. }), "{err:?}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn missing_and_multiline_key_file_fail() {
        let dir = temp_dir("bad-keyfile");
        let cfg_path = dir.join("config.toml");

        let err = parse("api_key_file = \"missing.key\"\n", &cfg_path).unwrap_err();
        assert!(matches!(err, ConfigError::Io { .. }), "{err:?}");

        let multi_path = dir.join("multi.key");
        std::fs::write(&multi_path, "line1\nline2\n").unwrap();
        let err = parse("api_key_file = \"multi.key\"\n", &cfg_path).unwrap_err();
        assert!(matches!(err, ConfigError::InvalidKeyFile { .. }), "{err:?}");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn parse_named_printers_only_and_quoted_id() {
        let path = Path::new("/etc/layerlock.toml");
        let input = "\
            timeout = \"2s\"\n\
            fail_open = false\n\
            [printers.v2]\n\
            url = \"http://localhost:7125\"\n\
            api_key = \"k1\"\n\
            [printers.'mini.1']\n\
            url = \"http://localhost:7126\"\n";
        let cfg = parse(input, path).unwrap();
        assert_eq!(cfg.fail_open, Some(false));
        assert_eq!(cfg.instances.len(), 2);
        assert_eq!(cfg.instances[0].id, "v2");
        assert_eq!(cfg.instances[1].id, "mini.1");
        assert!(cfg.instances[1].api_key.is_none());
    }

    #[test]
    fn parse_printers_default_without_url_uses_default_url() {
        let path = Path::new("/etc/layerlock.toml");
        let input = "[printers.default]\napi_key = \"k0\"\n";
        let cfg = parse(input, path).unwrap();
        assert_eq!(cfg.instances.len(), 1);
        assert_eq!(cfg.instances[0].id, "default");
        assert_eq!(cfg.instances[0].url, DEFAULT_URL);
        assert!(!cfg.instances[0].url_explicit);
        assert_eq!(cfg.instances[0].api_key.as_ref().unwrap().value, "k0");
    }

    #[test]
    fn parse_validation_errors() {
        let path = Path::new("/etc/layerlock.toml");
        let bad = [
            ("unknown = \"x\"\n", 1, "unknown key"),
            ("fail_open = \"true\"\n", 1, "boolean"),
            ("timeout = \"bad\"\n", 1, "invalid timeout"),
            ("api_key = \"\"\n", 1, "cannot be empty"),
            ("api_key = \"   \"\n", 1, "cannot be empty"),
            ("api_key = \"abc\\ndef\"\n", 1, "control characters"),
            ("api_key = \"\\u+041\"\n", 1, "invalid hex"),
            ("api_key = \"unterminated\n", 1, "unterminated"),
            ("api_key = 'unterminated\n", 1, "unterminated"),
            ("api_key = \"ok\" garbage\n", 1, "unexpected trailing"),
            ("url = \"\"\n", 1, "cannot be empty"),
            ("url = \"   \"\n", 1, "cannot be empty"),
            ("url = \"http://x\\ny\"\n", 1, "control characters"),
            ("api_key_file = \"   \"\n", 1, "cannot be empty"),
            ("api_key_file = \"a\\nb\"\n", 1, "control characters"),
            ("api_key = \"a\"\napi_key = \"b\"\n", 2, "duplicate key"),
            (
                "api_key = \"a\"\napi_key_file = \"b\"\n",
                2,
                "cannot both be set",
            ),
            ("[[printers]]\nurl = \"http://x\"\n", 1, "[[printers]]"),
            ("[other]\nurl = \"http://x\"\n", 1, "unknown section"),
            (
                "[printers.\"  \"]\nurl = \"http://x\"\n",
                1,
                "cannot be empty",
            ),
            (
                "[printers.\"a\\nb\"]\nurl = \"http://x\"\n",
                1,
                "control characters",
            ),
            ("[printers.a\n", 1, "closing ']'"),
            (
                "[printers.a]\nurl = \"http://1\"\n[printers.a]\nurl = \"http://2\"\n",
                3,
                "duplicate [printers.a]",
            ),
            (
                "api_key = \"top\"\n[printers.default]\napi_key = \"sub\"\n",
                2,
                "cannot define [printers.default]",
            ),
            (
                "[printers.v2]\napi_key = \"k\"\n",
                1,
                "missing required key \"url\"",
            ),
            ("[printers.v2]\nfoo = \"bar\"\n", 2, "unknown key"),
            (
                "[printers.v2]\nurl = \"http://1\"\nurl = \"http://2\"\n",
                3,
                "duplicate key",
            ),
            (
                "[printers.v2]\nurl = \"http://1\"\napi_key = \"a\"\napi_key_file = \"b\"\n",
                4,
                "cannot both be set",
            ),
        ];
        for (input, want_line, want_substr) in bad {
            let err = parse(input, path).unwrap_err();
            let msg = err.to_string();
            assert!(
                msg.contains(&format!(":{want_line}:")) && msg.contains(want_substr),
                "input={input:?}, got={msg:?}"
            );
        }
    }
}
