//! `pylon status` — one-glance project health.
//!
//! Wraps getProjectMetrics + a quick deployment-count summary. Useful
//! for an SSH-into-a-server check before pushing the next deploy.

use pylon_kernel::ExitCode;
use serde::Deserialize;

use crate::cloud_client::{post_json, require_credentials, Credentials};
use crate::output;
use crate::project_context::resolve_project_slug;

#[derive(Deserialize)]
struct ProjectForCli {
    id: String,
    slug: String,
    status: String,
    region: String,
}

#[derive(Deserialize)]
struct Requests {
    total: u64,
    ok: u64,
    /// 5xx responses. A server before 0.22.78 also counts 4xx here.
    error: u64,
    /// 4xx responses. A server before 0.22.78 does not send it.
    #[serde(default)]
    client_error: Option<u64>,
}

#[derive(Deserialize)]
struct Jobs {
    #[serde(default)]
    running: u64,
    #[serde(default)]
    pending: u64,
    #[serde(default)]
    failed: u64,
}

#[derive(Deserialize)]
struct Realtime {
    #[serde(default, rename = "ws_connections")]
    ws: u64,
    #[serde(default, rename = "sse_connections")]
    sse: u64,
}

/// One entry of the `shards` list in `/metrics`. Only the subscriber count
/// is read here; `pylon status` shows totals, Studio shows the detail.
#[derive(Deserialize)]
struct Shard {
    stats: ShardStats,
}

#[derive(Deserialize)]
struct ShardStats {
    #[serde(default)]
    subscribers: u64,
}

/// Filesystem that holds the SQLite database. Absent on Postgres apps and
/// on servers before the field existed.
#[derive(Deserialize)]
struct Disk {
    used_bytes: u64,
    total_bytes: u64,
    #[serde(default)]
    used_percent: f64,
}

#[derive(Deserialize)]
struct Metrics {
    #[serde(default)]
    uptime_secs: u64,
    requests: Requests,
    jobs: Option<Jobs>,
    realtime: Option<Realtime>,
    /// Absent when the app runs no shards.
    shards: Option<Vec<Shard>>,
    #[serde(default)]
    disk: Option<Disk>,
}

#[derive(Deserialize)]
#[serde(tag = "kind")]
enum MetricsResp {
    #[serde(rename = "ok")]
    Ok { metrics: Metrics },
    #[serde(rename = "unavailable")]
    Unavailable { reason: String },
}

