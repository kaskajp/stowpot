use crate::{credentials::Principal, error::Error, storage::Storage};
use sqlx::{FromRow, PgPool};
use std::{
    collections::BTreeMap,
    fmt::Write,
    sync::{Arc, Mutex},
};

const BUCKETS: [f64; 10] = [0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 1.0, 5.0, 30.0];

#[derive(Clone, Default)]
pub(crate) struct HttpMetrics(Arc<Mutex<BTreeMap<String, Requests>>>);

#[derive(Clone, Default)]
struct Requests {
    count: u64,
    seconds: f64,
    samples: [u64; BUCKETS.len()],
    client_errors: u64,
    server_errors: u64,
}

impl HttpMetrics {
    pub(crate) fn observe(&self, route: &str, status: u16, seconds: f64) {
        let mut routes = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(requests) = routes.get_mut(route) {
            requests.observe(status, seconds);
        } else {
            let mut requests = Requests::default();
            requests.observe(status, seconds);
            routes.insert(route.to_owned(), requests);
        }
    }

    fn render(&self, out: &mut String) {
        line(
            out,
            format_args!("# TYPE stowpot_http_request_duration_seconds histogram"),
        );
        line(
            out,
            format_args!("# TYPE stowpot_http_request_errors_total counter"),
        );
        let routes = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for (route, requests) in routes {
            let mut on_or_below = 0;
            for (bucket, samples) in BUCKETS.iter().zip(requests.samples) {
                on_or_below += samples;
                line(
                    out,
                    format_args!(
                        "stowpot_http_request_duration_seconds_bucket{{route=\"{route}\",le=\"{bucket}\"}} {on_or_below}"
                    ),
                );
            }
            line(
                out,
                format_args!(
                    "stowpot_http_request_duration_seconds_bucket{{route=\"{route}\",le=\"+Inf\"}} {}",
                    requests.count
                ),
            );
            line(
                out,
                format_args!(
                    "stowpot_http_request_duration_seconds_count{{route=\"{route}\"}} {}",
                    requests.count
                ),
            );
            line(
                out,
                format_args!(
                    "stowpot_http_request_duration_seconds_sum{{route=\"{route}\"}} {}",
                    requests.seconds
                ),
            );
            line(
                out,
                format_args!(
                    "stowpot_http_request_errors_total{{route=\"{route}\",class=\"4xx\"}} {}",
                    requests.client_errors
                ),
            );
            line(
                out,
                format_args!(
                    "stowpot_http_request_errors_total{{route=\"{route}\",class=\"5xx\"}} {}",
                    requests.server_errors
                ),
            );
        }
    }
}

impl Requests {
    fn observe(&mut self, status: u16, seconds: f64) {
        self.count += 1;
        self.seconds += seconds;
        if let Some(bucket) = BUCKETS.iter().position(|&bucket| seconds <= bucket) {
            self.samples[bucket] += 1;
        }
        match status / 100 {
            4 => self.client_errors += 1,
            5 => self.server_errors += 1,
            _ => {}
        }
    }
}

#[derive(FromRow)]
struct Queue {
    name: String,
    pending: i64,
    age: f64,
}

#[derive(FromRow)]
struct WorkerCompletion {
    queue: String,
    outcome: String,
    completed: i64,
}

pub(crate) async fn render(
    pool: &PgPool,
    principal: Principal,
    storage: &Storage,
    metrics: &HttpMetrics,
) -> Result<String, Error> {
    principal.require_admin()?;
    let queues = sqlx::query_as::<_, Queue>(include_str!("queue_metrics.sql"))
        .bind(principal.workspace_id)
        .fetch_all(pool)
        .await?;
    let completions = sqlx::query_as::<_, WorkerCompletion>(
        "SELECT queue, outcome, completed FROM worker_completion_metrics
         WHERE workspace_id = $1 ORDER BY queue, outcome",
    )
    .bind(principal.workspace_id)
    .fetch_all(pool)
    .await?;
    let occupied: BTreeMap<String, i64> = sqlx::query_as(
        "SELECT storage_location, COALESCE(sum(uploaded_bytes), 0)::bigint FROM assets
         WHERE workspace_id = $1 GROUP BY storage_location",
    )
    .bind(principal.workspace_id)
    .fetch_all(pool)
    .await?
    .into_iter()
    .collect();
    let mut out = String::new();
    metrics.render(&mut out);
    line(
        &mut out,
        format_args!("# TYPE stowpot_queue_pending_jobs gauge"),
    );
    line(
        &mut out,
        format_args!("# TYPE stowpot_queue_oldest_wait_seconds gauge"),
    );
    for queue in queues {
        line(
            &mut out,
            format_args!(
                "stowpot_queue_pending_jobs{{queue=\"{}\"}} {}",
                queue.name, queue.pending
            ),
        );
        line(
            &mut out,
            format_args!(
                "stowpot_queue_oldest_wait_seconds{{queue=\"{}\"}} {}",
                queue.name, queue.age
            ),
        );
    }
    line(
        &mut out,
        format_args!("# TYPE stowpot_worker_completed_jobs_total counter"),
    );
    for completion in completions {
        line(
            &mut out,
            format_args!(
                "stowpot_worker_completed_jobs_total{{queue=\"{}\",outcome=\"{}\"}} {}",
                completion.queue, completion.outcome, completion.completed
            ),
        );
    }
    line(
        &mut out,
        format_args!("# TYPE stowpot_storage_uploaded_bytes gauge"),
    );
    line(
        &mut out,
        format_args!("# TYPE stowpot_storage_free_bytes gauge"),
    );
    line(
        &mut out,
        format_args!("# TYPE stowpot_storage_capacity_bytes gauge"),
    );
    line(
        &mut out,
        format_args!("# TYPE stowpot_storage_available gauge"),
    );
    for (name, path) in storage.configured_locations() {
        let path = path.to_owned();
        let stats = tokio::task::spawn_blocking(move || fs4::statvfs(path))
            .await
            .map_err(|_| Error::StorageUnavailable)?;
        line(
            &mut out,
            format_args!(
                "stowpot_storage_uploaded_bytes{{location=\"{name}\"}} {}",
                occupied.get(name).copied().unwrap_or_default()
            ),
        );
        line(
            &mut out,
            format_args!(
                "stowpot_storage_available{{location=\"{name}\"}} {}",
                u8::from(stats.is_ok())
            ),
        );
        if let Ok(stats) = stats {
            line(
                &mut out,
                format_args!(
                    "stowpot_storage_free_bytes{{location=\"{name}\"}} {}",
                    stats.available_space()
                ),
            );
            line(
                &mut out,
                format_args!(
                    "stowpot_storage_capacity_bytes{{location=\"{name}\"}} {}",
                    stats.total_space()
                ),
            );
        }
    }
    Ok(out)
}

fn line(out: &mut String, args: std::fmt::Arguments<'_>) {
    writeln!(out, "{args}").expect("writing to a String succeeds");
}
