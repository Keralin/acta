//! Comprobar si hay una versión nueva de acta (lógica pura: sin red).
//!
//! La consulta HTTP vive en `apps/desktop/src-tauri`. Aquí solo se parsean
//! versiones, se comparan números y se valida el JSON / la URL de la release.

use serde::{Deserialize, Serialize};

/// Prefijo obligatorio de la página de la release (nada de dominios ajenos).
pub const RELEASE_URL_PREFIX: &str = "https://github.com/edunavajas/acta/";

/// Endpoint por defecto (solo GET; User-Agent `acta/<versión>`).
pub const GITHUB_LATEST_URL: &str = "https://api.github.com/repos/edunavajas/acta/releases/latest";

/// Aviso de versión nueva hacia la UI (`update:available`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateAvailable {
    pub version: String,
    pub url: String,
    pub notes: String,
}

/// Último resultado de la consulta (`update_status` / `update_check`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStatus {
    /// `unknown` | `upToDate` | `available` | `error` | `disabled`
    pub kind: String,
    pub current: String,
    pub available: Option<UpdateAvailable>,
    pub checked_at: Option<crate::time::UnixMs>,
}

impl UpdateStatus {
    pub fn unknown(current: impl Into<String>) -> Self {
        Self { kind: "unknown".into(), current: current.into(), available: None, checked_at: None }
    }

    pub fn disabled(current: impl Into<String>) -> Self {
        Self { kind: "disabled".into(), current: current.into(), available: None, checked_at: None }
    }

    pub fn up_to_date(current: impl Into<String>, at: crate::time::UnixMs) -> Self {
        Self { kind: "upToDate".into(), current: current.into(), available: None, checked_at: Some(at) }
    }

    pub fn available(current: impl Into<String>, info: UpdateAvailable, at: crate::time::UnixMs) -> Self {
        Self { kind: "available".into(), current: current.into(), available: Some(info), checked_at: Some(at) }
    }

    pub fn error(current: impl Into<String>, at: crate::time::UnixMs) -> Self {
        Self { kind: "error".into(), current: current.into(), available: None, checked_at: Some(at) }
    }
}

/// Versión numérica `mayor.menor.parche…` (sin prerelease).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionNums(Vec<u32>);

impl VersionNums {
    /// `None` si es prerelease (`-`), vacía o no numérica.
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim().trim_start_matches('v').trim_start_matches('V');
        if s.is_empty() || s.contains('-') || s.contains('+') {
            return None;
        }
        let mut parts = Vec::new();
        for p in s.split('.') {
            if p.is_empty() || !p.chars().all(|c| c.is_ascii_digit()) {
                return None;
            }
            parts.push(p.parse().ok()?);
        }
        if parts.is_empty() {
            return None;
        }
        Some(Self(parts))
    }

    /// `true` si `remote` es estrictamente mayor que `current`.
    pub fn is_newer(remote: &str, current: &str) -> bool {
        let (Some(r), Some(c)) = (Self::parse(remote), Self::parse(current)) else {
            return false;
        };
        r.cmp_nums(&c) == std::cmp::Ordering::Greater
    }

    fn cmp_nums(&self, other: &Self) -> std::cmp::Ordering {
        let n = self.0.len().max(other.0.len());
        for i in 0..n {
            let a = self.0.get(i).copied().unwrap_or(0);
            let b = other.0.get(i).copied().unwrap_or(0);
            match a.cmp(&b) {
                std::cmp::Ordering::Equal => {}
                o => return o,
            }
        }
        std::cmp::Ordering::Equal
    }
}

/// ¿La URL es de una release de este repo? Solo `https://github.com/edunavajas/acta/…`.
pub fn is_acta_release_url(url: &str) -> bool {
    let url = url.trim();
    url.starts_with(RELEASE_URL_PREFIX) && !url.contains(char::is_whitespace) && !url.contains('\n')
}

/// Campos útiles de `GET …/releases/latest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubRelease {
    pub tag_name: String,
    pub html_url: String,
    pub name: String,
    pub body: String,
    pub prerelease: bool,
}

/// Lee el JSON de GitHub. `None` si falta lo esencial, es prerelease o la URL no vale.
pub fn parse_github_release(json: &serde_json::Value) -> Option<GithubRelease> {
    let tag_name = json.get("tag_name")?.as_str()?.trim().to_string();
    if tag_name.is_empty() {
        return None;
    }
    let html_url = json.get("html_url")?.as_str()?.trim().to_string();
    if !is_acta_release_url(&html_url) {
        return None;
    }
    let prerelease = json.get("prerelease").and_then(|v| v.as_bool()).unwrap_or(false);
    let name = json.get("name").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let body = json.get("body").and_then(|v| v.as_str()).unwrap_or("").to_string();
    Some(GithubRelease { tag_name, html_url, name, body, prerelease })
}

