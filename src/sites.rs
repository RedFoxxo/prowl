//! Which sites the browser may open. Local hosts and the configured ones are always
//! allowed; any other site only after `grant_site`, for this session. A site covers itself
//! and its subdomains: "google.com" covers "accounts.google.com". Ports and schemes do not
//! matter.

use url::Url;

/// Why a page may not load; `host` is set when granting that host would allow it.
#[derive(Debug, Clone, PartialEq)]
pub struct Refusal {
    pub host: Option<String>,
    pub reason: String,
}

pub fn is_local_host(host: &str) -> bool {
    host == "localhost"
        || host.ends_with(".localhost")
        || host == "::1"
        || host == "0.0.0.0"
        || is_loopback_v4(host)
}

/// `127.x.y.z` written out, as the TypeScript build's /^127(\.\d{1,3}){3}$/.
fn is_loopback_v4(host: &str) -> bool {
    let parts: Vec<&str> = host.split('.').collect();
    parts.len() == 4
        && parts[0] == "127"
        && parts[1..]
            .iter()
            .all(|p| (1..=3).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()))
}

/// A URL's host without IPv6 brackets or a trailing dot, lower case.
pub fn host_of(url: &Url) -> String {
    let host = url.host_str().unwrap_or("");
    let host = host.strip_prefix('[').unwrap_or(host);
    let host = host.strip_suffix(']').unwrap_or(host);
    host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase()
}

/// Whether `text` starts with a scheme and `//`, as /^[a-z][a-z0-9+.-]*:\/\//i.
pub fn has_scheme(text: &str) -> bool {
    let Some((scheme, rest)) = text.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
        && rest.starts_with("//")
}

/// "https://GitHub.com/x", "github.com", "*.github.com" or "github.com:443" → "github.com";
/// None when it is not a site.
pub fn normalize_site(input: &str) -> Option<String> {
    let lower = input.trim().to_lowercase();
    let mut text = lower.strip_prefix("*.").unwrap_or(&lower).to_string();
    if text.is_empty() {
        return None;
    }
    if !has_scheme(&text) {
        text = format!("http://{text}");
    }
    let url = Url::parse(&text).ok()?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return None;
    }
    Some(host_of(&url)).filter(|h| !h.is_empty())
}

/// A site that grants and PROWL_ALLOW accept: the site normalized, or why not.
pub fn accepted_site(input: &str) -> Result<String, String> {
    let Some(site) = normalize_site(input) else {
        return Err(format!(
            "\"{input}\" is not a site (use a host such as example.com or a URL)"
        ));
    };
    // A site is one site, not a whole top-level domain such as "com".
    if !is_local_host(&site) && !site.contains('.') && !site.contains(':') {
        return Err(format!(
            "\"{site}\" is a whole top-level domain; name one site, such as example.{site}"
        ));
    }
    Ok(site)
}

pub struct Sites {
    always: Vec<String>,
    /// PROWL_ALLOW entries that are not sites, with why; they allow nothing.
    dropped: Vec<String>,
    granted: Vec<String>,
}

impl Sites {
    pub fn new(always: &[String]) -> Self {
        let mut sites = Sites {
            always: Vec::new(),
            dropped: Vec::new(),
            granted: Vec::new(),
        };
        for input in always {
            match accepted_site(input) {
                Ok(site) => sites.always.push(site),
                Err(why) => sites.dropped.push(why),
            }
        }
        sites
    }

    /// Grants a site for this session; the site normalized, or why not.
    pub fn grant(&mut self, input: &str) -> Result<String, String> {
        let site = accepted_site(input)?;
        if !self.granted.contains(&site) {
            self.granted.push(site.clone());
        }
        Ok(site)
    }

    pub fn granted(&self) -> &[String] {
        &self.granted
    }

    pub fn always(&self) -> &[String] {
        &self.always
    }

    /// Why each PROWL_ALLOW entry that is not a site was left out.
    pub fn dropped(&self) -> &[String] {
        &self.dropped
    }

