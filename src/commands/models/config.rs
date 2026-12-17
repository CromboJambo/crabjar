//! Endpoint config loading and merging for `crabjar models`.

use super::types::EndpointConfig;
use super::types::ModelsFile;

/// Default config path: `$CRABJAR_MODELS_CONFIG` or `~/.config/crabjar/models.toml`.
pub fn default_config_path() -> Option<std::path::PathBuf> {
    let from_env = std::env::var("CRABJAR_MODELS_CONFIG")
        .ok()
        .filter(|p| !p.is_empty())
        .map(std::path::PathBuf::from);
    from_env.or_else(|| dirs::config_dir().map(|d| d.join("crabjar").join("models.toml")))
}

/// Load endpoints from the config file (missing file is not an error).
pub fn load_config_endpoints(config_arg: Option<&str>) -> (Vec<EndpointConfig>, Option<String>) {
    let path = match config_arg
        .map(std::path::PathBuf::from)
        .or_else(default_config_path)
    {
        Some(p) => p,
        None => return (Vec::new(), Some("no config dir resolvable".into())),
    };
    let content = match std::fs::read_to_string(&path) {
        Ok(c) => c,
        Err(_) => return (Vec::new(), None), // missing config: fine, flags may supply endpoints
    };
    match toml::from_str::<ModelsFile>(&content) {
        Ok(file) => {
            let count = file.endpoint.len();
            (
                file.endpoint,
                Some(format!(
                    "loaded {} endpoint(s) from {}",
                    count,
                    path.display()
                )),
            )
        }
        Err(e) => (
            Vec::new(),
            Some(format!("failed to parse {}: {}", path.display(), e)),
        ),
    }
}

/// Derive a display name from a bare URL (`http://ftw3:8090` → `ftw3:8090`).
pub fn name_from_url(url: &str) -> String {
    let without_scheme = url.split("://").nth(1).unwrap_or(url);
    without_scheme.trim_end_matches('/').to_string()
}

/// Merge config-file endpoints with `--endpoint` URL flags, deduping by URL.
pub fn merge_endpoints(
    config_eps: Vec<EndpointConfig>,
    flag_urls: &[String],
) -> Vec<EndpointConfig> {
    let mut merged = config_eps;
    for url in flag_urls {
        let trimmed = url.trim_end_matches('/');
        if merged
            .iter()
            .any(|e| e.url.trim_end_matches('/') == trimmed)
        {
            continue;
        }
        merged.push(EndpointConfig {
            name: name_from_url(trimmed),
            url: trimmed.to_string(),
            api_key_env: None,
        });
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_parses_endpoint_tables() {
        let toml_src = r#"
[[endpoint]]
name = "jambo-studio"
url = "http://127.0.0.1:8888"
api_key_env = "UNSLOTH_API_KEY"

[[endpoint]]
name = "artix-box"
url = "http://artix-box:8084"
"#;
        let file: ModelsFile = toml::from_str(toml_src).unwrap();
        assert_eq!(file.endpoint.len(), 2);
        assert_eq!(
            file.endpoint[0].api_key_env.as_deref(),
            Some("UNSLOTH_API_KEY")
        );
        assert_eq!(file.endpoint[1].api_key_env, None);
    }

    #[test]
    fn name_from_url_strips_scheme_and_trailing_slash() {
        assert_eq!(name_from_url("http://ftw3:8090/"), "ftw3:8090");
        assert_eq!(name_from_url("https://example.com"), "example.com");
    }

    #[test]
    fn merge_endpoints_dedupes_by_url() {
        let config_eps = vec![EndpointConfig {
            name: "cfg".into(),
            url: "http://a:1".into(),
            api_key_env: None,
        }];
        let merged = merge_endpoints(
            config_eps,
            &["http://a:1/".to_string(), "http://b:2".to_string()],
        );
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[1].name, "b:2");
    }
}
