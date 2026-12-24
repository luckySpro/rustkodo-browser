//! 各家对象存储的差异：端点、区域、签名方言、存储类型名称。
//!
//! 目录数据在 `providers.json`，桌面界面直接引用同一份文件，避免两边不一致。

use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Aliyun,
    Tencent,
    Aws,
    Huawei,
    Volcengine,
    Baidu,
    Cloudflare,
    Google,
    Backblaze,
    Wasabi,
    Digitalocean,
    Minio,
    /// 其它 S3 兼容存储，端点由用户填写（旧版本的“S3 兼容”账号也落在这里）。
    #[default]
    Custom,
}

/// 请求签名方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Dialect {
    /// AWS Signature V4
    Aws,
    /// 阿里云 OSS4-HMAC-SHA256
    Oss,
    /// 腾讯云 COS q-sign-algorithm=sha1
    Cos,
}

impl Dialect {
    /// 各家自定义头的前缀。
    pub fn header_prefix(self) -> &'static str {
        match self {
            Dialect::Aws => "x-amz-",
            Dialect::Oss => "x-oss-",
            Dialect::Cos => "x-cos-",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct CatalogRegion {
    pub id: String,
    pub zh: String,
    pub en: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CatalogEntry {
    pub id: Provider,
    pub zh: String,
    pub en: String,
    /// 端点模板，`{region}` 会被替换；为空表示必须由用户填写。
    pub endpoint: String,
    pub storage_classes: Vec<u8>,
    pub regions: Vec<CatalogRegion>,
}

pub fn catalog() -> &'static [CatalogEntry] {
    static C: OnceLock<Vec<CatalogEntry>> = OnceLock::new();
    C.get_or_init(|| {
        serde_json::from_str(include_str!("providers.json")).expect("providers.json 格式错误")
    })
}

impl std::str::FromStr for Provider {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        serde_json::from_value(serde_json::Value::String(s.to_ascii_lowercase()))
            .map_err(|_| format!("不支持的平台: {s}"))
    }
}

impl Provider {
    pub fn entry(self) -> &'static CatalogEntry {
        catalog()
            .iter()
            .find(|e| e.id == self)
            .expect("providers.json 缺少平台")
    }

    pub(crate) fn dialect(self) -> Dialect {
        match self {
            Provider::Aliyun => Dialect::Oss,
            Provider::Tencent => Dialect::Cos,
            _ => Dialect::Aws,
        }
    }

    /// 端点随区域变化（每个空间可能在不同端点上）。
    pub(crate) fn is_regional(self) -> bool {
        self.entry().endpoint.contains("{region}")
    }

    /// 平台自带端点；需要用户填写的返回 None。
    pub fn endpoint(self, region: &str) -> Option<String> {
        let t = &self.entry().endpoint;
        if t.is_empty() {
            return None;
        }
        let url = t.replace("{region}", region);
        Some(match self {
            Provider::Aws if region.starts_with("cn-") => format!("{url}.cn"),
            Provider::Huawei if region == "eu-west-101" => url.replace(".com", ".eu"),
            _ => url,
        })
    }