    /// May a page be loaded from this URL?
    pub fn check(&self, url: &str) -> Result<(), Refusal> {
        // Pages a browser shows without loading anything from a site.
        if url == "about:blank" || url == "about:srcdoc" {
            return Ok(());
        }
        let refuse = |reason: String| Refusal { host: None, reason };
        let Ok(parsed) = Url::parse(url) else {
            return Err(refuse(format!("not a URL: {url}")));
        };
        if parsed.scheme() != "http" && parsed.scheme() != "https" {
            return Err(refuse(format!("{}: pages are not opened", parsed.scheme())));
        }
        let host = host_of(&parsed);
        if is_local_host(&host) {
            return Ok(());
        }
        let covers = |site: &String| host == *site || host.ends_with(&format!(".{site}"));
        if self.always.iter().any(covers) || self.granted.iter().any(covers) {
            return Ok(());
        }
        Err(Refusal {
            reason: format!("{host} is not allowed yet"),
            host: Some(host),
        })
    }

    pub fn allows(&self, url: &str) -> bool {
        self.check(url).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_local_hosts_on_any_port_without_a_grant() {
        let sites = Sites::new(&[]);
        for url in [
            "http://localhost:4200/",
            "http://127.0.0.1:7001/x",
            "http://[::1]:3000/",
            "http://app.localhost/",
            "about:blank",
        ] {
            assert!(sites.allows(url), "{url}");
        }
    }

    #[test]
    fn blocks_other_sites_until_granted_then_allows_them_and_their_subdomains_only() {
        let mut sites = Sites::new(&[]);
        let refused = sites.check("https://github.com/x").unwrap_err();
        assert_eq!(refused.host.as_deref(), Some("github.com"));
        assert_eq!(refused.reason, "github.com is not allowed yet");
        assert_eq!(
            sites.grant("https://GitHub.com/RedFoxxo").unwrap(),
            "github.com"
        );
        assert!(sites.allows("https://github.com/x"));
        assert!(sites.allows("http://gist.github.com/"));
        assert!(!sites.allows("https://notgithub.com/"));
        assert!(!sites.allows("https://github.com.evil.io/"));
    }

    #[test]
    fn never_opens_non_web_pages() {
        let sites = Sites::new(&["example.com".into()]);
        for url in [
            "file:///etc/passwd",
            "data:text/html,hi",
            "chrome://settings",
            "javascript:alert(1)",
        ] {
            assert!(!sites.allows(url), "{url}");
        }
        assert_eq!(
            sites.check("file:///etc/passwd").unwrap_err().reason,
            "file: pages are not opened"
        );
    }

    #[test]
    fn refuses_to_grant_a_whole_top_level_domain_or_something_that_is_not_a_site() {
        let mut sites = Sites::new(&[]);
        assert!(sites.grant("com").is_err());
        assert!(sites.grant("*.com").is_err());
        assert!(sites.grant("file:///tmp").is_err());
        assert!(sites.granted().is_empty());
    }

    #[test]
    fn leaves_out_allowed_entries_that_are_not_one_site_and_says_so() {
        let sites = Sites::new(&["com".into(), "ftp://x.test".into(), "ok.example.com".into()]);
        assert_eq!(sites.always(), ["ok.example.com"]);
        assert_eq!(sites.dropped().len(), 2, "{:?}", sites.dropped());
        assert!(sites.dropped()[0].contains("top-level domain"));
        assert!(!sites.allows("https://anything.com/"));
    }

    #[test]
    fn reads_hosts_the_way_a_browser_does() {
        let sites = Sites::new(&[]);
        for url in [
            "http://127.1/",
            "http://0x7f.1/",
            "http://localhost./",
            "http://LOCALHOST:3000/",
            "http://[::1]/",
        ] {
            assert!(sites.allows(url), "{url}");
        }
        // Not local, so not open: a refusal is the safe side. Chrome writes the first as [::ffff:7f00:1].
        for url in [
            "http://[::ffff:127.0.0.1]/",
            "http://[::]/",
            "http://localhost@evil.com/",
            "http://evil.com\\@localhost/",
            "http://xn--e1afmkfd.xn--p1ai/",
        ] {
            assert!(!sites.allows(url), "{url}");
        }
    }

    #[test]
    fn normalizes_always_allowed_sites() {
        let sites = Sites::new(&[
            "staging.example.com".into(),
            "https://dev.example.org:8443".into(),
        ]);
        assert!(sites.allows("https://staging.example.com/login"));
        assert!(sites.allows("https://dev.example.org/"));
        assert!(!sites.allows("https://example.com/"));
        assert_eq!(
            normalize_site("*.example.com").as_deref(),
            Some("example.com")
        );
    }
}
