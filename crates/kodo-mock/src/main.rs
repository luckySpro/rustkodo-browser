//! `kodo-mock --port 9000 --bucket test --files 1000000 --size 4096`

use clap::Parser;

#[derive(Parser)]
struct Args {
    #[arg(long, default_value_t = 9000)]
    port: u16,
    #[arg(long, default_value = "mock-ak")]
    ak: String,
    #[arg(long, default_value = "mock-sk")]
    sk: String,
    #[arg(long, default_value = "test")]
    bucket: String,
    /// 生成的小文件数量
    #[arg(long, default_value_t = 1000)]
    files: usize,
    /// 每个文件大小（字节）
    #[arg(long, default_value_t = 4096)]
    size: u64,
    /// 每个目录的文件数
    #[arg(long, default_value_t = 1000)]
    per_dir: usize,
    #[arg(long, default_value_t = 0.0)]
    fail_rate: f64,
    #[arg(long, default_value_t = 0)]
    latency_ms: u64,
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    tracing_subscriber::fmt::init();
    let a = Args::parse();
    let server = kodo_mock::MockServer::start_on(&a.ak, &a.sk, a.port).await?;
    server.state.create_bucket(&a.bucket);
    let per_dir = a.per_dir.max(1);
    server.state.generate(
        &a.bucket,
        (0..a.files).map(|i| (format!("data/d{:05}/f{:07}.bin", i / per_dir, i), a.size)),
    );
    {
        let mut f = server.state.faults.write();
        f.download_fail_rate = a.fail_rate;
        f.latency_ms = a.latency_ms;
    }
    println!("mock kodo listening on {}", server.base_url);
    println!("uc_url = {}", server.base_url);
    println!("domain = {}", server.domain(&a.bucket));
    println!("ak/sk  = {} / {}", a.ak, a.sk);
    tokio::signal::ctrl_c().await?;
    Ok(())
}
