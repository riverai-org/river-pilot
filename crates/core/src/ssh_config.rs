use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use tracing::warn;

/// The concrete `Host` aliases in `~/.ssh/config` and the files it includes,
/// in file order. Patterns such as `*` or `!bastion` are not hosts and are skipped.
pub fn hosts() -> Result<Vec<String>> {
    let home = PathBuf::from(
        crate::machine::home_dir()
            .filter(|h| !h.is_empty())
            .context("HOME is not set")?,
    );
    Ok(hosts_in(&home.join(".ssh/config"), &home))
}

pub fn hosts_in(config: &Path, home: &Path) -> Vec<String> {
    let mut hosts = Vec::new();
    read(config, home, &mut Vec::new(), &mut hosts);
    hosts
}

fn read(path: &Path, home: &Path, seen: &mut Vec<PathBuf>, hosts: &mut Vec<String>) {
    let canonical = fs_err::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    if seen.contains(&canonical) {
        return;
    }
    seen.push(canonical);
    let text = match fs_err::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            warn!(error = %format!("{error:#}"), "reading ssh config");
            return;
        }
    };
    for line in text.lines() {
        let Some((keyword, arguments)) = directive(line) else {
            continue;
        };
        if keyword.eq_ignore_ascii_case("host") {
            for host in words(arguments) {
                let concrete = !host.contains(['*', '?']) && !host.starts_with('!');
                if concrete && !hosts.contains(&host) {
                    hosts.push(host);
                }
            }
        } else if keyword.eq_ignore_ascii_case("include") {
            for pattern in words(arguments) {
                for included in include_paths(&pattern, home) {
                    read(&included, home, seen, hosts);
                }
            }
        }
    }
}

fn directive(line: &str) -> Option<(&str, &str)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let end = line.find(|c: char| c.is_whitespace() || c == '=')?;
    let rest = line[end..].trim_start();
    let rest = rest.strip_prefix('=').unwrap_or(rest).trim_start();
    Some((&line[..end], rest))
}

fn words(arguments: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut rest = arguments.trim_start();
    while !rest.is_empty() {
        let (word, after) = match rest.strip_prefix('"') {
            Some(quoted) => quoted.split_once('"').unwrap_or((quoted, "")),
            None => rest.split_once(char::is_whitespace).unwrap_or((rest, "")),
        };
        words.push(word.to_owned());
        rest = after.trim_start();
    }
    words
}

fn include_paths(pattern: &str, home: &Path) -> Vec<PathBuf> {
    let expanded = match pattern.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None if Path::new(pattern).is_absolute() => PathBuf::from(pattern),
        None => home.join(".ssh").join(pattern),
    };
    let Some(pattern) = expanded.to_str() else {
        return Vec::new();
    };
    match glob::glob(pattern) {
        Ok(paths) => {
            let mut paths: Vec<PathBuf> = paths.filter_map(Result::ok).collect();
            paths.sort();
            paths
        }
        Err(error) => {
            warn!(%pattern, %error, "skipping an ssh config Include with a bad pattern");
            Vec::new()
        }
    }
}
