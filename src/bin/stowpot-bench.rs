use anyhow::{Context, ensure};
use clap::Parser;
use futures_util::{StreamExt, stream};
use reqwest::{Client, Url};
use serde::Serialize;
use serde_json::{Value, json};
use std::time::Instant;
use uuid::Uuid;

#[derive(Parser)]
#[command(about = "Benchmark authenticated Stowpot REST or MCP reads")]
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
    #[arg(long, help = "Call MCP tools instead of REST endpoints")]
    mcp: bool,
    #[arg(long, value_parser = latency_budget, help = "Fail when p95 exceeds this many milliseconds")]
    max_p95_ms: Option<f64>,
    #[arg(long, value_parser = latency_budget, help = "Fail when p99 exceeds this many milliseconds")]
    max_p99_ms: Option<f64>,
}

#[derive(Serialize)]
struct Measurements {
    operation: &'static str,
    transport: &'static str,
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
    let (operation, path, tool, parameters) = match (args.item, args.query.as_deref()) {
        (Some(item), _) => (
            "get",
            format!("/v1/items/{item}"),
            "get_item",
            json!({"id":item}),
        ),
        (None, Some(query)) => (
            "search",
            "/v1/items".to_owned(),
            "list_items",
            json!({"q":query}),
        ),
        (None, None) => ("list", "/v1/items".to_owned(), "list_items", json!({})),
    };
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(30))
        .build()?;
    let request = if args.mcp {
        client
            .post(base.join("/mcp")?)
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", "2025-11-25")
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {"name":tool, "arguments":parameters}
            }))
    } else {
        let mut endpoint = base.join(&path)?;
        if let Some(query) = args.query {
            endpoint.query_pairs_mut().append_pair("q", &query);
        }
        client.get(endpoint)
    }
    .bearer_auth(token)
    .build()
    .map_err(reqwest::Error::without_url)?;
    let start = Instant::now();
    let samples = stream::iter(0..args.requests)
        .map(|_| measure(&client, &request, args.mcp))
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
        transport: if args.mcp { "mcp" } else { "rest" },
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
    for (name, budget, measured) in [
        ("p95", args.max_p95_ms, report.p95_ms),
        ("p99", args.max_p99_ms, report.p99_ms),
    ] {
        if let Some(budget) = budget {
            let measured = measured.context("no successful requests to compare")?;
            ensure!(
                measured <= budget,
                "{name} latency {measured:.4} ms exceeded the {budget} ms budget"
            );
        }
    }
    Ok(())
}

fn latency_budget(value: &str) -> Result<f64, String> {
    match value.parse::<f64>() {
        Ok(ms) if ms.is_finite() && ms > 0.0 => Ok(ms),
        _ => Err("latency budget must be a positive finite number".to_owned()),
    }
}

async fn measure(client: &Client, request: &reqwest::Request, mcp: bool) -> anyhow::Result<f64> {
    let start = Instant::now();
    let response = client
        .execute(
            request
                .try_clone()
                .context("benchmark request cannot be reused")?,
        )
        .await
        .map_err(reqwest::Error::without_url)?;
    let status = response.status();
    ensure!(status.is_success(), "request returned HTTP {status}");
    let body = response
        .bytes()
        .await
        .map_err(reqwest::Error::without_url)?;
    if mcp {
        let reply: Value = serde_json::from_slice(&body).context("invalid MCP JSON response")?;
        ensure!(
            reply["jsonrpc"] == "2.0"
                && reply["id"] == 1
                && reply.get("error").is_none()
                && reply["result"]["isError"] != true
                && reply["result"]["structuredContent"].is_object(),
            "MCP tool call failed"
        );
    }
    Ok(start.elapsed().as_secs_f64() * 1_000.0)
}

fn percentile(sorted: &[f64], fraction: f64) -> Option<f64> {
    let rank = (sorted.len() as f64 * fraction).ceil() as usize;
    rank.checked_sub(1)
        .and_then(|index| sorted.get(index))
        .copied()
}
