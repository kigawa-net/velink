//! Address-bar input handling.
//!
//! The shell has no permanent toolbar, so every navigation starts from the
//! command palette's URL mode. This module keeps the URL rules independent of
//! the UI so they can be tested without a window.

use serde::{Deserialize, Serialize};

pub const START_URL: &str = "velink://start";

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchEngine {
    #[default]
    DuckDuckGo,
    Google,
    Bing,
}

impl SearchEngine {
    pub fn label(self) -> &'static str {
        match self {
            Self::DuckDuckGo => "DuckDuckGo",
            Self::Google => "Google",
            Self::Bing => "Bing",
        }
    }

    fn base_url(self) -> &'static str {
        match self {
            Self::DuckDuckGo => "https://duckduckgo.com/?q=",
            Self::Google => "https://www.google.com/search?q=",
            Self::Bing => "https://www.bing.com/search?q=",
        }
    }

    pub fn search_url(self, query: &str) -> String {
        format!("{}{}", self.base_url(), encode_query(query))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NavError {
    Empty,
    InvalidCharacters,
    UnsupportedScheme,
    MissingHost,
}

impl std::fmt::Display for NavError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::Empty => "URL is empty",
            Self::InvalidCharacters => "URL contains invalid characters",
            Self::UnsupportedScheme => "only http, https and velink://start are supported",
            Self::MissingHost => "URL has no host",
        };
        f.write_str(message)
    }
}

/// Normalize user input into an absolute URL.
///
/// Scheme-less input is treated as HTTPS. Input containing whitespace is
/// treated as a web search query. The internal `velink:` scheme is restricted
/// to the start page so a page cannot impersonate shell UI.
#[cfg(test)]
pub fn normalize(input: &str) -> Result<String, NavError> {
    normalize_with(input, SearchEngine::DuckDuckGo)
}

pub fn normalize_with(input: &str, engine: SearchEngine) -> Result<String, NavError> {
    let input = input.trim();
    if input.is_empty() {
        return Err(NavError::Empty);
    }
    if input.chars().any(|c| c.is_control()) {
        return Err(NavError::InvalidCharacters);
    }
    if input.chars().any(char::is_whitespace) {
        return Ok(engine.search_url(input));
    }
    if input.starts_with("velink:") {
        return if input == START_URL {
            Ok(START_URL.to_owned())
        } else {
            Err(NavError::UnsupportedScheme)
        };
    }

    let candidate = if input.contains("://") {
        input.to_owned()
    } else {
        format!("https://{input}")
    };
    let scheme_end = candidate
        .find("://")
        .expect("candidate always contains a scheme separator");
    let scheme = candidate[..scheme_end].to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(NavError::UnsupportedScheme);
    }
    let rest = &candidate[scheme_end + 3..];
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() {
        return Err(NavError::MissingHost);
    }
    Ok(candidate)
}

fn encode_query(query: &str) -> String {
    let mut encoded = String::new();
    for byte in query.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                encoded.push(*byte as char);
            }
            b' ' => encoded.push_str("%20"),
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

/// Host part of an absolute URL, without userinfo or port.
pub fn host_of(url: &str) -> Option<&str> {
    let scheme_end = url.find("://")?;
    let rest = &url[scheme_end + 3..];
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    if authority.starts_with('[') {
        let end = authority.find(']')?;
        return Some(&authority[..=end]);
    }
    Some(authority.split(':').next().unwrap_or(authority))
}

/// Title shown in the tab strip and window title.
pub fn title_for(url: &str) -> String {
    if url == START_URL {
        return "New Tab".to_owned();
    }
    host_of(url)
        .map(str::to_owned)
        .unwrap_or_else(|| url.to_owned())
}

/// Short, honest security label for the native security overlay.
pub fn security_label(url: &str) -> (&'static str, String) {
    if url == START_URL {
        return ("VELINK", "Internal start page".to_owned());
    }
    match url.split("://").next() {
        Some("https") => ("TLS UNVERIFIED", host_of(url).unwrap_or(url).to_owned()),
        Some("http") => ("NOT SECURE", host_of(url).unwrap_or(url).to_owned()),
        _ => ("UNKNOWN", url.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_https_to_bare_hosts() {
        assert_eq!(
            normalize("example.com/path").unwrap(),
            "https://example.com/path"
        );
    }

    #[test]
    fn keeps_explicit_schemes() {
        assert_eq!(
            normalize("http://localhost:8080").unwrap(),
            "http://localhost:8080"
        );
    }

    #[test]
    fn accepts_only_the_internal_start_page() {
        assert_eq!(normalize(START_URL).unwrap(), START_URL);
        assert_eq!(
            normalize("velink://settings"),
            Err(NavError::UnsupportedScheme)
        );
    }

    #[test]
    fn rejects_empty_and_non_web_input() {
        assert_eq!(normalize("   "), Err(NavError::Empty));
        assert_eq!(
            normalize("file:///etc/passwd"),
            Err(NavError::UnsupportedScheme)
        );
        assert_eq!(normalize("https://"), Err(NavError::MissingHost));
        assert_eq!(
            normalize("bad\u{0000}input"),
            Err(NavError::InvalidCharacters)
        );
    }

    #[test]
    fn whitespace_input_becomes_a_search() {
        assert_eq!(
            normalize("rust async"),
            Ok("https://duckduckgo.com/?q=rust%20async".to_owned())
        );
        assert_eq!(
            normalize("日本語 検索"),
            Ok(
                "https://duckduckgo.com/?q=%E6%97%A5%E6%9C%AC%E8%AA%9E%20%E6%A4%9C%E7%B4%A2"
                    .to_owned()
            )
        );
    }

    #[test]
    fn search_engine_changes_the_target() {
        assert_eq!(
            normalize_with("a b", SearchEngine::Google),
            Ok("https://www.google.com/search?q=a%20b".to_owned())
        );
        assert_eq!(
            normalize_with("a b", SearchEngine::Bing),
            Ok("https://www.bing.com/search?q=a%20b".to_owned())
        );
    }

    #[test]
    fn extracts_hosts_for_titles() {
        assert_eq!(
            host_of("https://user@example.com:8443/a"),
            Some("example.com")
        );
        assert_eq!(host_of("https://[::1]:8443/"), Some("[::1]"));
        assert_eq!(title_for("https://example.com/a"), "example.com");
        assert_eq!(title_for(START_URL), "New Tab");
    }

    #[test]
    fn security_labels_reflect_the_scheme() {
        assert_eq!(security_label("https://example.com").0, "TLS UNVERIFIED");
        assert_eq!(security_label("http://example.com").0, "NOT SECURE");
        assert_eq!(security_label(START_URL).0, "VELINK");
    }
}
