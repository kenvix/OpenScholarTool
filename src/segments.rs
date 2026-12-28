use super::*;
use reqwest::{
    Method, Response,
    header::{self, HeaderMap, HeaderValue},
};
use std::{collections::VecDeque, net::Ipv4Addr, sync::Arc};
use tokio::{
    io::AsyncWriteExt,
    sync::{Semaphore, oneshot},
    task::JoinSet,
};

const MIB: u64 = 1 << 20;
const MAX: u64 = 16 * MIB;

fn width(len: u64, limit: usize) -> usize {
    (len.div_ceil(4 * MIB) as usize).max(2).min(limit)
}

pub(super) fn setting(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|n| (1..=10).contains(n))
        .unwrap_or(default)
}

fn node_limit(ip: Ipv4Addr) -> Arc<Semaphore> {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex, Weak};
    static LIMITS: LazyLock<Mutex<HashMap<Ipv4Addr, Weak<Semaphore>>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    let mut limits = LIMITS.lock().unwrap();
    if let Some(existing) = limits.get(&ip).and_then(Weak::upgrade) {
        return existing;
    }
    limits.retain(|_, s| s.strong_count() > 0);
    let slots = Arc::new(Semaphore::new(10));
    limits.insert(ip, Arc::downgrade(&slots));
    slots
}

static BUFFER: Semaphore = Semaphore::const_new(384 * 1024);
static RAM: Semaphore = Semaphore::const_new(32 * 1024);
static HEDGES: Semaphore = Semaphore::const_new(4);
static WORKERS: Semaphore = Semaphore::const_new(48);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Span {
    start: u64,
    end: u64,
    total: u64,
}
impl Span {
    fn parse(s: &str) -> Option<Self> {
        let (range, total) = s.strip_prefix("bytes ")?.split_once('/')?;
        let (start, last) = range.split_once('-')?;
        let span = Self {
            start: start.parse().ok()?,
            end: last.parse::<u64>().ok()?.checked_add(1)?,
            total: total.parse().ok()?,
        };
        (span.start < span.end && span.end <= span.total).then_some(span)
    }
    fn len(self) -> u64 {
        self.end - self.start
    }
    fn step(self, width: u64) -> u64 {
        self.len().div_ceil(self.len().div_ceil(MAX).max(width))
    }
    fn take(&mut self, n: u64) -> Self {
        let part = Self {
            end: self.start + n.min(self.len()),
            ..*self
        };
        self.start = part.end;
        part
    }
}

fn span(status: u16, h: &HeaderMap) -> Option<Span> {
    if h.contains_key(header::CONTENT_ENCODING)
        || h.get(header::CONTENT_TYPE)
            .is_some_and(|v| v.as_bytes().starts_with(b"multipart/"))
    {
        return None;
    }
    let n = h
        .get(header::CONTENT_LENGTH)?
        .to_str()
        .ok()?
        .parse::<u64>()
        .ok()?;
    match status {
        200 if h
            .get(header::ACCEPT_RANGES)?
            .as_bytes()
            .eq_ignore_ascii_case(b"bytes") =>
        {
            Some(Span {
                start: 0,
                end: n,
                total: n,
            })
        }
        206 => Span::parse(h.get(header::CONTENT_RANGE)?.to_str().ok()?).filter(|s| s.len() == n),
        _ => None,
    }
}

