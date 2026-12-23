//! 强制升级：签名策略文件（policy.json + .sig）决定最低版本；网络失败绝不触发强制。

use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine;
use serde::{Deserialize, Serialize};

const OFFICIAL: &str = "https://github.com/luckySpro/rustkodo-browser/releases/latest/download";
const MIRROR: &str =
    "https://gh-proxy.com/https://github.com/luckySpro/rustkodo-browser/releases/latest/download";
const MAX_BYTES: usize = 64 * 1024;
/// 升级信息与安装包的来源，按顺序尝试。
pub const SOURCES: [&str; 2] = [OFFICIAL, MIRROR];

/// 安装包下载地址：先原地址，GitHub 地址再加一个镜像。签名在下载后校验，镜像只负责传输。
pub fn download_candidates(url: &url::Url) -> Vec<url::Url> {
    let mut out = vec![url.clone()];
    if url.host_str() == Some("github.com") {
        if let Ok(m) = format!("https://gh-proxy.com/{url}").parse() {
            out.push(m);
        }
    }
    out
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Policy {
    pub version: String,
    pub minimum: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub pub_date: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UpdateState {
    UpToDate,
    Optional,
    Required,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateStatus {
    pub state: UpdateState,
    pub current: String,
    pub latest: Option<String>,
    pub minimum: Option<String>,
    pub notes: String,
    pub download_page: String,
    pub error: Option<String>,
}

fn parse_ver(v: &str) -> Option<semver::Version> {
    semver::Version::parse(v.trim().trim_start_matches('v')).ok()
}

/// 验签并解析策略；`minimum > version` 视为无效。
pub fn verify_policy(pubkey_b64: &str, body: &[u8], sig_b64: &str) -> Result<Policy, String> {
    let b64 = base64::engine::general_purpose::STANDARD;
    let pk_text = String::from_utf8(b64.decode(pubkey_b64.trim()).map_err(|_| "公钥格式错误")?)
        .map_err(|_| "公钥格式错误")?;
    let pk = minisign_verify::PublicKey::decode(&pk_text).map_err(|e| format!("公钥无效: {e}"))?;
    let sig_text = String::from_utf8(b64.decode(sig_b64.trim()).map_err(|_| "签名格式错误")?)
        .map_err(|_| "签名格式错误")?;
    let sig =
        minisign_verify::Signature::decode(&sig_text).map_err(|e| format!("签名无效: {e}"))?;
    pk.verify(body, &sig, false)
        .map_err(|_| "策略签名校验失败".to_string())?;
    let p: Policy = serde_json::from_slice(body).map_err(|e| format!("策略格式错误: {e}"))?;
    let (v, m) = (
        parse_ver(&p.version).ok_or("版本号无效")?,
        parse_ver(&p.minimum).ok_or("最低版本号无效")?,
    );
    if m > v {
        return Err("最低版本高于最新版本，策略无效".into());
    }
    Ok(p)
}

pub fn evaluate(current: &str, p: Option<&Policy>) -> UpdateState {
    let (Some(cur), Some(p)) = (parse_ver(current), p) else {
        return UpdateState::Unknown;
    };
    let (Some(latest), Some(min)) = (parse_ver(&p.version), parse_ver(&p.minimum)) else {
        return UpdateState::Unknown;
    };
    if cur < min {
        UpdateState::Required
    } else if cur < latest {
        UpdateState::Optional
    } else {
        UpdateState::UpToDate
    }
}

/// 合并缓存：取较大的 version 与 minimum，旧镜像或离线不能降低最低版本。
pub fn merge(cached: Option<Policy>, fresh: Policy) -> Policy {
    let Some(c) = cached else { return fresh };
    let max = |a: &str, b: &str| match (parse_ver(a), parse_ver(b)) {
        (Some(x), Some(y)) if x >= y => a.to_string(),
        (Some(_), Some(_)) => b.to_string(),
        (None, _) => b.to_string(),
        (_, None) => a.to_string(),
    };
    let newer_is_fresh = parse_ver(&fresh.version) >= parse_ver(&c.version);
    Policy {
        version: max(&c.version, &fresh.version),
        minimum: max(&c.minimum, &fresh.minimum),
        notes: if newer_is_fresh { fresh.notes } else { c.notes },
        pub_date: if newer_is_fresh {
            fresh.pub_date
        } else {
            c.pub_date
        },
    }
}

pub struct Updater {
    pub pubkey: String,
    pub cache_path: PathBuf,
    pub current: String,
}

impl Updater {
    pub fn new(pubkey: String, data_dir: &Path, current: &str) -> Self {
        Self {
            pubkey,
            cache_path: data_dir.join("update-policy.json"),
            current: current.to_string(),
        }
    }

    fn cached(&self) -> Option<Policy> {
        std::fs::read(&self.cache_path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
    }

    async fn fetch(base: &str) -> Result<(Vec<u8>, String), String> {
        if let Some(dir) = base
            .strip_prefix("file://")
            .or_else(|| (!base.starts_with("http")).then_some(base))
        {
            let body =
                std::fs::read(Path::new(dir).join("policy.json")).map_err(|e| e.to_string())?;
            let sig = std::fs::read_to_string(Path::new(dir).join("policy.json.sig"))
                .map_err(|e| e.to_string())?;
            return Ok((body, sig));
        }
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| e.to_string())?;
        let get = |url: String| {
            let http = http.clone();
            async move {
                let r = http.get(&url).send().await.map_err(|e| e.to_string())?;
                if !r.status().is_success() {
                    return Err(format!("HTTP {}", r.status()));
                }
                let b = r.bytes().await.map_err(|e| e.to_string())?;
                if b.len() > MAX_BYTES {
                    return Err("策略文件过大".into());
                }
                Ok::<_, String>(b.to_vec())
            }
        };
        let body = get(format!("{base}/policy.json")).await?;
        let sig = String::from_utf8(get(format!("{base}/policy.json.sig")).await?)
            .map_err(|e| e.to_string())?;
        Ok((body, sig))
    }

    pub async fn check(&self) -> UpdateStatus {
        let bases: Vec<String> = match std::env::var("RUSTKODO_UPDATE_BASE") {
            Ok(b) if !b.is_empty() => vec![b],
            _ => vec![OFFICIAL.to_string(), MIRROR.to_string()],
        };
        let mut error = None;
        let mut fresh = None;
        for b in bases {
            match Self::fetch(&b)
                .await
                .and_then(|(body, sig)| verify_policy(&self.pubkey, &body, &sig))
            {
                Ok(p) => {
                    fresh = Some(p);
                    break;
                }
                Err(e) => error = Some(e),
            }
        }
        let policy = match fresh {
            Some(p) => {
                let merged = merge(self.cached(), p);
                let _ = crate::profiles::atomic_write(
                    &self.cache_path,
                    &serde_json::to_vec(&merged).unwrap(),
                );
                error = None;
                Some(merged)
            }
            None => self.cached(),
        };
        UpdateStatus {
            state: evaluate(&self.current, policy.as_ref()),
            current: self.current.clone(),
            latest: policy.as_ref().map(|p| p.version.clone()),
            minimum: policy.as_ref().map(|p| p.minimum.clone()),
            notes: policy.map(|p| p.notes).unwrap_or_default(),
            download_page: "https://github.com/luckySpro/rustkodo-browser/releases/latest".into(),
            error,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(v: &str, m: &str) -> Policy {
        Policy {
            version: v.into(),
            minimum: m.into(),
            notes: String::new(),
            pub_date: String::new(),
        }
    }

    #[test]
    fn semver_order() {
        assert_eq!(
            evaluate("0.9.0", Some(&p("0.10.0", "0.1.0"))),
            UpdateState::Optional
        );
        assert_eq!(
            evaluate("0.9.0", Some(&p("0.10.0", "0.10.0"))),
            UpdateState::Required
        );
        assert_eq!(
            evaluate("0.10.0", Some(&p("0.10.0", "0.10.0"))),
            UpdateState::UpToDate
        );
    }

    #[test]
    fn failure_never_forces() {
        assert_eq!(evaluate("0.1.0", None), UpdateState::Unknown);
    }

    #[test]
    fn cache_never_downgrades() {
        let m = merge(Some(p("1.2.0", "1.1.0")), p("1.1.5", "1.0.0"));
        assert_eq!(m.version, "1.2.0");
        assert_eq!(m.minimum, "1.1.0");
        let m = merge(Some(p("1.2.0", "1.1.0")), p("1.3.0", "1.0.0"));
        assert_eq!((m.version.as_str(), m.minimum.as_str()), ("1.3.0", "1.1.0"));
    }

    #[test]
    fn tampered_or_garbage_rejected() {
        // minisign 官方测试向量的公钥（RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3）
        let pk_text = "untrusted comment: minisign public key\nRWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3\n";
        let pk = base64::engine::general_purpose::STANDARD.encode(pk_text);
        let sig = base64::engine::general_purpose::STANDARD.encode("untrusted comment: x\nRWQf6LRCGA9i59SLOFxz6NxvASXDJeRtuZykwQepbDEGt87ig1BNpWaVWuNrm73YiIiJbq71Wi+dP9eKL8OC351vwIasSSbXxwA=\ntrusted comment: t\nLjQ3eLXY0e2TQhBR7fN5vHmH1ThbAhw2yMXI8ULZhqUGlwJMs+Ja+ATMMVRjMqrWvr5jq3uTFPwOxJ1HmOuKDw==\n");
        let body = br#"{"version":"9.9.9","minimum":"9.9.9"}"#;
        assert!(verify_policy(&pk, body, &sig).is_err());
        assert!(verify_policy("not-base64!", body, &sig).is_err());
        assert!(verify_policy(&pk, body, "garbage").is_err());
    }
}

#[cfg(test)]
mod mirror_tests {
    use super::*;

    #[test]
    fn github_downloads_get_a_mirror() {
        let u: url::Url = "https://github.com/a/b/releases/download/v1/x.exe"
            .parse()
            .unwrap();
        let c = download_candidates(&u);
        assert_eq!(c.len(), 2);
        assert_eq!(
            c[1].as_str(),
            "https://gh-proxy.com/https://github.com/a/b/releases/download/v1/x.exe"
        );
        let other: url::Url = "http://127.0.0.1:9/x.exe".parse().unwrap();
        assert_eq!(download_candidates(&other).len(), 1);
    }
}
