use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::sync::Arc;
use subtle::ConstantTimeEq;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    sync::{RwLock, Semaphore},
};
trait Client: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {
    fn tcp(&mut self) -> Option<&mut TcpStream> { None }
}
impl Client for TcpStream {
    fn tcp(&mut self) -> Option<&mut TcpStream> { Some(self) }
}
#[cfg(unix)]
impl Client for tokio::net::UnixStream {}

type Shared = Arc<RwLock<Arc<pool::Pool>>>;
async fn field(r: &mut BufReader<impl Client>) -> Result<Vec<u8>> {
    let n = r.read_u8().await?;
    ensure!(n > 0, "empty field");
    let mut v = vec![0; n as usize];
    r.read_exact(&mut v).await?;
    Ok(v)
}
async fn socks(r: &mut BufReader<impl Client>, c: &Config) -> Result<(String, u16)> {
    ensure!(r.read_u8().await? == 5, "expected SOCKS5");
    let methods = field(r).await?;
    let method = if c.auth.is_some() { 2 } else { 0 };
    if !methods.contains(&method) {
        r.write_all(&[5, 255]).await?;
        bail!("unsupported authentication")
    }
    r.write_all(&[5, method]).await?;
    if let Some(a) = &c.auth {
        ensure!(r.read_u8().await? == 1, "authentication version");
        let u = field(r).await?;
        let p = field(r).await?;
        let ok = bool::from(u.ct_eq(a.username.as_bytes()) & p.ct_eq(a.password.as_bytes()));
        r.write_all(&[1, u8::from(!ok)]).await?;
        ensure!(ok, "authentication failed");
    }
    let mut h = [0; 4];
    r.read_exact(&mut h).await?;
    let host=match h {
        [5,1,0,3]=>String::from_utf8(field(r).await?)?,
        [5,1,0,1] if c.allow_all || c.fallback=>std::net::Ipv4Addr::from(r.read_u32().await?).to_string(),
        [5,1,0,4] if c.allow_all || c.fallback=>std::net::Ipv6Addr::from(r.read_u128().await?).to_string(),
        _=>{
            reply(r,true,if h[1]!=1{7}else{2}).await?;
            bail!("unsupported SOCKS request")
        }
    };
    Ok((host,r.read_u16().await?))
}
async fn http(r: &mut BufReader<impl Client>, c: &Config) -> Result<(String, u16)> {
    let mut bytes = Vec::with_capacity(1024);
    loop {
        let n = (&mut *r)
            .take((16384 - bytes.len()) as u64)
            .read_until(b'\n', &mut bytes)
            .await?;
        ensure!(n > 0 && bytes.len() < 16384, "invalid header length");
        if bytes.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut req = httparse::Request::new(&mut headers);
    ensure!(req.parse(&bytes)?.is_complete(), "incomplete request");
    if req.method != Some("CONNECT") {
        reply(r, false, 405).await?;
        bail!("expected CONNECT")
    }
    if let Some(a) = &c.auth {
        let valid = req
            .headers
            .iter()
            .filter(|h| h.name.eq_ignore_ascii_case("proxy-authorization"))
            .any(|h| {
                let Some((scheme, value)) = std::str::from_utf8(h.value)
                    .ok()
                    .and_then(|s| s.split_once(' '))
                else {
                    return false;
                };
                scheme.eq_ignore_ascii_case("basic")
                    && STANDARD.decode(value).is_ok_and(|v| {
                        bool::from(v.ct_eq(format!("{}:{}", a.username, a.password).as_bytes()))
                    })
            });
        if !valid {
            reply(r, false, 407).await?;
            bail!("authentication required")
        }
    }
    let (host, port) = req
        .path
        .context("target")?
        .rsplit_once(':')
        .context("port required")?;
    Ok((host.into(), port.parse()?))
}
async fn reply(r: &mut BufReader<impl Client>, socks: bool, code: u16) -> Result<()> {
    if socks {
        r.write_all(&[5, code as u8, 0, 1, 0, 0, 0, 0, 0, 0])
            .await?
    } else {
        let status = match code {
            200 => "200 Connection Established",
            405 => "405 Method Not Allowed",
            407 => {
                "407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"scholar-gate\""
            }
            403 => "403 Forbidden",
            _ => "502 Bad Gateway",
        };
        let suffix = if code == 200 {
            ""
        } else {
            "Content-Length: 0\r\nConnection: close\r\n"
        };
        r.write_all(format!("HTTP/1.1 {status}\r\n{suffix}\r\n").as_bytes())
            .await?;
    }
    Ok(())
}
async fn relay(client: BufReader<impl Client>, mut up: TcpStream) -> Result<(u64, u64)> {
    let initial = client.buffer().len() as u64;
    up.write_all(client.buffer()).await?;
    let mut client = client.into_inner();
    #[cfg(target_os = "linux")]
    if let Some(tcp) = client.tcp() {
        let (sent, received) = tokio_splice::zero_copy_bidirectional(tcp, &mut up).await?;
        return Ok((sent + initial, received));
    }
    let (sent, received) =
        tokio::io::copy_bidirectional_with_sizes(&mut client, &mut up, 65536, 65536).await?;
    Ok((sent + initial, received))
}
fn public_ip(ip:std::net::IpAddr,c:&Config)->bool {
    use std::net::IpAddr;
    match ip.to_canonical() {
        IpAddr::V4(v)=>{
            let [a,b,d,_]=v.octets();
            !c.channel_cidr.contains(&v) && !v.is_private() && !v.is_loopback()
            && !v.is_link_local() && !v.is_documentation() && a!=0 && a<224
            && !(a==100 && (64..128).contains(&b)) && !(a==198 && (18..=19).contains(&b))
            && !(a==192 && b==0 && d==0)
        }
        IpAddr::V6(v)=>{
            let [a,b,..]=v.segments();
            (0x2000..0x4000).contains(&a) && !(a==0x2001 && (b==0xdb8 || b<0x200)) && a!=0x2002
        }
    }
}
async fn direct(host:&str,c:&Config)->Result<TcpStream>{
    let addrs:Vec<_>=tokio::net::lookup_host((host,443)).await?
        .filter(|a|public_ip(a.ip(),c)).collect();
    ensure!(!addrs.is_empty(),"no public address");
    Ok(TcpStream::connect(addrs.as_slice()).await?)
}
async fn handle(mut stream: impl Client, is_socks: bool, c: &Config, pool: &Shared) -> Result<()> {
    if let Some(tcp) = stream.tcp() { tcp.set_nodelay(true)?; }
    let mut r = BufReader::new(stream);
    if !is_socks
        && timeout(Duration::from_secs(10), r.fill_buf())
            .await??
            .is_empty()
    {
        return Ok(());
    }
    let (host, port) = timeout(Duration::from_secs(10), async {
        if is_socks {
            socks(&mut r, c).await
        } else {
            http(&mut r, c).await
        }
    })
    .await??;
    let host = host.strip_suffix('.').unwrap_or(&host).to_ascii_lowercase();
    let host=host.strip_prefix('[').and_then(|h|h.strip_suffix(']')).unwrap_or(&host);
    let listed=c.allow_all || pool::domains().contains_key(host);
    if port!=443 || host.is_empty() || host.chars().any(char::is_control) || (!listed && !c.fallback) {
        reply(&mut r,is_socks,if is_socks{2}else{403}).await?;
        return Ok(());
    }
    let ips=pool.read().await.clone();
    let mut upstream=None;
    let mut attempts=0;
    if listed && !ips.is_empty() {
        if let Some((socket,count))=tunnel::connect(host,&ips,c).await {
            upstream=Some(socket);
            attempts=count;
        }
    }
    if upstream.is_none() && c.fallback{
        upstream=timeout(c.dial(),direct(host,c)).await.ok().and_then(Result::ok);
    }
    let Some(up)=upstream else{
        reply(&mut r,is_socks,if is_socks{5}else{502}).await?;
        bail!("upstream connection failed")
    };
    let ip=up.peer_addr()?.ip();
    up.set_nodelay(true)?;
    timeout(
        Duration::from_secs(5),
        reply(&mut r, is_socks, if is_socks { 0 } else { 200 }),
    )
    .await??;
    let (out, input) = relay(r, up).await?;
    let protocol=if is_socks {"SOCKS5"} else {"CONNECT"};
    eprintln!("{host} {ip} sent={out} received={input} protocol={protocol} attempts={attempts}");
    Ok(())
}
#[cfg(unix)]
mod local {
    use super::*;
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    pub struct Listener { inner: tokio::net::UnixListener, _lock: fs::File }
    impl Listener {
        pub async fn accept(&self) -> std::io::Result<(tokio::net::UnixStream, tokio::net::unix::SocketAddr)> {
            self.inner.accept().await
        }
    }
    pub fn bind(path: &Path) -> Result<Listener> {
        ensure!(path.is_absolute(), "socket path must be absolute");
        let dir = path.parent().context("missing socket directory")?;
        ensure!(dir.metadata()?.permissions().mode() & 0o022 == 0, "socket directory must be private");
        let mut lock_path = path.as_os_str().to_owned();
        lock_path.push(".lock");
        let lock = fs::File::options().create(true).append(true).open(lock_path)?;
        lock.try_lock().context("socket already locked")?;
        if let Ok(meta) = path.symlink_metadata() {
            ensure!(meta.file_type().is_socket(), "socket path occupied");
            let err = std::os::unix::net::UnixStream::connect(path).err();
            ensure!(err.is_some_and(|e| e.kind() == std::io::ErrorKind::ConnectionRefused), "socket in use");
            fs::remove_file(path)?;
        }
        let listener = tokio::net::UnixListener::bind(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o660))?;
        Ok(Listener { inner: listener, _lock: lock })
    }
}

