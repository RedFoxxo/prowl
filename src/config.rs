//! Settings from the environment: PROWL_ALLOW, PROWL_HEADED, PROWL_PROFILE_DIR,
//! PROWL_DOWNLOADS_DIR, PROWL_UPLOAD_DIR, and PROWL_HOME for the defaults of the two folders.

use std::path::PathBuf;

pub struct Config {
    /// Browser profile kept between sessions (logins, cookies).
    pub profile_dir: PathBuf,
    /// Where downloaded files are saved.
    pub downloads_dir: PathBuf,
    /// The only folder `upload` may take files from; None means the working directory.
    pub upload_dir: Option<PathBuf>,
    /// Start with the browser window shown instead of hidden.
    pub headed: bool,
    /// Sites always allowed besides local hosts, e.g. a dev or staging server.
    pub allow: Vec<String>,
}

impl Config {
    pub fn load(var: impl Fn(&str) -> Option<String>, home: PathBuf) -> Config {
        let set = |name: &str| {
            var(name)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let headed = set("PROWL_HEADED")
            .is_some_and(|v| ["1", "true", "yes", "on"].contains(&v.to_lowercase().as_str()));
        Config {
            profile_dir: set("PROWL_PROFILE_DIR")
                .map_or_else(|| home.join("profile"), PathBuf::from),
            downloads_dir: set("PROWL_DOWNLOADS_DIR")
                .map_or_else(|| home.join("downloads"), PathBuf::from),
            upload_dir: set("PROWL_UPLOAD_DIR").map(PathBuf::from),
            headed,
            allow: var("PROWL_ALLOW")
                .unwrap_or_default()
                .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_allowed_sites_and_the_folders() {
        let env = |name: &str| match name {
            "PROWL_ALLOW" => Some("staging.example.com, https://dev.example.org:8443;".into()),
            "PROWL_HEADED" => Some(" Yes ".into()),
            "PROWL_DOWNLOADS_DIR" => Some("  ".into()),
            "PROWL_UPLOAD_DIR" => Some(" /srv/files ".into()),
            _ => None,
        };
        let config = Config::load(env, PathBuf::from("/h"));
        assert_eq!(
            config.allow,
            ["staging.example.com", "https://dev.example.org:8443"]
        );
        assert!(config.headed);
        assert_eq!(config.profile_dir, PathBuf::from("/h/profile"));
        assert_eq!(config.downloads_dir, PathBuf::from("/h/downloads"));
        assert_eq!(config.upload_dir, Some(PathBuf::from("/srv/files")));
    }
}
