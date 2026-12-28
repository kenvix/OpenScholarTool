use super::*;
use reqwest::{Client, Method, Response, StatusCode, header::HeaderMap};
use std::{
    net::Ipv4Addr,
    sync::atomic::{AtomicUsize, Ordering},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

static NEXT: AtomicUsize = AtomicUsize::new(0);

fn allowed(host: &str, path: &str) -> bool {
    if !path.starts_with('/') || path.starts_with("//") || path.contains(['\\', '#']) {
        return false;
    }
    if matches!(
        host,
        "github.com"
            | "api.github.com"
            | "raw.githubusercontent.com"
            | "objects.githubusercontent.com"
            | "release-assets.githubusercontent.com"
            | "codeload.github.com"
            | "huggingface.co"
            | "hf.co"
    ) || ((host.ends_with(".hf.co") || host.ends_with(".huggingface.co"))
        && host
            .bytes()
            .all(|v| v.is_ascii_alphanumeric() || b".-".contains(&v)))
    {
        return true;
    }
    match host {
        "registry-1.docker.io" => path.starts_with("/v2/"),
        "auth.docker.io" => path.split('?').next() == Some("/token"),
        "production.cloudflare.docker.com" | "production.cloudfront.docker.com" => true,
        _ => {
            host.ends_with(".r2.cloudflarestorage.com")
                && host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
        }
    }
}

fn retry(status: StatusCode) -> bool {
    matches!(status.as_u16(), 500 | 502 | 503 | 504)
}

pub(super) async fn request(
    ip: Ipv4Addr,
    url: Url,
    method: Method,
    headers: HeaderMap,
) -> Result<Response> {
    let mut builder = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .tls_built_in_root_certs(false)
        .resolve(url.host_str().context("missing host")?, (ip, 443).into());
    for cert in reqwest::Certificate::from_pem_bundle(ROOTS.as_bytes())? {
        builder = builder.add_root_certificate(cert);
    }
    Ok(builder
        .build()?
        .request(method, url)
        .headers(headers)
        .send()
        .await?)
}

pub async fn probe(ip: Ipv4Addr, service: health::Service) -> Result<()> {
    let auth = service == health::Service::Auth;
    let url = if auth {
        "https://auth.docker.io/"
    } else {
        "https://registry-1.docker.io/v2/"
    };
    let response = request(ip, Url::parse(url)?, Method::GET, HeaderMap::new()).await?;
    let code = response.status().as_u16();
    ensure!(
        if auth {
            matches!(code, 200 | 301 | 302 | 401 | 404)
        } else {
            matches!(code, 200 | 401)
        },
        "unexpected registry status"
    );
    Ok(())
}

fn initial_width(host: &str, path: &str, nodes: usize) -> usize {
    let metadata = host == "auth.docker.io"
        || (host == "registry-1.docker.io"
            && !path.split('?').next().unwrap_or("").contains("/blobs/"));
    nodes.min(if metadata { 2 } else { 1 })
}

fn choose(
    healthy: &[Ipv4Addr],
    all: &[Ipv4Addr],
    active: &[Ipv4Addr],
    tried: &[Ipv4Addr],
) -> Option<Ipv4Addr> {
    let free = |ip: &&Ipv4Addr| !active.contains(ip);
    healthy
        .iter()
        .filter(free)
        .min_by_key(|ip| tried.iter().filter(|past| past == ip).count())
        .or_else(|| {
            all.iter()
                .filter(free)
                .min_by_key(|ip| tried.iter().filter(|past| past == ip).count())
        })
        .copied()
}

fn if_range_matches(request: &HeaderMap, response: &HeaderMap) -> bool {
    let Some(value) = request.get("if-range") else {
        return true;
    };
    let bytes = value.as_bytes();
    if bytes.starts_with(b"W/") {
        return false;
    }
    if bytes.starts_with(b"\"") {
        return response.get("etag") == Some(value);
    }
    response.get("last-modified") == Some(value)
}

fn resolve_download(url: &mut Url) {
    if !matches!(url.host_str(), Some("huggingface.co" | "hf.co"))
        || !url
            .query_pairs()
            .any(|(key, value)| key == "download" && (value == "true" || value == "1"))
    {
        return;
    }
    let mut parts: Vec<_> = url.path().split('/').collect();
    let i = if matches!(parts.get(1), Some(&"datasets" | &"spaces" | &"models")) {
        4
    } else {
        3
    };
    if parts.get(i) == Some(&"blob") && parts.len() > i + 2 {
        parts[i] = "resolve";
        let path = parts.join("/");
        url.set_path(&path);
    }
}

async fn fetch(
    raw: &[u8],
    ips: &[Ipv4Addr],
    strip: bool,
) -> Result<(Response, Ipv4Addr, HeaderMap, bool)> {
    let first = fetch_validated(raw, ips, strip).await?;
    let origin = first.0.url();
    if !matches!(origin.host_str(), Some("huggingface.co" | "hf.co"))
        || !origin.path().contains("/resolve/")
        || !matches!(first.0.status().as_u16(), 302 | 307)
    {
        return Ok(first);
    }
    let Some(dest) = first
        .0
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| Url::parse(s).ok())
    else {
        return Ok(first);
    };
    let host = dest.host_str().unwrap_or("");
    if dest.scheme() != "https"
        || !host.ends_with(".hf.co")
        || !dest.path().starts_with("/xet-bridge-")
        || dest.port().is_some()
        || !dest.username().is_empty()
        || dest.password().is_some()
    {
        return Ok(first);
    }
    let method = if first.3 { "GET" } else { "HEAD" };
    let mut next = format!(
        "{method} {} HTTP/1.1\r\nHost: {host}\r\n",
        &dest[url::Position::BeforePath..url::Position::AfterQuery]
    )
    .into_bytes();
    for key in [
        "accept",
        "range",
        "if-range",
        "if-modified-since",
        "if-none-match",
    ] {
        if let Some(v) = first.2.get(key) {
            next.extend_from_slice(key.as_bytes());
            next.extend_from_slice(b": ");
            next.extend_from_slice(v.as_bytes());
            next.extend_from_slice(b"\r\n");
        }
    }
    next.extend_from_slice(b"\r\n");
    drop(first);
    // The upstream supplied this signed Xet URL. Only download headers were copied.
    fetch_validated(&next, ips, strip).await
}

