use super::*;
use std::{net::Ipv4Addr, time::Instant};
use tokio::task::JoinSet;

// No client bytes enter the race. Dropping the set closes all losing sockets.
async fn race<T, F, Fut>(ips: &[Ipv4Addr], start: usize, dial: F) -> Option<(T, usize)>
where
    T: Send + 'static,
    F: Fn(Ipv4Addr) -> Fut,
    Fut: Future<Output = Option<T>> + Send + 'static,
{
    let mut jobs = JoinSet::new();
    let mut tried = Vec::with_capacity(ips.len());
    let mut width = 2;
    loop {
        while jobs.len() < width && tried.len() < ips.len() {
            let ready = health::routes(health::Service::Tunnel, ips, start);
            let next = ready.into_iter().find(|ip| !tried.contains(ip));
            // Only revisit quarantined candidates if all preferred attempts failed.
            let Some(ip) = next.or_else(|| {
                if jobs.is_empty() {
                    ips.iter().copied().find(|ip| !tried.contains(ip))
                } else {
                    None
                }
            }) else {
                break;
            };
            tried.push(ip);
            jobs.spawn(dial(ip));
        }
        if jobs.is_empty() {
            return None;
        }
        tokio::select! {
            result = jobs.join_next() => {
                if let Some(Ok(Some(winner))) = result {
                    return Some((winner,tried.len()));
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(250)), if width == 2 && tried.len()<ips.len() => {
                width = 3;
            }
        }
    }
}

pub async fn connect(host: &str, ips: &[Ipv4Addr], c: &Config) -> Option<(TcpStream, usize)> {
    let start = pool::index(host, ips.len(), c.allow_all);
    let limit = c.dial().min(Duration::from_secs(3));
    let probe = c.fallback.then(|| host.to_owned());
    let future = race(ips, start, |ip| {
        let probe = probe.clone();
        async move {
            let begin = Instant::now();
            let attempt = async {
                if let Some(name) = probe {
                    pool::probe(&name, ip).await?;
                }
                Ok::<_, anyhow::Error>(TcpStream::connect((ip, 443)).await?)
            };
            let socket = timeout(limit, attempt).await.ok().and_then(Result::ok);
            if socket.is_none() {
                health::record(health::Service::Tunnel, ip, false, begin.elapsed());
            }
            socket
        }
    });
    timeout(c.dial(), future).await.ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::sync::Barrier;
    #[tokio::test]
    async fn two_candidates_start_before_either_finishes() {
        let ips = [10, 11].map(|v| Ipv4Addr::new(192, 0, 2, v));
        let gate = Arc::new(Barrier::new(2));
        let winner = race(&ips, 0, |ip| {
            let gate = gate.clone();
            async move {
                gate.wait().await;
                if ip == ips[0] {
                    std::future::pending::<()>().await;
                }
                Some(ip)
            }
        });
        assert_eq!(
            timeout(Duration::from_secs(2), winner).await.unwrap(),
            Some((ips[1], 2))
        );
    }
    #[tokio::test]
    async fn third_candidate_rescues_stalled_pair() {
        let ips = [21, 22, 23].map(|v| Ipv4Addr::new(192, 0, 2, v));
        let winner = race(&ips, 0, |ip| async move {
            if ip != ips[2] {
                std::future::pending::<()>().await;
            }
            Some(ip)
        });
        assert_eq!(
            timeout(Duration::from_secs(2), winner).await.unwrap(),
            Some((ips[2], 3))
        );
        assert_eq!(race(&ips, 0, |_| async { None::<()> }).await, None);
        assert_eq!(
            race(&ips[..1], 0, |ip| async move { Some(ip) }).await,
            Some((ips[0], 1))
        );
    }
}