macro_rules! start_listener {
    ($bind:expr, $kind:expr, $cfg:expr, $pool:expr, $limit:expr) => {{
        let listener = $bind;
        let kind = $kind;
        let strip = kind.is_none() && anonymous::enabled()?;
        let (routes, slots, config) = ($pool.clone(), $limit.clone(), $cfg.clone());
        tokio::spawn(async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                let Ok(permit) = slots.clone().try_acquire_owned() else { continue };
                let (routes, config) = (routes.clone(), config.clone());
                tokio::spawn(async move {
                    let _permit = permit;
                    if let Some(socks) = kind {
                        let _ = handle(socket, socks, &config, &routes).await;
                    } else {
                        let ips = routes.read().await.clone();
                        let _ = registry::handle(socket, ips, strip).await;
                    }
                });
            }
        });
    }};
}

pub async fn serve(c: Config, ips: pool::Pool) -> Result<()> {
    let disable_tcp = std::env::var_os("SG_DISABLE_TCP")
        .map(|v| v.to_str().context("invalid SG_DISABLE_TCP")?.parse::<bool>()
            .context("SG_DISABLE_TCP must be true or false"))
        .transpose()?.unwrap_or(false);
    let tcp = if disable_tcp {
        ensure!(["SG_HTTP_SOCKET", "SG_SOCKS_SOCKET", "SG_REGISTRY_LISTEN"]
            .iter().any(|key| std::env::var_os(key).is_some()), "configure at least one Unix socket");
        None
    } else {
        Some((TcpListener::bind(c.listen_http).await?, TcpListener::bind(c.listen_socks).await?))
    };
    let limit = Arc::new(Semaphore::new(c.max_connections));
    let pool = Arc::new(RwLock::new(Arc::new(ips)));
    let c = Arc::new(c);
    tokio::spawn(health::monitor(pool.clone(), c.sample_hosts[0].clone(), std::env::var_os("SG_REGISTRY_LISTEN").is_some()));
    for (name, kind) in [("SG_HTTP_SOCKET", Some(false)), ("SG_SOCKS_SOCKET", Some(true)), ("SG_REGISTRY_LISTEN", None)] {
        let Some(value) = std::env::var_os(name) else { continue };
        let addr = value.to_str().context("invalid listener address")?;
        if kind.is_none() {
            ensure!(c.auth.is_none(), "registry requires a private listener");
            if !addr.starts_with("unix:") {
                ensure!(!disable_tcp, "SG_DISABLE_TCP requires a unix: registry address");
                let addr: SocketAddr = addr.parse()?;
                ensure!(addr.ip().is_loopback() || (c.container && addr.ip().is_unspecified()), "registry requires a private listener");
                start_listener!(TcpListener::bind(addr).await?, kind, c, pool, limit);
                continue;
            }
        }
        #[cfg(unix)]
        {
            let path = addr.strip_prefix("unix:").unwrap_or(addr);
            let listener = local::bind(Path::new(path))?;
            start_listener!(listener, kind, c, pool, limit);
        }
        #[cfg(not(unix))]
        bail!("Unix sockets unavailable on this platform");
    }
    let (cfg, current) = (c.clone(), pool.clone());
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(cfg.cache_ttl_seconds)).await;
            match pool::fetch(&cfg).await {
                Ok(next) if *current.read().await.as_ref() != next => {
                    if pool::check(&cfg, &next).await.is_ok() {
                        *current.write().await = Arc::new(next);
                    }
                }
                Err(e) => eprintln!("pool refresh failed: {e:#}"),
                _ => {}
            }
        }
    });
    let Some((http, socks)) = tcp else {
        eprintln!("Listening on Unix sockets only");
        tokio::signal::ctrl_c().await?;
        return Ok(());
    };
    eprintln!("HTTP CONNECT {} SOCKS5 {}", c.listen_http, c.listen_socks);
    let stop = tokio::signal::ctrl_c();
    tokio::pin!(stop);
    loop {
        let (s, kind) = tokio::select! {x=http.accept()=>(x?.0,false),x=socks.accept()=>(x?.0,true),_=&mut stop=>return Ok(())};
        let Ok(permit) = limit.clone().try_acquire_owned() else {
            continue;
        };
        let (cfg, p) = (c.clone(), pool.clone());
        tokio::spawn(async move {
            let _permit = permit;
            if let Err(e) = handle(s, kind, &cfg, &p).await {
                eprintln!("{e}")
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    async fn pair() -> (TcpStream, TcpStream) {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (a, b) = tokio::join!(TcpStream::connect(l.local_addr().unwrap()), l.accept());
        (a.unwrap(), b.unwrap().0)
    }
    #[tokio::test]
    async fn explicit_rejections() {
        for (req, expected, auth) in [
            ("CONNECT example.org:443 HTTP/1.1", "403", false),
            ("CONNECT github.com:80 HTTP/1.1", "403", false),
            ("GET / HTTP/1.1", "405", false),
            ("CONNECT github.com:443 HTTP/1.1", "407", true),
        ] {
            let (mut a, b) = pair().await;
            let mut c = Config::default();
            if auth {
                c.auth = Some(Auth {
                    username: "local".into(),
                    password: "test".into(),
                });
            }
            a.write_all(format!("{req}\r\n\r\n").as_bytes())
                .await
                .unwrap();
            let p = Arc::new(RwLock::new(Arc::new(vec![])));
            let _ = handle(b, false, &c, &p).await;
            let mut buf = String::new();
            a.read_to_string(&mut buf).await.unwrap();
            assert!(buf.starts_with(&format!("HTTP/1.1 {expected} ")));
        }
    }
    #[tokio::test]
    async fn socks_domain_and_auth() {
        let (mut a, b) = pair().await;
        let c = Config {
            auth: Some(Auth {
                username: "u".into(),
                password: "p".into(),
            }),
            ..Default::default()
        };
        a.write_all(b"\x05\x01\x02\x01\x01u\x01p\x05\x01\x00\x03\x0agithub.com\x01\xbb")
            .await
            .unwrap();
        assert_eq!(
            socks(&mut BufReader::new(b), &c).await.unwrap(),
            ("github.com".to_owned(), 443)
        );
        let mut resp = [0; 4];
        a.read_exact(&mut resp).await.unwrap();
        assert_eq!(resp, [5, 2, 1, 0]);
    }
    #[tokio::test]
    async fn duplex_preserves_read_ahead_and_half_close() {
        let (mut a, b) = pair().await;
        let (c, mut d) = pair().await;
        let mut reader = BufReader::new(b);
        a.write_all(b"prefix").await.unwrap();
        reader.fill_buf().await.unwrap();
        let start = std::time::Instant::now();
        let task = tokio::spawn(relay(reader, c));
        let n = 16 * 1024 * 1024;
        let tx = async move {
            a.write_all(&vec![7; n]).await.unwrap();
            a.shutdown().await.unwrap();
            let mut ack = vec![];
            a.read_to_end(&mut ack).await.unwrap();
            assert_eq!(ack, b"ok");
        };
        let rx = async move {
            let mut data = Vec::new();
            d.read_to_end(&mut data).await.unwrap();
            assert_eq!(&data[..6], b"prefix");
            assert_eq!(data.len(), n + 6);
            assert!(data[6..].iter().all(|v| *v == 7));
            d.write_all(b"ok").await.unwrap();
            d.shutdown().await.unwrap();
        };
        timeout(Duration::from_secs(10), async {
            tokio::join!(tx, rx);
        })
        .await
        .unwrap();
        assert_eq!(task.await.unwrap().unwrap(), (n as u64 + 6, 2));
        eprintln!(
            "16 MiB loopback transfer and verification: {:?}",
            start.elapsed()
        );
    }
}


#[cfg(test)]
mod fallback_tests {
    use super::*;
    #[test]
    fn public_addresses_only(){
        let cfg=Config::default();
        for host in ["127.0.0.1","10.0.0.1","::1","::ffff:127.0.0.1","169.254.169.254","205.164.50.192","fc00::1"]{
            assert!(!public_ip(host.parse().unwrap(),&cfg));
        }
        assert!(public_ip("1.1.1.1".parse().unwrap(),&cfg));
        assert!(public_ip("2606:4700:4700::1111".parse().unwrap(),&cfg));
    }
}
