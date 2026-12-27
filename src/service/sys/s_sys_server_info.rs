use crate::model::sys::args::aserve_info::*;
use axum::response::sse::{Event, Sse};
use axum::{
    extract::Query,
    response::{IntoResponse, Response},
};
use futures::stream;
use once_cell::sync::Lazy;
use std::sync::Arc;
use std::time::Instant;
use std::{convert::Infallible, time::Duration};
use sysinfo::{Networks, ProcessRefreshKind, ProcessesToUpdate, System};
use tokio::sync::Mutex;
use tokio_stream::StreamExt as _;
use tokio_util::sync::CancellationToken;

const SAMPLE_PERIOD: Duration = Duration::from_secs(2);
static SHUTDOWN: Lazy<CancellationToken> = Lazy::new(CancellationToken::new);

mod trends;
pub use trends::{start_trends, stop_trends};

#[derive(serde::Deserialize)]
pub struct ServerQuery {
    #[serde(default)]
    trends: bool,
}

// The legacy detail stream reads process, disk and memory data only on demand.
#[derive(Default)]
struct Sampler {
    system: System,
    networks: Networks,
    last: Option<(Instant, String)>,
}

static SAMPLER: Lazy<Arc<Mutex<Sampler>>> = Lazy::new(Arc::default);

async fn sample(source: Arc<Mutex<Sampler>>) -> String {
    let mut source = source.lock_owned().await;
    if let Some((time, json)) = &source.last {
        if time.elapsed() < SAMPLE_PERIOD {
            return json.clone();
        }
    }
    tokio::task::spawn_blocking(move || {
        let sampler = &mut *source;
        let info = get_oper_sys_info(&mut sampler.system, &mut sampler.networks);
        let json = serde_json::to_string(&info).unwrap_or_else(|_| "0".to_owned());
        sampler.last = Some((Instant::now(), json.clone()));
        json
    })
    .await
    .unwrap_or_else(|_| "0".to_owned())
}

pub async fn server_event(Query(query): Query<ServerQuery>) -> Response {
    monitor_response(query.trends, SHUTDOWN.clone(), SAMPLER.clone())
}

fn monitor_response(
    trends: bool,
    shutdown: CancellationToken,
    source: Arc<Mutex<Sampler>>,
) -> Response {
    if trends {
        return trends::events(shutdown).into_response();
    }
    let stream = stream::unfold((), move |()| {
        let source = source.clone();
        async move {
            let data = sample(source).await;
            Some((Ok::<_, Infallible>(Event::default().data(data)), ()))
        }
    })
    .throttle(SAMPLE_PERIOD);

    // Stop outside the throttle and sampler lock so neither can delay HTTP drain.
    Sse::new(futures::StreamExt::take_until(
        stream,
        shutdown.cancelled_owned(),
    ))
    .keep_alive(
        axum::response::sse::KeepAlive::new()
            .interval(Duration::from_secs(2))
            .text("keep-alive-text"),
    )
    .into_response()
}