/// Versión limpia para mostrar / comparar (`v0.1.4` → `0.1.4`).
pub fn display_version(tag: &str) -> String {
    tag.trim().trim_start_matches('v').trim_start_matches('V').to_string()
}

/// Si la release aporta una versión nueva usable respecto a `current`.
pub fn newer_from_release(release: &GithubRelease, current: &str) -> Option<UpdateAvailable> {
    if release.prerelease {
        return None;
    }
    let version = display_version(&release.tag_name);
    if !VersionNums::is_newer(&version, current) {
        return None;
    }
    VersionNums::parse(&version)?;
    let notes = if release.body.trim().is_empty() {
        release.name.clone()
    } else {
        release.body.clone()
    };
    Some(UpdateAvailable { version, url: release.html_url.clone(), notes })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numeric_versions_compare_by_numbers() {
        assert!(VersionNums::is_newer("0.1.10", "0.1.9"));
        assert!(VersionNums::is_newer("0.2.0", "0.1.99"));
        assert!(VersionNums::is_newer("1.0.0", "0.9.9"));
        assert!(!VersionNums::is_newer("0.1.9", "0.1.10"));
        assert!(!VersionNums::is_newer("0.1.10", "0.1.10"));
        assert!(VersionNums::is_newer("v0.1.10", "0.1.9"));
    }

    #[test]
    fn prereleases_and_weird_tags_are_ignored() {
        assert!(VersionNums::parse("0.1.10-beta").is_none());
        assert!(VersionNums::parse("0.2.0-rc.1").is_none());
        assert!(VersionNums::parse("abc").is_none());
        assert!(VersionNums::parse("v").is_none());
        assert!(VersionNums::parse("1.2.x").is_none());
        assert!(!VersionNums::is_newer("0.1.10-beta", "0.1.9"));
        assert!(!VersionNums::is_newer("nightly", "0.1.0"));
    }

    #[test]
    fn github_prerelease_flag_is_ignored() {
        let r = parse_github_release(&json!({
            "tag_name": "v0.2.0",
            "html_url": "https://github.com/edunavajas/acta/releases/tag/v0.2.0",
            "name": "0.2.0",
            "body": "notas",
            "prerelease": true
        }))
        .expect("json");
        assert!(newer_from_release(&r, "0.1.0").is_none());
    }

    #[test]
    fn weird_json_yields_nothing() {
        assert!(parse_github_release(&json!({})).is_none());
        assert!(parse_github_release(&json!({"tag_name": ""})).is_none());
        assert!(parse_github_release(&json!({"tag_name": 1})).is_none());
        assert!(parse_github_release(&json!({
            "tag_name": "v0.2.0",
            "html_url": "https://evil.example/x"
        }))
        .is_none());
    }

    #[test]
    fn foreign_urls_are_rejected() {
        assert!(is_acta_release_url("https://github.com/edunavajas/acta/releases/tag/v0.1.4"));
        assert!(is_acta_release_url("https://github.com/edunavajas/acta/"));
        for bad in [
            "https://github.com/otro/acta/releases/tag/v1",
            "http://github.com/edunavajas/acta/releases/tag/v1",
            "https://evil.com/edunavajas/acta/",
            "https://github.com/edunavajas/acta.evil/",
            "file:///etc/passwd",
            "",
        ] {
            assert!(!is_acta_release_url(bad), "{bad}");
        }
    }

    #[test]
    fn newer_release_builds_the_event_payload() {
        let r = parse_github_release(&json!({
            "tag_name": "v0.1.4",
            "html_url": "https://github.com/edunavajas/acta/releases/tag/v0.1.4",
            "name": "acta 0.1.4",
            "body": "- arreglo\n",
            "prerelease": false
        }))
        .expect("json");
        let info = newer_from_release(&r, "0.1.3").expect("nueva");
        assert_eq!(info.version, "0.1.4");
        assert_eq!(info.url, "https://github.com/edunavajas/acta/releases/tag/v0.1.4");
        assert!(info.notes.contains("arreglo"));
        assert!(newer_from_release(&r, "0.1.4").is_none());
        assert!(newer_from_release(&r, "0.1.10").is_none());
    }
}
