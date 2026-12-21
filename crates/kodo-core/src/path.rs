//! 远端 key ↔ 本地相对路径的转换与清洗。

use std::path::{Path, PathBuf};

const WINDOWS_RESERVED: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// 清洗单个路径段，使其在 Windows/macOS/Linux 都合法。
pub fn sanitize_segment(seg: &str) -> String {
    let mut out: String = seg
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '\\' | '|' | '?' | '*' => '_',
            c if (c as u32) < 0x20 => '_',
            c => c,
        })
        .collect();
    if out.is_empty() || out == "." || out == ".." {
        return "_".to_string();
    }
    // Windows 不允许结尾的空格和点：逐个替换为 `_`
    let trail = out
        .chars()
        .rev()
        .take_while(|c| *c == ' ' || *c == '.')
        .count();
    if trail > 0 {
        let keep = out.chars().count() - trail;
        out = out.chars().take(keep).collect::<String>() + &"_".repeat(trail);
    }
    let stem = out.split('.').next().unwrap_or("").to_ascii_uppercase();
    if WINDOWS_RESERVED.contains(&stem.as_str()) {
        out.insert(0, '_');
    }
    // 单段最长 255 字节
    if out.len() > 255 {
        let mut cut = 255;
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
    }
    out
}

/// 把远端 key 去掉 `base_prefix` 后转成本地相对路径；目录占位对象（以 `/` 结尾）返回 `None`。
pub fn key_to_relative(key: &str, base_prefix: &str) -> Option<PathBuf> {
    if key.ends_with('/') {
        return None;
    }
    let rel = key.strip_prefix(base_prefix).unwrap_or(key);
    let mut p = PathBuf::new();
    for seg in rel.split('/').filter(|s| !s.is_empty()) {
        p.push(sanitize_segment(seg));
    }
    if p.as_os_str().is_empty() {
        None
    } else {
        Some(p)
    }
}

/// 计算下载基准前缀：选中的是目录 `a/b/` 时，保留 `b/` 目录名，基准为 `a/`。
pub fn download_base_prefix(selected: &str) -> String {
    let trimmed = selected.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(i) => trimmed[..=i].to_string(),
        None => String::new(),
    }
}

/// 本地相对路径 → 远端 key（上传）。
pub fn relative_to_key(rel: &Path, remote_prefix: &str) -> String {
    let mut key = remote_prefix.to_string();
    if !key.is_empty() && !key.ends_with('/') {
        key.push('/');
    }
    let parts: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    key.push_str(&parts.join("/"));
    key
}

/// 防止路径穿越：结果必须在 `root` 下。
pub fn join_under(root: &Path, rel: &Path) -> Option<PathBuf> {
    for c in rel.components() {
        match c {
            std::path::Component::Normal(_) => {}
            _ => return None,
        }
    }
    Some(root.join(rel))
}

/// 下载临时文件名。
pub fn temp_path(final_path: &Path) -> PathBuf {
    let mut name = final_path
        .file_name()
        .map(|s| s.to_os_string())
        .unwrap_or_default();
    name.push(".kodotmp");
    final_path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize() {
        assert_eq!(sanitize_segment("a:b?c"), "a_b_c");
        assert_eq!(sanitize_segment("CON"), "_CON");
        assert_eq!(sanitize_segment("con.txt"), "_con.txt");
        assert_eq!(sanitize_segment(".."), "_");
        assert_eq!(sanitize_segment("abc. "), "abc__");
        assert_eq!(sanitize_segment("正常 文件.txt"), "正常 文件.txt");
    }

    #[test]
    fn rel() {
        assert_eq!(
            key_to_relative("photos/2024/a.jpg", "photos/"),
            Some(PathBuf::from("2024").join("a.jpg"))
        );
        assert_eq!(key_to_relative("photos/dir/", "photos/"), None);
        assert_eq!(
            key_to_relative("a//b", ""),
            Some(PathBuf::from("a").join("b"))
        );
        assert_eq!(
            key_to_relative("../../etc/passwd", ""),
            Some(PathBuf::from("_").join("_").join("etc").join("passwd"))
        );
    }

    #[test]
    fn base_prefix() {
        assert_eq!(download_base_prefix("a/b/"), "a/");
        assert_eq!(download_base_prefix("a/b.txt"), "a/");
        assert_eq!(download_base_prefix("top/"), "");
        assert_eq!(download_base_prefix(""), "");
    }

    #[test]
    fn to_key() {
        let rel = PathBuf::from("x").join("y.txt");
        assert_eq!(relative_to_key(&rel, "up"), "up/x/y.txt");
        assert_eq!(relative_to_key(&rel, ""), "x/y.txt");
    }

    #[test]
    fn join_safe() {
        assert!(join_under(Path::new("/r"), Path::new("../x")).is_none());
        assert!(join_under(Path::new("/r"), Path::new("a/b")).is_some());
    }
}
