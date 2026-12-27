use super::*;
use std::{
    collections::HashMap,
    net::Ipv4Addr,
    sync::{Arc, LazyLock, Mutex},
    time::Instant,
};
use tokio::sync::RwLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Service {
    Tunnel,
    Registry,
    Auth,
    Layers,
    Web,
}
pub fn service(host: &str) -> Service {
    match host {
        "registry-1.docker.io" => Service::Registry,
        "auth.docker.io" => Service::Auth,
        "production.cloudflare.docker.com" | "production.cloudfront.docker.com" => Service::Layers,
        _ if host.ends_with(".r2.cloudflarestorage.com") => Service::Layers,
        _ => Service::Web,
    }
}
#[derive(Default, Clone, Copy)]
struct State {
    failures: u8,
    latency: u64,
    last: Option<Instant>,
}
impl State {
    fn down(&self) -> bool {
        self.failures >= 2
            && self
                .last
                .is_some_and(|t| t.elapsed() < Duration::from_secs(45))
    }
    fn record(&mut self, ok: bool, elapsed: Duration) {
        self.last = Some(Instant::now());
        if ok {
            self.failures = 0;
            let ms = elapsed.as_millis() as u64 + 1;
            self.latency = if self.latency == 0 {
                ms
            } else {
                (3 * self.latency + ms) / 4
            };
        } else {
            self.failures = self.failures.saturating_add(1);
        }
    }
}
type Table = HashMap<(Service, Ipv4Addr), State>;
static HEALTH: LazyLock<Mutex<Table>> = LazyLock::new(|| Mutex::new(Table::new()));
pub fn record(s: Service, ip: Ipv4Addr, ok: bool, elapsed: Duration) {
    let mut table = HEALTH.lock().unwrap();
    let state = table.entry((s, ip)).or_default();
    let before = state.down();
    state.record(ok, elapsed);
    if before != state.down() {
        eprintln!("health {s:?} {ip} available={}", !state.down());
    }
}
fn sort(table: &Table, s: Service, ips: &mut pool::Pool) {
    let state = |ip: &Ipv4Addr| table.get(&(s, *ip)).copied().unwrap_or_default();
    if ips.iter().any(|ip| !state(ip).down()) {
        ips.retain(|ip| !state(ip).down());
    }
    ips.sort_by_key(|ip| {
        let v = state(ip);
        (
            v.failures,
            if s == Service::Tunnel {
                v.latency / 25
            } else {
                v.latency / 250
            },
        )
    });
}
pub fn routes(s: Service, ips: &[Ipv4Addr], start: usize) -> pool::Pool {
    let mut result = ips.to_vec();
    result.rotate_left(start);
    sort(&HEALTH.lock().unwrap(), s, &mut result);
    result
}
pub async fn monitor(routes: Arc<RwLock<Arc<pool::Pool>>>, sample: String, registry_enabled: bool) {
    loop {
        let ips = routes.read().await.clone();
        HEALTH.lock().unwrap().retain(|(_, ip), _| ips.contains(ip));
        let mut tasks = tokio::task::JoinSet::new();
        for &ip in ips.iter() {
            for service in [Service::Tunnel, Service::Registry, Service::Auth] {
                if !registry_enabled && service != Service::Tunnel {
                    continue;
                }
                let sample = sample.clone();
                tasks.spawn(async move {
                    let begin = Instant::now();
                    let ok = timeout(Duration::from_secs(6), async {
                        if service == Service::Tunnel {
                            pool::probe(&sample, ip).await
                        } else {
                            registry::probe(ip, service).await
                        }
                    })
                    .await
                    .is_ok_and(|r| r.is_ok());
                    record(service, ip, ok, begin.elapsed());
                    eprintln!(
                        "health {service:?} {ip} ok={ok} ms={}",
                        begin.elapsed().as_millis()
                    );
                });
                if tasks.len() >= 12 {
                    let _ = tasks.join_next().await;
                }
            }
        }
        while tasks.join_next().await.is_some() {}
        tokio::time::sleep(Duration::from_secs(15)).await;
    }
}

#[test]
fn failure_isolation_and_recovery() {
    let a = Ipv4Addr::new(192, 0, 2, 1);
    let b = Ipv4Addr::new(192, 0, 2, 2);
    let mut t = Table::new();
    let candidates = |t: &Table, s| {
        let mut p = vec![a, b];
        sort(t, s, &mut p);
        p
    };
    let s = Service::Registry;
    for _ in 0..2 {
        t.entry((s, a)).or_default().record(false, Duration::ZERO);
    }
    assert_eq!(candidates(&t, s), [b]);
    assert_eq!(candidates(&t, Service::Auth), [a, b]);
    for _ in 0..2 {
        t.entry((s, b)).or_default().record(false, Duration::ZERO);
    }
    assert_eq!(candidates(&t, s).len(), 2);
    t.get_mut(&(s, a))
        .unwrap()
        .record(true, Duration::from_millis(100));
    assert_eq!(candidates(&t, s), [a]);
}
