//! A single release lookup, only in response to a click. No installer or automatic refresh.

use std::{env, time::Duration};

use serde::Deserialize;

const LATEST: &str = "https://api.github.com/repos/kingpinisroot/stoop/releases/latest";
const RELEASES: &str = "https://github.com/kingpinisroot/stoop/releases/tag/";
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct Release {
    pub tag_name: String,
    pub html_url: String,
}

pub type Outcome = Result<Option<Release>, String>;

pub fn check() -> Outcome {
    let url = env::var("STOOP_UPDATE_URL").unwrap_or_else(|_| LATEST.into());
    lookup(&url, Duration::from_secs(8))
}

fn lookup(url: &str, timeout: Duration) -> Outcome {
    let config = ureq::Agent::config_builder()
        .user_agent(concat!("stoop-ui/", env!("CARGO_PKG_VERSION")))
        .timeout_global(Some(timeout))
        .timeout_connect(Some(timeout.min(Duration::from_secs(4))))
        .timeout_per_read(Some(timeout))
        .max_redirects(0)
        .http_status_as_error(false)
        .build();
    let mut response =
        ureq::Agent::from(config).get(url).call().map_err(|e| format!("Cannot reach the release service. Check your connection ({e})."))?;
    if response.status().as_u16() != 200 {
        return Err(format!("Release check failed (HTTP {}).", response.status().as_u16()));
    }
    let bytes = response
        .body_mut()
        .with_config()
        .limit(64 * 1024)
        .read_to_vec()
        .map_err(|e| format!("Cannot read release information (64 KiB limit): {e}"))?;
    let release: Release = serde_json::from_slice(&bytes).map_err(|_| "Invalid release information.")?;
    if release.html_url.strip_prefix(RELEASES) != Some(&release.tag_name) {
        return Err("Unexpected GitHub release link.".into());
    }
    let tag = release.tag_name.strip_prefix('v').unwrap_or(&release.tag_name);
    let latest = version(tag).ok_or("Invalid release version.")?;
    let current = version(CURRENT).ok_or("Unknown installed version.")?;
    // The latest endpoint is for stable releases. Do not offer a preview to stable users.
    Ok((latest > current && (latest.stable || !current.stable)).then_some(release))
}

// Numeric identifiers compare by digit count first, with no machine integer size limit.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Identifier<'a> {
    Number(usize, &'a str),
    Text(&'a str),
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Version<'a> {
    core: [Identifier<'a>; 3],
    stable: bool,
    preview: Vec<Identifier<'a>>,
}

fn version(input: &str) -> Option<Version<'_>> {
    fn valid(s: &str) -> bool {
        !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    }
    fn number(s: &str) -> Option<Identifier<'_>> {
        (valid(s) && s.bytes().all(|b| b.is_ascii_digit()) && (s == "0" || !s.starts_with('0'))).then_some(Identifier::Number(s.len(), s))
    }
    let base = match input.split_once('+') {
        Some((base, build)) if build.split('.').all(valid) => base,
        Some(_) => return None,
        None => input,
    };
    let (core, preview) = base.split_once('-').map_or((base, None), |(a, b)| (a, Some(b)));
    let mut fields = core.split('.');
    let core = [number(fields.next()?)?, number(fields.next()?)?, number(fields.next()?)?];
    if fields.next().is_some() {
        return None;
    }
    let mut parts = Vec::new();
    if let Some(preview) = preview {
        for id in preview.split('.') {
            parts.push(if valid(id) && id.bytes().any(|b| !b.is_ascii_digit()) { Identifier::Text(id) } else { number(id)? });
        }
    }
    Some(Version { core, stable: preview.is_none(), preview: parts })
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::models::{VAD, tests::Server};

    fn response(body: Vec<u8>) -> Outcome {
        let server = Server::start(vec![("latest", body)]);
        let url = server.serve(VAD.part(), "latest", b"").url;
        let result = lookup(&url, Duration::from_secs(2));
        assert_eq!(server.asked(), [("latest".into(), 0)]);
        result
    }

    pub fn json(tag: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({"tag_name": tag, "html_url": format!("{RELEASES}{tag}")})).unwrap()
    }

    #[test]
    fn only_a_newer_stable_release_is_offered() {
        for tag in [format!("v{CURRENT}"), "v0.0.1".into(), "v99.0.0-rc.3".into(), format!("{CURRENT}+build.01")] {
            assert_eq!(response(json(&tag)), Ok(None), "{tag}");
        }
        let release = response(json("v100.10.0")).unwrap().unwrap();
        assert_eq!(release.tag_name, "v100.10.0");
        assert_eq!(release.html_url, format!("{RELEASES}v100.10.0"));
    }

    #[test]
    fn semver_precedence_and_invalid_versions() {
        let ordered = [
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-alpha.beta",
            "1.0.0-beta",
            "1.0.0-beta.2",
            "1.0.0-beta.11",
            "1.0.0-rc.1",
            "1.0.0",
            "1.0.1",
            "1.2.0",
            "1.10.0",
            "2.0.0",
        ];
        for pair in ordered.windows(2) {
            assert!(version(pair[0]).unwrap() < version(pair[1]).unwrap());
        }
        assert_eq!(version("1.0.0+build.123"), version("1.0.0"));
        for tag in ["", "1.2", "01.2.3", "1.2.3.4", "1.0.0-01", "1.0.0+", "1.0.0-a..b", "1.0.0+1+2", "1.0.0/../"] {
            assert!(version(tag).is_none(), "{tag}");
        }
    }

    #[test]
    fn malformed_oversized_and_foreign_answers_are_errors() {
        for body in [b"oops".to_vec(), b"{}".to_vec(), json("v1.2"), json("v1.2.3/../../other")] {
            assert!(response(body).is_err());
        }
        for link in [
            "https://github.com.evil.example/kingpinisroot/stoop/releases/tag/v2.0.0",
            "https://github.com/kingpinisroot/stoop-fork/releases/tag/v2.0.0",
            "https://github.com/kingpinisroot/stoop/releases/tag/v1.0.0",
            "http://github.com/kingpinisroot/stoop/releases/tag/v2.0.0",
        ] {
            let body = serde_json::to_vec(&serde_json::json!({"tag_name": "v2.0.0", "html_url": link})).unwrap();
            assert!(response(body).unwrap_err().contains("link"));
        }
        let mut body = json("v20.0.0");
        body.resize(65536, b' ');
        assert!(response(body.clone()).is_ok());
        body.push(b' ');
        assert!(response(body).unwrap_err().contains("64 KiB"));
    }

    #[test]
    fn http_errors_and_a_silent_server_are_reported() {
        let server = Server::start(vec![]);
        let url = server.serve(VAD.part(), "missing", b"").url;
        assert!(lookup(&url, Duration::from_secs(2)).unwrap_err().contains("HTTP 404"));
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/latest", silent.local_addr().unwrap());
        let start = std::time::Instant::now();
        assert!(lookup(&url, Duration::from_millis(150)).unwrap_err().contains("connection"));
        assert!(start.elapsed() < Duration::from_secs(2));
        drop(silent);
        assert!(lookup(&url, Duration::from_secs(1)).is_err());
    }
}