async fn fetch_validated(
    raw: &[u8],
    ips: &[Ipv4Addr],
    strip: bool,
) -> Result<(Response, Ipv4Addr, HeaderMap, bool)> {
    let first = fetch_once(raw, ips, false, strip).await?;
    if !matches!(first.0.status().as_u16(), 206 | 416)
        || if_range_matches(&first.2, first.0.headers())
    {
        return Ok(first);
    }
    drop(first);
    let full = fetch_once(raw, ips, true, strip).await?;
    ensure!(full.0.status() != 206, "unexpected partial representation");
    Ok(full)
}

async fn fetch_once(
    raw: &[u8],
    ips: &[Ipv4Addr],
    full: bool,
    strip: bool,
) -> Result<(Response, Ipv4Addr, HeaderMap, bool)> {
    let mut fields = [httparse::EMPTY_HEADER; 64];
    let mut req = httparse::Request::new(&mut fields);
    ensure!(req.parse(raw)?.is_complete(), "incomplete header");
    let method = match req.method {
        Some("GET") => Method::GET,
        Some("HEAD") => Method::HEAD,
        _ => bail!("unsupported method"),
    };
    let host = req
        .headers
        .iter()
        .find(|h| h.name.eq_ignore_ascii_case("host"))
        .context("Host required")?;
    let host = std::str::from_utf8(host.value)?;
    let path = req.path.context("path required")?;
    ensure!(
        allowed(host, path) && !ips.is_empty(),
        "invalid registry route"
    );
    let mut url = Url::parse(&format!("https://{host}{path}"))?;
    resolve_download(&mut url);
    ensure!(
        url.host_str() == Some(host) && allowed(host, url.path()),
        "invalid normalized path"
    );
    let mut headers = HeaderMap::new();
    let hop: Vec<_> = req
        .headers
        .iter()
        .filter(|h| h.name.eq_ignore_ascii_case("connection"))
        .flat_map(|h| h.value.split(|c| *c == b','))
        .map(|v| v.trim_ascii())
        .collect();
    for h in req.headers.iter() {
        if hop
            .iter()
            .any(|name| name.eq_ignore_ascii_case(h.name.as_bytes()))
        {
            continue;
        }
        let key = h.name.to_ascii_lowercase();
        if anonymous::forward(&key, host, h.value, strip) {
            headers.append(
                reqwest::header::HeaderName::from_bytes(key.as_bytes())?,
                h.value.try_into()?,
            );
        }
    }
    if strip && host == "registry-1.docker.io" {
        anonymous::authorize(&url, ips, &mut headers).await?;
    }
    if full {
        headers.remove("range");
        headers.remove("if-range");
    }
    let client = (method == Method::GET
        && host != "auth.docker.io"
        && (host != "registry-1.docker.io" || url.path().contains("/blobs/")))
    .then(|| scheduler::join(&url));
    let start = NEXT.fetch_add(1, Ordering::Relaxed) % ips.len();
    let service = health::service(host);
    let ready = health::routes(service, ips, start);
    let mut pending = tokio::task::JoinSet::<(
        Ipv4Addr,
        std::result::Result<Result<Response>, tokio::time::error::Elapsed>,
    )>::new();
    let launch = |ip: Ipv4Addr, slot: Option<std::sync::Arc<scheduler::Slot>>| {
        let future = request(ip, url.clone(), method.clone(), headers.clone());
        async move {
            let begin = std::time::Instant::now();
            let mut result = timeout(Duration::from_secs(7), future).await;
            if let (Some(slot), Ok(Ok(response))) = (slot, &mut result) {
                response.extensions_mut().insert(slot);
            }
            let ok = matches!(&result, Ok(Ok(r)) if !retry(r.status()));
            health::record(service, ip, ok, begin.elapsed());
            (ip, result)
        }
    };
    let initial = if client.is_some() {
        1
    } else {
        initial_width(host, path, ready.len())
    };
    let mut sent = initial;
    let mut active = ready[..initial].to_vec();
    let mut tried = active.clone();
    for &ip in &active {
        let slot = match &client {
            Some(c) => Some(c.0.acquire().await),
            None => None,
        };
        pending.spawn(launch(ip, slot));
    }
    let delay = Duration::from_millis(if sent == 2 { 1100 } else { 1800 });
    let mut next = tokio::time::Instant::now() + delay;
    let attempts = (ips.len() * 3).min(9);
    loop {
        tokio::select! {
            biased;
            Some(result) = pending.join_next(), if !pending.is_empty() => {
                let (ip, outcome) = result?;
                active.retain(|v| *v!=ip);
                match outcome {
                    Ok(Ok(response)) if !retry(response.status()) => {
                        eprintln!("registry {host} {ip} {} attempts={sent} initial={}", response.status(), initial);
                        let mut response=response;
                        if let Some(client)=client {response.extensions_mut().insert(std::sync::Arc::new(client));}
                        return Ok((response,ip,headers,method==Method::GET));
                    }
                    Ok(Ok(response)) => eprintln!("registry {host} {ip} {}", response.status()),
                    _ => eprintln!("registry {host} {ip} connection failed or timed out"),
                }
                if pending.is_empty() {
                    ensure!(sent < attempts, "all academic routes failed");
                    next = tokio::time::Instant::now();
                }
            }
            _ = tokio::time::sleep_until(next), if sent < attempts && pending.len() < ips.len().min(3) => {
                let ready = health::routes(service,ips,start);
                let ip = choose(&ready,ips,&active,&tried).context("no idle node")?;
                let slot=match &client {
                    None=>None,
                    Some(c) if pending.is_empty()=>Some(c.0.acquire().await),
                    Some(c)=>match c.0.spare(){
                        Some(s)=>Some(s),
                        None=>{next=tokio::time::Instant::now()+delay;continue;}
                    }
                };
                active.push(ip);
                tried.push(ip);
                pending.spawn(launch(ip,slot));
                sent += 1;
                next = tokio::time::Instant::now()+delay;
            }
        }
    }
}