    pub fn default_region(self) -> &'static str {
        self.entry()
            .regions
            .first()
            .map(|r| r.id.as_str())
            .unwrap_or("us-east-1")
    }

    /// 列举空间返回的 Location 归一成区域 id。
    pub(crate) fn normalize_region(self, location: &str) -> String {
        let l = location.trim();
        match self {
            Provider::Aliyun => l.strip_prefix("oss-").unwrap_or(l).to_string(),
            Provider::Aws if l.is_empty() => "us-east-1".into(),
            Provider::Aws if l == "EU" => "eu-west-1".into(),
            _ => l.to_string(),
        }
    }

    /// 旧版列举接口（marker）还是 ListObjectsV2。文档没有写明支持 V2 的平台用旧版。
    pub(crate) fn list_v1(self) -> bool {
        matches!(
            self,
            Provider::Tencent | Provider::Huawei | Provider::Volcengine | Provider::Baidu
        )
    }

    /// 明确支持 encoding-type=url 的平台：文件名含控制字符、首尾空格时也能正确解析。
    pub(crate) fn url_encoded_listing(self) -> bool {
        matches!(self, Provider::Aliyun | Provider::Tencent | Provider::Aws)
    }

    /// 可以从任意 key 之后开始列举，因此大目录能拆成多段并行。
    pub(crate) fn splittable(self) -> bool {
        matches!(
            self,
            Provider::Aliyun
                | Provider::Tencent
                | Provider::Aws
                | Provider::Huawei
                | Provider::Volcengine
        )
    }

    /// 支持一次删除 1000 个（DeleteObjects）。其它平台逐个删除。
    pub(crate) fn multi_delete(self) -> bool {
        matches!(self, Provider::Aliyun | Provider::Tencent | Provider::Aws)
    }

    /// 绑定的自定义域名是否仍由对象存储验签（否则按公开域名直接访问）。
    pub(crate) fn signs_custom_domain(self) -> bool {
        matches!(
            self,
            Provider::Aliyun | Provider::Tencent | Provider::Huawei | Provider::Volcengine
        )
    }

    /// 创建空间时需要在请求体里写明区域。
    pub(crate) fn needs_location_constraint(self, region: &str) -> bool {
        match self {
            Provider::Aws | Provider::Wasabi => region != "us-east-1",
            Provider::Huawei => true,
            _ => false,
        }
    }

    /// 统一编号 → 平台的存储类型名称。
    ///
    /// 0 标准 1 低频 2 归档 3 深度归档 4 归档直读 5 智能分层 6 单区低频 7 冷归档
    pub fn storage_class_name(self, code: u8) -> Option<&'static str> {
        if !self.entry().storage_classes.contains(&code) {
            return None;
        }
        Some(match (self, code) {
            (Provider::Aliyun, 0) => "Standard",
            (Provider::Aliyun, 1) => "IA",
            (Provider::Aliyun, 2) => "Archive",
            (Provider::Aliyun, 3) => "DeepColdArchive",
            (Provider::Aliyun, 7) => "ColdArchive",
            (Provider::Tencent, 2) => "ARCHIVE",
            (Provider::Google, 1) => "NEARLINE",
            (Provider::Google, 4) => "COLDLINE",
            (_, 0) => "STANDARD",
            (_, 1) => "STANDARD_IA",
            (_, 2) => "GLACIER",
            (_, 3) => "DEEP_ARCHIVE",
            (_, 4) => "GLACIER_IR",
            (_, 5) => "INTELLIGENT_TIERING",
            (_, 6) => "ONEZONE_IA",
            _ => return None,
        })
    }

    pub(crate) fn storage_class_code(self, name: &str) -> u8 {
        // 腾讯云多 AZ 类型（MAZ_ 前缀）与单 AZ 归为同一类
        let n = name.strip_prefix("MAZ_").unwrap_or(name);
        match n {
            "IA" | "LINE" | "STANDARD_IA" | "NEARLINE" => 1,
            // 谷歌的 ARCHIVE 不需要解冻
            "ARCHIVE" if self == Provider::Google => 4,
            "Archive" | "ARCHIVE" | "GLACIER" => 2,
            "DeepColdArchive" | "DEEP_ARCHIVE" => 3,
            "GLACIER_IR" | "COLDLINE" | "COLD" | "ARCHIVE_FR" => 4,
            "INTELLIGENT_TIERING" => 5,
            "ONEZONE_IA" => 6,
            "ColdArchive" | "COLD_ARCHIVE" => 7,
            _ => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_is_consistent() {
        for e in catalog() {
            for c in &e.storage_classes {
                let name = e.id.storage_class_name(*c).expect("缺少存储类型名称");
                assert_eq!(e.id.storage_class_code(name), *c, "{:?} {name}", e.id);
            }
        }
        assert_eq!(catalog().len(), 13);
    }

    #[test]
    fn endpoints() {
        let e = |p: Provider, r: &str| p.endpoint(r).unwrap();
        assert_eq!(
            e(Provider::Aliyun, "cn-hangzhou"),
            "https://oss-cn-hangzhou.aliyuncs.com"
        );
        assert_eq!(
            e(Provider::Tencent, "ap-beijing"),
            "https://cos.ap-beijing.myqcloud.com"
        );
        assert_eq!(
            e(Provider::Aws, "us-west-2"),
            "https://s3.us-west-2.amazonaws.com"
        );
        assert_eq!(
            e(Provider::Aws, "cn-north-1"),
            "https://s3.cn-north-1.amazonaws.com.cn"
        );
        assert_eq!(
            e(Provider::Huawei, "eu-west-101"),
            "https://obs.eu-west-101.myhuaweicloud.eu"
        );
        assert!(Provider::Minio.endpoint("x").is_none());
        assert_eq!(
            Provider::Aliyun.normalize_region("oss-cn-beijing"),
            "cn-beijing"
        );
    }
}
