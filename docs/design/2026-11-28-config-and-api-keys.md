# Configuration files, API keys, and multi-instance support

## Summary

`layerlock` now supports TOML config discovery (`src/config.rs`), `X-Api-Key` authentication with clear access-denied messages (`src/moonraker.rs`), and named printer instances (`[printers.<id>]` and `--instance <id>`). Existing `ExecCondition=/usr/local/bin/layerlock` units keep working with no flags when Moonraker needs an API key or runs multiple instances.

## Config discovery and precedence

`layerlock` checks standard user and system paths in this order:

1. `$XDG_CONFIG_HOME/layerlock/config.toml` (or `$HOME/.config/layerlock/config.toml` when `XDG_CONFIG_HOME` is unset or empty)
2. `/etc/layerlock.toml`
3. `/etc/layerlock/config.toml`
4. `<dir>/layerlock/config.toml` for each `<dir>` in `$XDG_CONFIG_DIRS` (or `/etc/xdg/layerlock/config.toml` when `XDG_CONFIG_DIRS` is unset or empty)

- **First existing file wins.** `layerlock` doesn't merge files, so a user config for another printer can't inherit a system `api_key`.
- **Missing files are skipped.** When no config file exists, `layerlock` uses a single `default` instance at `http://localhost:7125` with no API key.
- **Unreadable or invalid config files fail closed.** Even with `--fail-open`, `layerlock` exits `255` so broken permissions or typos don't hide behind a silent `401` or silent allow.
- **Precedence:** CLI flags (`--url`, `--api-key`, `--instance`, `--timeout`, `--fail-open` / `--fail-open=false`) > config file > environment variables (`MOONRAKER_URL`, `MOONRAKER_API_KEY`) > built-in defaults.

## Zero-dependency TOML subset

To keep the static musl binary under 800 KB and startup around 1 ms, `src/config.rs` parses a strict line-based subset of TOML with no extra crate dependencies. It supports comments, basic and literal strings, booleans, and `[printers.<id>]` headers.

The parser rejects unknown keys, unknown sections (including `[[printers]]`), duplicate keys or sections, and empty or control-character-containing `url`, `api_key`, `api_key_file`, or printer ID values. Setting both `api_key` and `api_key_file` in the same scope also fails. Every parse error reports `<path>:<line>`.

## Instance model

- Top-level `url`, `api_key`, and `api_key_file` define the `default` instance. Single-printer setups need one line (`api_key = "..."`) in `/etc/layerlock.toml`.
- `[printers.<id>]` sections define named instances, for example in KIAUH multi-instance setups.
- With no `--instance` flag, `layerlock` checks every configured instance. Exit codes follow this priority: `printing` (`1`) > `paused` (`2`) > error or unknown state (`255`, or `0` with `--fail-open`) > `standby` or `complete` (`0`).
- When multiple instances are configured and `--instance` isn't passed, `--url` and `--api-key` are rejected with exit `255`, and ambient `MOONRAKER_URL` and `MOONRAKER_API_KEY` don't apply.
- When a single instance is targeted (either via `--instance <id>` or because only one instance is configured), `--url` overrides its URL while keeping its configured API key, and `--api-key` overrides its key while keeping its URL. Unset fields fall back to `MOONRAKER_URL` and `MOONRAKER_API_KEY`, then built-in defaults.
- Output lines add `[<id>] ` when checking multiple instances or a non-`default` instance. A single `default` instance keeps the existing output format.

## HTTP safety and access-denied surfacing

`moonraker::Client` disables HTTP redirects (`max_redirects(0)`) so `X-Api-Key` is never forwarded to another host.

HTTP `401` and `403` map to `moonraker::Error::Unauthorized(u16)`. On stderr, `main.rs` reports either that no key was configured (pointing to `/etc/layerlock.toml`, `~/.config/layerlock/config.toml`, `--api-key`, and `$MOONRAKER_API_KEY`) or that the key from `<source>` was rejected (`<source>` is the file path, `$MOONRAKER_API_KEY`, or `--api-key`). It never prints the key itself.
