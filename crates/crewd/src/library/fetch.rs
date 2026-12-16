use std::fmt::Debug;
use std::process::{Command, Stdio};

pub const INDEX_MAX_BYTES: u64 = 1024 * 1024;
pub const FILE_MAX_BYTES: u64 = crew_library::MAX_FILE_BYTES as u64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchError {
    Offline,
    Status(u16),
    TooBig,
    Other(String),
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FetchError::Offline => write!(f, "offline"),
            FetchError::Status(code) => write!(f, "HTTP {code}"),
            FetchError::TooBig => write!(f, "too big"),
            FetchError::Other(e) => write!(f, "{e}"),
        }
    }
}

/// Blocking; crewd calls it off the async threads.
pub trait Fetcher: Send + Sync + Debug {
    fn get(&self, url: &str, accept: Option<&str>) -> Result<Vec<u8>, FetchError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibrarySource {
    /// Answers with the commit sha of `main` when asked for `application/vnd.github.sha`.
    pub commit_url: String,
    /// A file is read from `{raw_base}/{sha}/library/{path}`.
    pub raw_base: String,
}

impl Default for LibrarySource {
    fn default() -> Self {
        LibrarySource {
            commit_url: "https://api.github.com/repos/alexvcasillas/crew/commits/main".into(),
            raw_base: "https://raw.githubusercontent.com/alexvcasillas/crew".into(),
        }
    }
}

/// `http://127.0.0.1:<port>` or `http://localhost:<port>`, optionally followed by a path.
pub fn local_url(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("http://127.0.0.1:")
        .or_else(|| url.strip_prefix("http://localhost:"))
    else {
        return false;
    };
    let port = rest.split('/').next().unwrap_or_default();
    !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())
}

#[derive(Debug, Clone, Default)]
pub struct CurlFetcher;

impl Fetcher for CurlFetcher {
    fn get(&self, url: &str, accept: Option<&str>) -> Result<Vec<u8>, FetchError> {
        let max = if url.ends_with("/library/index.json") {
            INDEX_MAX_BYTES
        } else {
            FILE_MAX_BYTES
        };
        let mut cmd = Command::new("/usr/bin/curl");
        // `-q` first, so no `.curlrc` adds headers, cookies or a proxy.
        cmd.args(["-q", "--silent", "--show-error", "--max-time", "20"])
            .args(["--max-filesize", &max.to_string()])
            .args(["-A", "Crew", "--write-out", "%{http_code}"]);
        if !local_url(url) {
            cmd.args(["--proto", "=https"]);
        }
        if let Some(accept) = accept {
            cmd.args(["-H", &format!("Accept: {accept}")]);
        }
        let out = cmd
            .arg("--")
            .arg(url)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| FetchError::Other(e.to_string()))?;
        match out.status.code() {
            Some(0) => {}
            // Couldn't resolve, couldn't connect, timed out, TLS handshake.
            Some(6 | 7 | 28 | 35) => return Err(FetchError::Offline),
            Some(63) => return Err(FetchError::TooBig),
            _ => {
                return Err(FetchError::Other(
                    String::from_utf8_lossy(&out.stderr).trim().to_string(),
                ));
            }
        }
        let mut body = out.stdout;
        if body.len() < 3 {
            return Err(FetchError::Other("no status from curl".into()));
        }
        let code: u16 = String::from_utf8_lossy(&body[body.len() - 3..])
            .parse()
            .map_err(|_| FetchError::Other("no status from curl".into()))?;
        body.truncate(body.len() - 3);
        if code != 200 {
            return Err(FetchError::Status(code));
        }
        if body.len() as u64 > max {
            return Err(FetchError::TooBig);
        }
        Ok(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curl_says_offline_when_nothing_listens() {
        let got = CurlFetcher.get("http://127.0.0.1:9/library/index.json", None);
        assert_eq!(got, Err(FetchError::Offline));
    }

    #[test]
    fn only_loopback_urls_are_local() {
        assert!(local_url("http://127.0.0.1:8000/x"));
        assert!(local_url("http://localhost:8000/x"));
        assert!(!local_url("http://127.0.0.1.example.com/x"));
        assert!(!local_url("http://localhost:@example.com/x"));
        assert!(!local_url("http://127.0.0.1:80@example.com/x"));
        assert!(!local_url("https://raw.githubusercontent.com/x"));
    }
}
