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
const MAX: u64 = 8 * MIB;
static BUFFER: Semaphore = Semaphore::const_new(96 * 1024);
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

struct Source {
    url: Url,
    headers: HeaderMap,
    etag: HeaderValue,
    nodes: Vec<Ipv4Addr>,
}
impl Source {
    async fn read(&self, ip: Ipv4Addr, part: Span) -> Result<Vec<u8>> {
        let mut headers = self.headers.clone();
        headers.insert(
            header::RANGE,
            format!("bytes={}-{}", part.start, part.end - 1).parse()?,
        );
        headers.insert(header::IF_RANGE, self.etag.clone());
        for key in [header::IF_MODIFIED_SINCE, header::IF_NONE_MATCH] {
            headers.remove(key);
        }
        let mut r = registry::request(ip, self.url.clone(), Method::GET, headers).await?;
        ensure!(
            r.status() == 206
                && span(206, r.headers()) == Some(part)
                && r.headers().get(header::ETAG) == Some(&self.etag),
            "inconsistent segment"
        );
        let mut data = Vec::with_capacity(part.len() as usize);
        while let Some(chunk) = r.chunk().await? {
            ensure!(
                data.len() + chunk.len() <= part.len() as usize,
                "excess data"
            );
            data.extend_from_slice(&chunk);
        }
        ensure!(data.len() == part.len() as usize, "short segment");
        Ok(data)
    }
    async fn download(&self, index: usize, part: Span) -> Result<Vec<u8>> {
        for i in 0..self.nodes.len() {
            let ip = self.nodes[(index + i) % self.nodes.len()];
            if let Ok(Ok(data)) = timeout(Duration::from_secs(20), self.read(ip, part)).await {
                return Ok(data);
            }
        }
        bail!("no matching segment")
    }
}

async fn write(socket: &mut TcpStream, b: &[u8]) -> Result<()> {
    timeout(Duration::from_secs(60), socket.write_all(b)).await??;
    Ok(())
}

pub async fn send(
    socket: &mut TcpStream,
    mut r: Response,
    ips: &[Ipv4Addr],
    first: Ipv4Addr,
    headers: HeaderMap,
    get: bool,
) -> Result<()> {
    let host = r.url().host_str().unwrap_or_default().to_owned();
    let plan = (|| {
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
        let width = nodes.len().min(4);
        if width < 2 {
            return None;
        }
        let step = range.step(width as u64);
        let slots = (width - 1) as u32;
        let workers = WORKERS.try_acquire_many(slots).ok()?;
        let memory = BUFFER
            .try_acquire_many(slots * step.div_ceil(1024) as u32)
            .ok()?;
        Some((
            range,
            step,
            Arc::new(Source {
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
    let first_part = rest.take(step);
    let mut jobs = JoinSet::new();
    let mut queue = VecDeque::new();
    let mut index = 1usize;
    let mut original = Some(r);
    loop {
        while queue.len() < width - 1 && rest.len() > 0 {
            let part = rest.take(step);
            let src = src.clone();
            let (tx, rx) = oneshot::channel();
            let id = index;
            jobs.spawn(async move {
                let _ = tx.send(src.download(id, part).await);
            });
            queue.push_back(rx);
            index += 1;
        }
        if let Some(mut initial) = original.take() {
            let mut count = first_part.len() as usize;
            while count > 0 {
                let block = timeout(Duration::from_secs(60), initial.chunk())
                    .await??
                    .context("short prefix")?;
                let n = block.len().min(count);
                write(socket, &block[..n]).await?;
                count -= n;
            }
            continue;
        }
        let Some(rx) = queue.pop_front() else { break };
        let data = rx.await??;
        write(socket, &data).await?;
        while jobs.try_join_next().is_some() {}
    }
    eprintln!("segments host={host} bytes={size} count={index} width={width} step={step}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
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