enum Part {
    Memory(Vec<u8>, tokio::sync::SemaphorePermit<'static>),
    #[cfg(target_os = "linux")]
    Disk(tokio::fs::File),
}

#[cfg(target_os = "linux")]
async fn anonymous() -> std::io::Result<tokio::fs::File> {
    let dir = std::env::var_os("SG_SEGMENT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    tokio::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_TMPFILE | libc::O_CLOEXEC)
        .open(dir)
        .await
}

impl Part {
    async fn send(
        self,
        socket: &mut (impl tokio::io::AsyncWrite + Unpin + Send),
        cursor: &mut u64,
        end: u64,
    ) -> Result<Option<bool>> {
        match self {
            Self::Memory(data, _permit) => {
                write(socket, &data).await?;
                *cursor += data.len() as u64;
                Ok(Some(false))
            }
            #[cfg(target_os = "linux")]
            Self::Disk(mut file) => {
                use tokio::io::AsyncReadExt;
                let mut buf = vec![0; 128 * 1024];
                while *cursor < end {
                    let Ok(n) = file.read(&mut buf).await else {
                        return Ok(None);
                    };
                    if n == 0 || n as u64 > end - *cursor {
                        return Ok(None);
                    }
                    write(socket, &buf[..n]).await?;
                    *cursor += n as u64;
                }
                Ok(Some(true))
            }
        }
    }
}

fn tune(window: usize, limit: usize, retried: bool, fetch: Duration, send: Duration) -> usize {
    if retried || fetch > Duration::from_secs(7) || send > fetch.saturating_mul(2) {
        window.saturating_sub(2).max(2)
    } else if send < fetch / 2 {
        (window + 1).min(limit)
    } else {
        window
    }
}
static GOALS: [std::sync::atomic::AtomicUsize; 8] =
    [const { std::sync::atomic::AtomicUsize::new(10) }; 8];

async fn stream_part(
    socket: &mut (impl tokio::io::AsyncWrite + Unpin + Send),
    r: &mut Response,
    skip: u64,
    cursor: &mut u64,
    end: u64,
) -> Result<bool> {
    let mut discard = skip;
    while *cursor < end {
        let Ok(Ok(Some(chunk))) = timeout(Duration::from_secs(20), r.chunk()).await else {
            return Ok(false);
        };
        let offset = discard.min(chunk.len() as u64);
        discard -= offset;
        let n = (chunk.len() as u64 - offset).min(end - *cursor);
        if n > 0 {
            write(socket, &chunk[offset as usize..(offset + n) as usize]).await?;
            *cursor += n;
        }
    }
    Ok(true)
}

fn resume_offset(status: u16, h: &HeaderMap, tag: &HeaderValue, want: Span) -> Option<u64> {
    if h.get(header::ETAG)? != tag || h.contains_key(header::CONTENT_ENCODING) {
        return None;
    }
    match status {
        206 if span(206, h) == Some(want) => Some(0),
        200 if h
            .get(header::CONTENT_LENGTH)?
            .to_str()
            .ok()?
            .parse::<u64>()
            .ok()?
            == want.total =>
        {
            Some(want.start)
        }
        _ => None,
    }
}

async fn receive<W: tokio::io::AsyncWrite + Unpin>(
    mut r: Response,
    mut writer: W,
    len: u64,
) -> Result<()> {
    let mut remaining = len;
    while let Some(chunk) = r.chunk().await? {
        remaining = remaining
            .checked_sub(chunk.len() as u64)
            .context("excess segment data")?;
        writer.write_all(&chunk).await?;
    }
    ensure!(remaining == 0, "short segment");
    writer.flush().await?;
    Ok(())
}

struct Source {
    group: Arc<scheduler::Group>,
    url: Url,
    headers: HeaderMap,
    etag: HeaderValue,
    nodes: Vec<Ipv4Addr>,
}
impl Source {
    async fn resume(&self, socket: &mut (impl tokio::io::AsyncWrite + Unpin + Send), mut want: Span) -> Result<()> {
        self.group.feedback(true);
        let _slot = self.group.acquire().await;
        eprintln!("segments resume start={} end={}", want.start, want.end);
        for &ip in self.nodes.iter().cycle().take(self.nodes.len().max(2) * 2) {
            let mut h = self.headers.clone();
            h.remove(header::IF_MODIFIED_SINCE);
            h.remove(header::IF_NONE_MATCH);
            h.insert(
                header::RANGE,
                format!("bytes={}-{}", want.start, want.end - 1).parse()?,
            );
            h.insert(header::IF_RANGE, self.etag.clone());
            let Ok(Ok(mut r)) = timeout(
                Duration::from_secs(10),
                registry::request(ip, self.url.clone(), Method::GET, h),
            )
            .await
            else {
                continue;
            };
            let Some(skip) = resume_offset(r.status().as_u16(), r.headers(), &self.etag, want)
            else {
                continue;
            };
            if stream_part(socket, &mut r, skip, &mut want.start, want.end).await? {
                return Ok(());
            }
        }
        bail!("no upstream with matching file version")
    }

    async fn read(&self, ip: Ipv4Addr, part: Span, disk: bool) -> Result<Part> {
        let mut headers = self.headers.clone();
        headers.insert(
            header::RANGE,
            format!("bytes={}-{}", part.start, part.end - 1).parse()?,
        );
        headers.insert(header::IF_RANGE, self.etag.clone());
        for key in [header::IF_MODIFIED_SINCE, header::IF_NONE_MATCH] {
            headers.remove(key);
        }
        let r = registry::request(ip, self.url.clone(), Method::GET, headers).await?;
        ensure!(
            r.status() == 206
                && span(206, r.headers()) == Some(part)
                && r.headers().get(header::ETAG) == Some(&self.etag),
            "inconsistent segment"
        );
        #[cfg(target_os = "linux")]
        if disk && let Ok(mut f) = anonymous().await {
            use tokio::io::{AsyncSeekExt, BufWriter};
            receive(r, BufWriter::with_capacity(128 * 1024, &mut f), part.len()).await?;
            f.rewind().await?;
            return Ok(Part::Disk(f));
        }
        let _ = disk;
        let budget = RAM.try_acquire_many(part.len().div_ceil(1024) as u32)?;
        let mut data = Vec::with_capacity(part.len() as usize);
        receive(r, &mut data, part.len()).await?;
        Ok(Part::Memory(data, budget))
    }
    async fn hedge(&self, index: usize, part: Span) -> Result<Part> {
        let _slot = self.group.spare().context("file at capacity")?;
        let _hedge = HEDGES.try_acquire()?;
        let _slot = WORKERS.try_acquire()?;
        let _budget = BUFFER.try_acquire_many(part.len().div_ceil(1024) as u32)?;
        let ip = self.nodes[(index + 1) % self.nodes.len()];
        let _node = node_limit(ip).try_acquire_owned()?;
        self.read(ip, part, true).await
    }
    async fn download(&self, index: usize, part: Span) -> Result<(Part, bool)> {
        let _slot = self.group.acquire().await;
        for i in 0..self.nodes.len().max(2) {
            let ip = self.nodes[(index + i) % self.nodes.len()];
            let _permit =
                timeout(Duration::from_secs(15), node_limit(ip).acquire_owned()).await??;
            if let Ok(Ok(data)) =
                timeout(Duration::from_secs(20), self.read(ip, part, i == 0)).await
            {
                return Ok((data, i != 0));
            }
        }
        bail!("no matching segment")
    }
}

async fn write(socket: &mut (impl tokio::io::AsyncWrite + Unpin + Send), b: &[u8]) -> Result<()> {
    timeout(Duration::from_secs(60), socket.write_all(b)).await??;
    Ok(())
}

pub async fn send(
    socket: &mut (impl tokio::io::AsyncWrite + Unpin + Send),
    mut r: Response,
    ips: &[Ipv4Addr],
    first: Ipv4Addr,
    headers: HeaderMap,
    get: bool,
) -> Result<()> {
    let host = r.url().host_str().unwrap_or_default().to_owned();
    let client = r.extensions_mut().remove::<Arc<scheduler::Client>>();
    let plan = (|| {
        let group = client.as_ref()?.0.clone();
        if !get
            || host == "auth.docker.io"
            || (host == "registry-1.docker.io" && !r.url().path().contains("/blobs/"))
        {
            return None;
        }
        let range = span(r.status().as_u16(), r.headers())?;
        if range.len() < 4 * MIB {
            return None;
        }
        let tag = r.headers().get(header::ETAG)?.clone();
        if tag.as_bytes().len() < 2
            || !tag.as_bytes().starts_with(b"\"")
            || !tag.as_bytes().ends_with(b"\"")
        {
            return None;
        }
        let mut nodes = health::routes(health::service(&host), ips, 0);
        nodes.retain(|ip| *ip != first);
        nodes.insert(0, first);
        nodes.truncate(setting("SG_SEGMENT_NODES", 10));
        let limit = group.share();
        let width = if r.status() == 206 && range.len() <= range.total / 4 {
            width(range.len(), limit.min(2))
        } else {
            width(range.len(), limit)
        };
        // Preserve exact-offset recovery even when the client supplies all parallelism.
        let step = if width == 1 {
            range.len()
        } else {
            range.step(width as u64)
        };
        let slots = width.min(range.len().div_ceil(step) as usize - 1) as u32;
        let workers = WORKERS.try_acquire_many(slots).ok()?;
        let memory = BUFFER
            .try_acquire_many(slots * step.div_ceil(1024) as u32)
            .ok()?;
        Some((
            range,
            step,
            Arc::new(Source {
                group,
                url: r.url().clone(),
                headers,
                etag: tag,
                nodes,
            }),
            width,
            workers,
            memory,
        ))
    })();
    let Some((mut rest, step, src, width, _workers, _memory)) = plan else {
        while let Some(chunk) = timeout(Duration::from_secs(120), r.chunk()).await?? {
            write(socket, &chunk).await?;
        }
        return Ok(());
    };
    let size = rest.len();
    let key = match health::service(&host) {
        health::Service::Layers => 0,
        health::Service::Registry => 1,
        _ if host == "release-assets.githubusercontent.com" => 2,
        _ => 3,
    };
    let goal = &GOALS[key * 2 + usize::from(src.nodes.len() == 1)];
    use std::sync::atomic::Ordering::Relaxed;
    let mut window = width.min(goal.load(Relaxed));
    let initial_window = window;
    let mut cursor = rest.start;
    let node_count = src.nodes.len().min(width);
    let first_part = rest.take(step);
    let mut jobs = JoinSet::new();
    let mut queue = VecDeque::new();
    let mut disk_parts = 0usize;
    let mut index = 1usize;
    let mut original = Some(r);
    loop {
        let share = window.min(src.group.share());
        while queue.len() < share.saturating_sub(usize::from(original.is_some())) && rest.len() > 0
        {
            let part = rest.take(step);
            let src = src.clone();
            let (tx, rx) = oneshot::channel();
            let id = index;
            jobs.spawn(async move {
                let begin = std::time::Instant::now();
                let download = src.download(id, part).await;
                let _ = tx.send((download, begin.elapsed()));
            });
            queue.push_back((part, id, rx));
            index += 1;
        }
        if let Some(mut initial) = original.take() {
            if !stream_part(socket, &mut initial, 0, &mut cursor, first_part.end).await? {
                drop(initial);
                jobs.abort_all();
                drop(queue);
                return src
                    .resume(
                        socket,
                        Span {
                            start: cursor,
                            ..rest
                        },
                    )
                    .await;
            }
            continue;
        }
        let Some((part, id, mut rx)) = queue.pop_front() else {
            break;
        };
        // Only hedge a part blocking ordered delivery, keeping speculative work bounded.
        let wait = async {
            let begin = std::time::Instant::now();
            let delay = Duration::from_millis(900 + part.len() / 16384);
            tokio::select! {
                biased;
                result=&mut rx=>result,
                _=tokio::time::sleep(delay)=>{
                    tokio::select! {
                        biased;
                        result=&mut rx=>result,
                        backup=src.hedge(id,part)=>match backup{
                            Ok(data)=>Ok((Ok((data,true)),begin.elapsed())),
                            Err(_)=>rx.await,
                        }
                    }
                }
            }
        };
        let Ok(Ok((Ok((data, retried)), fetch))) = timeout(Duration::from_secs(10), wait).await
        else {
            jobs.abort_all();
            drop(queue);
            if width >= goal.load(Relaxed) {
                goal.store(window.saturating_sub(2).max(2), Relaxed);
            }
            return src
                .resume(
                    socket,
                    Span {
                        start: cursor,
                        ..rest
                    },
                )
                .await;
        };
        let begin = std::time::Instant::now();
        match data.send(socket, &mut cursor, part.end).await? {
            Some(true) => disk_parts += 1,
            Some(false) => {}
            None => {
                jobs.abort_all();
                drop(queue);
                return src
                    .resume(
                        socket,
                        Span {
                            start: cursor,
                            ..rest
                        },
                    )
                    .await;
            }
        }
        let next = tune(window, width, retried, fetch, begin.elapsed());
        src.group.feedback(next < window || retried);
        if width >= goal.load(Relaxed) {
            goal.store(
                if next < window {
                    next
                } else {
                    (next + 1).min(10)
                },
                Relaxed,
            );
        }
        window = next;
        while jobs.try_join_next().is_some() {}
    }
    ensure!(cursor == rest.end, "incomplete transfer");
    eprintln!(
        "segments host={host} bytes={size} count={index} width={width} window={initial_window}->{window} step={step} disk_parts={disk_parts} nodes={node_count}"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn anonymous_cache_has_no_directory_entry() {
        use std::os::unix::fs::MetadataExt;
        let Ok(file) = anonymous().await else {
            return;
        };
        assert_eq!(file.metadata().await.unwrap().nlink(), 0);
    }
    #[test]
    fn resume_must_match_version_and_position() {
        let tag = HeaderValue::from_static("\"v1\"");
        let mut h = HeaderMap::new();
        let want = Span {
            start: 37,
            end: 80,
            total: 100,
        };
        h.insert(header::ETAG, tag.clone());
        h.insert(header::CONTENT_LENGTH, "43".parse().unwrap());
        h.insert(header::CONTENT_RANGE, "bytes 37-79/100".parse().unwrap());
        assert_eq!(resume_offset(206, &h, &tag, want), Some(0));
        assert_eq!(
            resume_offset(206, &h, &tag, Span { start: 38, ..want }),
            None
        );
        h.insert(header::CONTENT_LENGTH, "100".parse().unwrap());
        assert_eq!(resume_offset(200, &h, &tag, want), Some(37));
        h.insert(header::ETAG, "v2".parse().unwrap());
        assert_eq!(resume_offset(200, &h, &tag, want), None);
    }
    #[test]
    fn adaptive_width() {
        assert_eq!(tune(8, 10, true, Duration::from_secs(1), Duration::ZERO), 6);
        assert_eq!(
            tune(6, 10, false, Duration::from_secs(1), Duration::ZERO),
            7
        );
        assert_eq!(
            tune(8, 10, false, Duration::from_secs(1), Duration::from_secs(4)),
            6
        );
        assert_eq!(width(4 * MIB, 10), 2);
        assert_eq!(width(10 * MIB, 10), 3);
        assert_eq!(width(32 * MIB, 10), 8);
        assert_eq!(width(96 * MIB, 10), 10);
        assert_eq!(width(96 * MIB, 1), 1);
    }
    #[test]
    fn adjacent_ranges() {
        for size in [4 * MIB, 10 * MIB + 3, 32 * MIB, 109547120] {
            let mut span = Span {
                start: 375,
                end: 375 + size,
                total: 500 + size,
            };
            let step = span.step(4);
            let mut offset = 375;
            while span.len() > 0 {
                let p = span.take(step);
                assert_eq!(offset, p.start);
                assert!(p.len() <= MAX && p.len() > 0);
                offset = p.end;
            }
            assert_eq!(offset, 375 + size);
        }
    }
    #[test]
    fn reject_invalid_ranges() {
        for text in [
            "bytes 9-5/10",
            "bytes 0-10/10",
            "bytes */10",
            "bytes 0-18446744073709551615/10",
        ] {
            assert!(Span::parse(text).is_none());
        }
        let mut h = HeaderMap::new();
        h.insert(header::CONTENT_RANGE, "bytes 6-8/20".parse().unwrap());
        h.insert(header::CONTENT_LENGTH, "4".parse().unwrap());
        assert!(span(206, &h).is_none());
        h.insert(header::CONTENT_LENGTH, "3".parse().unwrap());
        assert_eq!(span(206, &h).unwrap().start, 6);
        h.insert(header::CONTENT_ENCODING, "gzip".parse().unwrap());
        assert!(span(206, &h).is_none());
    }
}
