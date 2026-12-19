use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::path::Path;

const MAX_CATALOG: usize = 2 * 1024 * 1024;

pub async fn catalog(root: &Path) -> Result<()> {
    let entries = fetch_catalog(root)?;
    for (id, version, url) in entries {
        println!("{id} {version} {url}");
    }
    Ok(())
}

pub async fn install(root: &Path, id: &str, expected: Option<&str>) -> Result<()> {
    let entries = fetch_catalog(root)?;
    let matches = entries
        .iter()
        .filter(|(entry, _, _)| entry == id)
        .collect::<Vec<_>>();
    ensure!(
        matches.len() == 1,
        "expected exactly one catalog entry for {id}"
    );
    let (_, _, url) = matches[0];
    let file = std::env::temp_dir().join(format!("navop-driver-{}.tar.gz", uuid::Uuid::new_v4()));
    download(url, &file).await?;
    let result = super::install(file.to_str().context("temporary path")?, expected);
    let _ = std::fs::remove_file(file);
    result
}

fn fetch_catalog(root: &Path) -> Result<Vec<(String, String, String)>> {
    ensure!(root.is_file(), "catalog file missing");
    let bytes = std::fs::read(root)?;
    ensure!(bytes.len() <= MAX_CATALOG, "catalog too large");
    let entries: Vec<Value> = serde_json::from_slice(&bytes)?;
    let mut result = Vec::new();
    for entry in entries {
        let id = entry["id"]
            .as_str()
            .context("catalog id required")?
            .to_string();
        let version = entry["version"]
            .as_str()
            .context("catalog version required")?
            .to_string();
        let url = entry["url"]
            .as_str()
            .context("catalog url required")?
            .to_string();
        ensure!(url.starts_with("https://"), "driver URL must use HTTPS");
        result.push((id, version, url));
    }
    Ok(result)
}

pub async fn download(url: &str, out: &Path) -> Result<()> {
    ensure!(url.starts_with("https://"), "HTTPS required");
    let config = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(3)
        .timeout_global(Some(std::time::Duration::from_secs(120)))
        .build();
    let agent = ureq::Agent::new_with_config(config);
    let body = agent
        .get(url)
        .call()?
        .into_body()
        .with_config()
        .limit(super::MAX_ARCHIVE + 1)
        .read_to_vec()?;
    ensure!(
        body.len() <= super::MAX_ARCHIVE as usize,
        "driver archive too large"
    );
    std::fs::write(out, body)?;
    Ok(())
}
