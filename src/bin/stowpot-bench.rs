use anyhow::{Context, ensure};
use clap::Parser;
use futures_util::{StreamExt, stream};
use reqwest::{Client, Url};
use serde::Serialize;
use std::time::Instant;
use uuid::Uuid;

#[derive(Parser)]
#[command(about = "Benchmark authenticated Stowpot REST reads")]
struct Args {
    #[arg(long, default_value = "http://127.0.0.1:8080")]
    url: String,
    #[arg(long, default_value_t = 1000)]
    requests: usize,
    #[arg(long, default_value_t = 8)]
    concurrency: usize,
    #[arg(long, conflicts_with = "query")]
    item: Option<Uuid>,
    #[arg(long)]
    query: Option<String>,
}

#[derive(Serialize)]
struct Measurements {
    operation: &'static str,
    requests: usize,
    concurrency: usize,
    succeeded: usize,
    failed: usize,
    duration_seconds: f64,
    successful_requests_per_second: f64,
    p50_ms: Option<f64>,
    p95_ms: Option<f64>,
    p99_ms: Option<f64>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    ensure!(
        args.requests > 0 && args.concurrency > 0,
        "requests and concurrency must be positive"
    );
    let token =
        std::env::var("STOWPOT_TOKEN").context("set STOWPOT_TOKEN to an authorized token")?;
    let base = Url::parse(&args.url)?;
    let (operation, mut endpoint) = match args.item {
        Some(item) => ("get", base.join(&format!("/v1/items/{item}"))?),
        None => ("list", base.join("/v1/items")?),
    };
    let operation = if let Some(query) = args.query {
        endpoint.query_pairs_mut().append_pair("q", &query);
        "search"
    } else {
        operation
    };
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(30))
        .build()?;
    let start = Instant::now();
    let samples = stream::iter(0..args.requests)
        .map(|_| measure(&client, &endpoint, &token))
        .buffer_unordered(args.concurrency);
    tokio::pin!(samples);
    let mut successful = Vec::new();
    let mut failed = 0usize;
    let mut first_failure = None;
    while let Some(sample) = samples.next().await {
        match sample {
            Ok(ms) => successful.push(ms),
            Err(error) => {
                failed += 1;
                first_failure.get_or_insert(error);
            }
        }
    }

    let duration_seconds = start.elapsed().as_secs_f64();
    successful.sort_unstable_by(f64::total_cmp);
    let report = Measurements {
        operation,
        requests: args.requests,
        concurrency: args.concurrency,
        succeeded: successful.len(),
        failed,
        duration_seconds,
        successful_requests_per_second: successful.len() as f64 / duration_seconds,
        p50_ms: percentile(&successful, 0.50),
        p95_ms: percentile(&successful, 0.95),
        p99_ms: percentile(&successful, 0.99),
    };
    println!("{}", serde_json::to_string_pretty(&report)?);
    if let Some(error) = first_failure {
        return Err(error.context("benchmark had failed requests"));
    }
    Ok(())
}

async fn measure(client: &Client, url: &Url, token: &str) -> anyhow::Result<f64> {
    let start = Instant::now();
    let response = client
        .get(url.clone())
        .bearer_auth(token)
        .send()
        .await
        .map_err(reqwest::Error::without_url)?;
    let status = response.status();
    ensure!(status.is_success(), "request returned HTTP {status}");
    response
        .bytes()
        .await
        .map_err(reqwest::Error::without_url)?;
    Ok(start.elapsed().as_secs_f64() * 1_000.0)
}

fn percentile(sorted: &[f64], fraction: f64) -> Option<f64> {
    let rank = (sorted.len() as f64 * fraction).ceil() as usize;
    rank.checked_sub(1)
        .and_then(|index| sorted.get(index))
        .copied()
}
