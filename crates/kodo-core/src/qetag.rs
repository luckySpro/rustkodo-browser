//! 七牛 qetag：按 4 MiB 分块 SHA1。
//! 单块：0x16 + sha1(data)；多块：0x96 + sha1(concat(sha1(block_i)))；URL 安全 Base64。

use base64::{engine::general_purpose::URL_SAFE, Engine};
use sha1::{Digest, Sha1};
use std::io::{self, Read};

pub const BLOCK_SIZE: usize = 4 * 1024 * 1024;

/// 增量计算器。
#[derive(Default)]
pub struct Qetag {
    block_hashes: Vec<[u8; 20]>,
    current: Sha1,
    current_len: usize,
}

impl Qetag {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn update(&mut self, mut data: &[u8]) {
        while !data.is_empty() {
            let room = BLOCK_SIZE - self.current_len;
            let take = room.min(data.len());
            self.current.update(&data[..take]);
            self.current_len += take;
            data = &data[take..];
            if self.current_len == BLOCK_SIZE {
                self.flush_block();
            }
        }
    }

    fn flush_block(&mut self) {
        let h = std::mem::take(&mut self.current).finalize();
        self.block_hashes.push(h.into());
        self.current_len = 0;
    }

    pub fn finish(mut self) -> String {
        if self.current_len > 0 || self.block_hashes.is_empty() {
            self.flush_block();
        }
        let mut out = Vec::with_capacity(21);
        if self.block_hashes.len() == 1 {
            out.push(0x16);
            out.extend_from_slice(&self.block_hashes[0]);
        } else {
            out.push(0x96);
            let mut h = Sha1::new();
            for b in &self.block_hashes {
                h.update(b);
            }
            out.extend_from_slice(&h.finalize());
        }
        URL_SAFE.encode(out)
    }
}

pub fn of_bytes(data: &[u8]) -> String {
    let mut q = Qetag::new();
    q.update(data);
    q.finish()
}

pub fn of_reader<R: Read>(mut r: R) -> io::Result<String> {
    let mut q = Qetag::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        q.update(&buf[..n]);
    }
    Ok(q.finish())
}

pub fn of_file(path: &std::path::Path) -> io::Result<String> {
    of_reader(std::fs::File::open(path)?)
}

/// etag 是否是七牛 qetag 格式（可用于本地校验）。
pub fn looks_like_qetag(etag: &str) -> bool {
    etag.len() == 28 && (etag.starts_with("F") || etag.starts_with("l"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty() {
        // 七牛空文件 hash
        assert_eq!(of_bytes(b""), "Fto5o-5ea0sNMlW_75VgGJCv2AcJ");
    }

    #[test]
    fn small() {
        assert_eq!(of_bytes(b"hello"), "Fqr0xh3cxeii2r7eDztILNmuqUNN");
        assert!(looks_like_qetag(&of_bytes(b"hello")));
    }

    #[test]
    fn multi_block_prefix_and_streaming_equal() {
        let data = vec![7u8; BLOCK_SIZE * 2 + 10];
        let whole = of_bytes(&data);
        assert_eq!(whole, "lglKx_vqU1xh4_plJ1pw2JWgsn3-");
        let mut q = Qetag::new();
        for chunk in data.chunks(1_000_003) {
            q.update(chunk);
        }
        assert_eq!(q.finish(), whole);
    }

    #[test]
    fn exact_block() {
        let data = vec![1u8; BLOCK_SIZE];
        assert!(of_bytes(&data).starts_with('F'));
    }
}