pub async fn handle(
    mut socket: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send,
    ips: std::sync::Arc<pool::Pool>,
    strip: bool,
) -> Result<()> {
    let mut raw = Vec::with_capacity(4096);
    timeout(Duration::from_secs(5), async {
        while !raw.ends_with(b"\r\n\r\n") {
            ensure!(
                raw.len() < 32768 && socket.read_buf(&mut raw).await? > 0,
                "invalid header"
            );
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    if strip {
        let mut fields = [httparse::EMPTY_HEADER; 64];
        let mut req = httparse::Request::new(&mut fields);
        ensure!(req.parse(&raw)?.is_complete(), "incomplete request");
        let host = req
            .headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case("host"))
            .context("Host required")?
            .value;
        if host == b"auth.docker.io" {
            socket
                .write_all(
                    b"HTTP/1.1 404 Not Found\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
                )
                .await?;
            return Ok(());
        }
        if host == b"registry-1.docker.io"
            && matches!(req.method, Some("GET" | "HEAD"))
            && req.path.and_then(|p| p.split('?').next()) == Some("/v2/")
        {
            socket.write_all(b"HTTP/1.1 200 OK\r\nDocker-Distribution-Api-Version: registry/2.0\r\nContent-Type: application/json\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: 2\r\n\r\n").await?;
            if req.method == Some("GET") {
                socket.write_all(b"{}").await?;
            }
            return Ok(());
        }
    }
    let (response, ip, headers, get) = match fetch(&raw, &ips, strip).await {
        Ok(r) => r,
        Err(_) => {
            socket
                .write_all(
                    b"HTTP/1.1 502 Bad Gateway\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
                )
                .await?;
            return Ok(());
        }
    };
    if strip && response.status() == 401 {
        socket
            .write_all(b"HTTP/1.1 403 Forbidden\r\nConnection: close\r\nContent-Length: 0\r\n\r\n")
            .await?;
        return Ok(());
    }
    let mut out = format!("HTTP/1.1 {}\r\nConnection: close\r\n", response.status()).into_bytes();
    for (key, value) in response.headers() {
        if strip && key.as_str() == "www-authenticate" {
            continue;
        }
        if matches!(
            key.as_str(),
            "content-type"
                | "content-disposition"
                | "content-encoding"
                | "content-length"
                | "content-range"
                | "accept-ranges"
                | "location"
                | "www-authenticate"
                | "docker-content-digest"
                | "docker-distribution-api-version"
                | "etag"
                | "last-modified"
                | "ratelimit-limit"
                | "ratelimit-remaining"
                | "retry-after"
        ) {
            out.extend_from_slice(key.as_str().as_bytes());
            out.extend_from_slice(b": ");
            out.extend_from_slice(value.as_bytes());
            out.extend_from_slice(b"\r\n");
        }
    }
    out.extend_from_slice(b"\r\n");
    socket.write_all(&out).await?;
    segments::send(&mut socket, response, &ips, ip, headers, get).await
}

#[test]
fn hugging_face_file_pages() {
    for (path, expected) in [
        (
            "/org/model/blob/main/file?download=true",
            "/org/model/resolve/main/file?download=true",
        ),
        (
            "/datasets/org/data/blob/v1/a%20b?download=1",
            "/datasets/org/data/resolve/v1/a%20b?download=1",
        ),
        ("/org/model/blob/main/file", "/org/model/blob/main/file"),
        (
            "/org/model/resolve/main/blob/file?download=true",
            "/org/model/resolve/main/blob/file?download=true",
        ),
    ] {
        let mut u = Url::parse(&format!("https://huggingface.co{path}")).unwrap();
        resolve_download(&mut u);
        assert_eq!(u.as_str(), format!("https://huggingface.co{expected}"));
    }
}

#[test]
fn registry_policy() {
    assert!(allowed(
        "registry-1.docker.io",
        "/v2/library/mysql/manifests/latest"
    ));
    assert!(!allowed("registry-1.docker.io", "/token"));
    assert!(!allowed("auth.docker.io", "//example.org/token"));
    assert!(!allowed("example.org", "/v2/"));
    assert!(retry(StatusCode::INTERNAL_SERVER_ERROR));
    for code in [200, 206, 307, 401, 404, 429] {
        assert!(!retry(StatusCode::from_u16(code).unwrap()));
    }
}

#[test]
fn parallel_metadata_and_staggered_layers() {
    let registry = "registry-1.docker.io";
    assert_eq!(initial_width(registry, "/v2/", 4), 2);
    assert_eq!(
        initial_width(registry, "/v2/library/mysql/manifests/latest", 3),
        2
    );
    assert_eq!(initial_width("auth.docker.io", "/token", 4), 2);
    assert_eq!(initial_width(registry, "/v2/", 1), 1);
    assert_eq!(
        initial_width(registry, "/v2/library/mysql/blobs/data", 4),
        1
    );
    assert_eq!(
        initial_width("production.cloudfront.docker.com", "/layer", 4),
        1
    );
}

#[test]
fn live_retry_selection() {
    let [a, b, c] = [1, 2, 3].map(|n| Ipv4Addr::new(192, 0, 2, n));
    let pool = [a, b, c];
    assert_eq!(choose(&[a], &pool, &[a], &[a]), Some(b));
    assert_eq!(choose(&[a, c], &pool, &[b], &[a, b]), Some(c));
    assert_eq!(choose(&[a, c], &pool, &pool, &pool), None);
}

#[test]
fn conditional_range_validators() {
    let mut req = HeaderMap::new();
    let mut res = HeaderMap::new();
    res.insert("etag", "\"v1\"".parse().unwrap());
    assert!(if_range_matches(&req, &res));
    req.insert("if-range", "\"v1\"".parse().unwrap());
    assert!(if_range_matches(&req, &res));
    req.insert("if-range", "\"v2\"".parse().unwrap());
    assert!(!if_range_matches(&req, &res));
    req.insert("if-range", "W/\"v1\"".parse().unwrap());
    assert!(!if_range_matches(&req, &res));
}

#[test]
fn preserve_query_during_download_resolution() {
    let query = "download=true&xip=1&Policy=a%2Bb%3D&Signature=%2f%2B&Hash-Algorithm=sha256&token=example&flag&empty=&a=+&a=2&&";
    for (host, path) in [
        ("huggingface.co", "/owner/model/blob/main/file"),
        ("us.aws.cdn.hf.co", "/xet-bridge-us/a/b"),
        ("registry-1.docker.io", "/v2/org/image/tags/list"),
    ] {
        let mut url = Url::parse(&format!("https://{host}{path}?{query}")).unwrap();
        resolve_download(&mut url);
        assert_eq!(url.query(), Some(query));
    }
}