fn get_oper_sys_info(sys: &mut System, networks: &mut Networks) -> SysInfo {
    sys.refresh_cpu_all();
    sys.refresh_memory();
    let pid = sysinfo::Pid::from_u32(std::process::id());
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing()
            .with_memory()
            .with_cpu()
            .with_disk_usage(),
    );
    let server = Server {
        oper_sys_name: System::name().unwrap_or_else(|| "unknown".to_owned()),
        host_name: System::host_name().unwrap_or_else(|| "unknown".to_owned()),
        system_version: System::long_os_version().unwrap_or_else(|| "unknown".to_owned()),
        system_kerne: System::kernel_version().unwrap_or_else(|| "unknown".to_owned()),
    };
    let process = match sys.process(pid) {
        Some(p) => Process {
            name: format!("{}", p.name().display()),
            used_memory: p.memory(),
            used_virtual_memory: p.virtual_memory(),
            cup_usage: p.cpu_usage(),
            start_time: p.start_time(),
            run_time: p.run_time(),
            disk_usage: DiskUsage {
                read_bytes: p.disk_usage().read_bytes,
                total_read_bytes: p.disk_usage().total_read_bytes,
                written_bytes: p.disk_usage().written_bytes,
                total_written_bytes: p.disk_usage().total_written_bytes,
            },
        },
        None => Process {
            ..Default::default()
        },
    };

    let mut network: Vec<Network> = Vec::new();
    networks.refresh(true);
    for (interface_name, data) in networks.iter() {
        network.push(Network {
            name: interface_name.to_string(),
            received: data.received(),
            total_received: data.total_received(),
            transmitted: data.transmitted(),
            total_transmitted: data.total_transmitted(),
        });
    }
    let cpus = sys.cpus();
    let avg_freq: u64 = cpus.iter().map(|c| c.frequency()).sum::<u64>() / cpus.len().max(1) as u64;
    let cpu = Cpu {
        name: cpus
            .first()
            .map(|cpu| cpu.brand().to_owned())
            .unwrap_or_default(),
        arch: std::env::consts::ARCH.to_string(),
        cores: System::physical_core_count()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "Unknown".to_owned()),
        total_use: sys.global_cpu_usage(),
        frequency: avg_freq,
        processors: sys.cpus().len(),
    };
    let load_avg = System::load_average();
    let cpu_load = CpuLoad {
        one: load_avg.one,
        five: load_avg.five,
        fifteen: load_avg.fifteen,
    };
    let memory = Memory {
        total_memory: sys.total_memory(),
        used_memory: sys.used_memory(),
        total_swap: sys.total_swap(),
        used_swap: sys.used_swap(),
    };
    SysInfo {
        sampled_at_ms: trends::now_ms(),
        server,
        cpu,
        memory,
        process,
        network,
        cpu_load,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancellation_interrupts_a_pending_sample_and_suppresses_first_frame() {
        let source = Arc::new(Mutex::new(Sampler::default()));
        let _held = source.lock().await;
        let shutdown = CancellationToken::new();
        let mut frames = monitor_response(false, shutdown.clone(), source.clone())
            .into_body()
            .into_data_stream();
        assert!(
            tokio::time::timeout(Duration::from_millis(20), frames.next())
                .await
                .is_err()
        );
        shutdown.cancel();
        assert!(
            tokio::time::timeout(Duration::from_millis(500), frames.next())
                .await
                .unwrap()
                .is_none()
        );
        for trends in [true, false] {
            let mut closed = monitor_response(trends, shutdown.clone(), source.clone())
                .into_body()
                .into_data_stream();
            assert!(
                tokio::time::timeout(Duration::from_millis(500), closed.next())
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    }

    #[tokio::test]
    async fn open_live_and_trend_clients_do_not_delay_http_shutdown() {
        let stop = CancellationToken::new();
        let token = stop.clone();
        let app = axum::Router::new().route(
            "/monitor",
            axum::routing::get(move |Query(query): Query<ServerQuery>| {
                let shutdown = token.clone();
                async move { monitor_response(query.trends, shutdown, SAMPLER.clone()) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let signal = stop.clone();
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(signal.cancelled_owned())
                .await
                .unwrap()
        });
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        let mut clients = Vec::new();
        for trends in [false, true] {
            let mut response = client
                .get(format!("http://{addr}/monitor?trends={trends}"))
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
            assert!(response.chunk().await.unwrap().is_some());
            clients.push(response);
        }
        stop.cancel();
        tokio::time::timeout(Duration::from_secs(1), server)
            .await
            .expect("an active SSE client blocked shutdown")
            .unwrap();
        for mut response in clients {
            assert!(response.chunk().await.unwrap().is_none());
        }
    }

    #[tokio::test]
    async fn simultaneous_monitors_share_a_sample_and_only_refresh_our_process() {
        let source = Arc::new(Mutex::new(Sampler::default()));
        let (a, b) = tokio::join!(sample(source.clone()), sample(source.clone()));
        assert_eq!(a, b);
        let _: SysInfo = serde_json::from_str(&a).unwrap();
        let state = source.lock().await;
        assert!(state
            .system
            .processes()
            .keys()
            .all(|pid| pid.as_u32() == std::process::id()));
    }
}
