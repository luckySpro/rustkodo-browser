//! 结果批量落库：攒批（≤500 条或 ≤200ms）后在一个事务里提交。

use std::time::Duration;

use kodo_manifest::{Manifest, Outcome};
use tokio::sync::mpsc;

pub struct Recorder {
    tx: mpsc::Sender<Outcome>,
    handle: tokio::task::JoinHandle<()>,
}

impl Recorder {
    pub fn start(manifest: Manifest, max_attempts: u32) -> Self {
        let (tx, mut rx) = mpsc::channel::<Outcome>(4096);
        let handle = tokio::spawn(async move {
            let mut buf: Vec<Outcome> = Vec::with_capacity(512);
            let mut tick = tokio::time::interval(Duration::from_millis(200));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    o = rx.recv() => match o {
                        Some(o) => {
                            buf.push(o);
                            if buf.len() >= 500 {
                                flush(&manifest, &mut buf, max_attempts).await;
                            }
                        }
                        None => break,
                    },
                    _ = tick.tick() => {
                        if !buf.is_empty() {
                            flush(&manifest, &mut buf, max_attempts).await;
                        }
                    }
                }
            }
            flush(&manifest, &mut buf, max_attempts).await;
        });
        Self { tx, handle }
    }

    pub fn sender(&self) -> mpsc::Sender<Outcome> {
        self.tx.clone()
    }

    /// 关闭并等待全部写入完成。
    pub async fn finish(self) {
        drop(self.tx);
        let _ = self.handle.await;
    }
}

async fn flush(m: &Manifest, buf: &mut Vec<Outcome>, max_attempts: u32) {
    if buf.is_empty() {
        return;
    }
    let batch = std::mem::take(buf);
    let m = m.clone();
    let res = tokio::task::spawn_blocking(move || m.record(&batch, max_attempts)).await;
    match res {
        Ok(Ok(())) => {}
        Ok(Err(e)) => tracing::error!("写入清单失败: {e}"),
        Err(e) => tracing::error!("写入清单任务异常: {e}"),
    }
}
