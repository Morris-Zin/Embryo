//! Offline sub-resource loading: `data:` URLs and a local asset directory.
//! The desktop integration would fetch these through the signed-in ErpClient.

use std::path::Path;

pub const BASE_URL: &str = "http://erp.invalid/";

pub fn load(url: &str, assets: &Path) -> Option<Vec<u8>> {
    if url.starts_with("data:") {
        let parsed = data_url::DataUrl::process(url).ok()?;
        return parsed.decode_to_vec().ok().map(|(body, _)| body);
    }
    let path = url.strip_prefix(BASE_URL).unwrap_or(url);
    let path = path.trim_start_matches('/').split(['?', '#']).next()?;
    if assets.as_os_str().is_empty() || path.contains("..") || path.contains(':') {
        return None;
    }
    std::fs::read(assets.join(path)).ok()
}