pub fn run(args: &[String], json_mode: bool) -> ExitCode {
    let creds = match require_credentials() {
        Ok(c) => c,
        Err(e) => {
            output::print_error(&e);
            eprintln!("  Run: pylon login");
            return ExitCode::Usage;
        }
    };
    let project_slug = match resolve_project_slug(args, &creds, json_mode) {
        Ok(s) => s,
        Err(e) => {
            output::print_error(&e);
            return ExitCode::Usage;
        }
    };
    let project = match resolve_project(&creds, &project_slug) {
        Ok(p) => p,
        Err(e) => {
            output::print_error(&e);
            return ExitCode::Error;
        }
    };

    #[derive(serde::Serialize)]
    struct Args<'a> {
        #[serde(rename = "projectId")]
        project_id: &'a str,
    }
    let resp: MetricsResp = match post_json(
        creds_arg(&creds),
        "/api/fn/getProjectMetrics",
        &Args {
            project_id: &project.id,
        },
    ) {
        Ok(r) => r,
        Err(e) => {
            output::print_error(&e);
            return ExitCode::Error;
        }
    };
    let m = match resp {
        MetricsResp::Ok { metrics } => metrics,
        MetricsResp::Unavailable { reason } => {
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string(&serde_json::json!({
                        "slug": project.slug,
                        "status": project.status,
                        "region": project.region,
                        "metrics": null,
                        "reason": reason,
                    }))
                    .unwrap_or_default()
                );
            } else {
                println!("{}  ({})", project.slug, project.status);
                println!("  Region: {}", project.region);
                println!("  Live metrics unavailable: {reason}");
            }
            return ExitCode::Ok;
        }
    };

    if json_mode {
        let out = serde_json::json!({
            "slug": project.slug,
            "status": project.status,
            "region": project.region,
            "uptime_secs": m.uptime_secs,
            "requests": {
                "total": m.requests.total,
                "ok": m.requests.ok,
                "error": m.requests.error,
                "client_error": m.requests.client_error,
            },
            "jobs": m.jobs.as_ref().map(|j| serde_json::json!({"running": j.running, "pending": j.pending, "failed": j.failed})),
            "realtime": m.realtime.as_ref().map(|r| serde_json::json!({"ws": r.ws, "sse": r.sse})),
            "shards": m.shards.as_ref().map(|s| serde_json::json!({
                "count": s.len(),
                "subscribers": shard_subscribers(s),
            })),
            "disk": m.disk.as_ref().map(|d| serde_json::json!({
                "used_bytes": d.used_bytes,
                "total_bytes": d.total_bytes,
                "used_percent": d.used_percent,
            })),
        });
        println!("{}", serde_json::to_string(&out).unwrap_or_default());
        return ExitCode::Ok;
    }
    println!("{}  ({})", project.slug, project.status);
    println!("  Region:   {}", project.region);
    println!("  Uptime:   {}", fmt_secs(m.uptime_secs));
    match m.requests.client_error {
        Some(client_error) => println!(
            "  Requests: {} total · {} ok · {} client error (4xx) · {} server error (5xx)",
            m.requests.total, m.requests.ok, client_error, m.requests.error
        ),
        None => println!(
            "  Requests: {} total · {} ok · {} error (4xx and 5xx)",
            m.requests.total, m.requests.ok, m.requests.error
        ),
    }
    if let Some(j) = &m.jobs {
        println!(
            "  Jobs:     {} running · {} pending · {} failed",
            j.running, j.pending, j.failed
        );
    }
    if let Some(r) = &m.realtime {
        println!("  Realtime: {} WS · {} SSE", r.ws, r.sse);
    }
    if let Some(s) = &m.shards {
        println!(
            "  Shards:   {} running · {} subscribers",
            s.len(),
            shard_subscribers(s)
        );
    }
    if let Some(d) = &m.disk {
        println!("  Disk:     {}", fmt_disk(d));
    }
    ExitCode::Ok
}

fn fmt_disk(d: &Disk) -> String {
    let gib = |b: u64| b as f64 / (1024.0 * 1024.0 * 1024.0);
    let mut line = format!(
        "{:.1} GiB used of {:.1} GiB ({:.1}%)",
        gib(d.used_bytes),
        gib(d.total_bytes),
        d.used_percent
    );
    if d.used_percent > 90.0 {
        line.push_str(" · writes fail when the disk is full");
    }
    line
}

fn shard_subscribers(shards: &[Shard]) -> u64 {
    shards.iter().map(|s| s.stats.subscribers).sum()
}

fn fmt_secs(s: u64) -> String {
    if s < 60 {
        return format!("{s}s");
    }
    if s < 3600 {
        return format!("{}m {}s", s / 60, s % 60);
    }
    if s < 86_400 {
        return format!("{}h {}m", s / 3600, (s % 3600) / 60);
    }
    format!("{}d {}h", s / 86_400, (s % 86_400) / 3600)
}

fn creds_arg(c: &Credentials) -> &Credentials {
    c
}

fn resolve_project(creds: &Credentials, slug: &str) -> Result<ProjectForCli, String> {
    #[derive(serde::Serialize)]
    struct Args<'a> {
        slug: &'a str,
    }
    post_json(creds, "/api/fn/getProjectForCli", &Args { slug })
        .map_err(|e| format!("Could not resolve project \"{slug}\": {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_reads_from_metrics_and_formats() {
        let m: Metrics = serde_json::from_value(serde_json::json!({
            "requests": {"total": 0, "ok": 0, "error": 0},
            "disk": {
                "path": "/data/pylon.db",
                "total_bytes": 3_221_225_472u64,
                "used_bytes": 3_113_851_290u64,
                "available_bytes": 107_374_182u64,
                "used_percent": 96.7,
            },
        }))
        .unwrap();
        let d = m.disk.as_ref().unwrap();
        assert_eq!(
            fmt_disk(d),
            "2.9 GiB used of 3.0 GiB (96.7%) · writes fail when the disk is full"
        );
        let old: Metrics = serde_json::from_value(serde_json::json!({
            "requests": {"total": 0, "ok": 0, "error": 0},
        }))
        .unwrap();
        assert!(old.disk.is_none());
    }
}
