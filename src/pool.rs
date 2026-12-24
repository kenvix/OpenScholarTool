use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hickory_proto::{
    op::{Message, MessageType, Query, ResponseCode},
    rr::{Name, RData, RecordType},
};
use std::{
    collections::{HashMap, HashSet},
    net::Ipv4Addr,
    sync::{Arc, OnceLock},
};
use tokio_rustls::{
    TlsConnector,
    rustls::{
        ClientConfig, RootCertStore,
        pki_types::{CertificateDer, ServerName, pem::PemObject},
    },
};
pub type Pool = Vec<Ipv4Addr>;
type Domains = HashMap<String, u8>;
static DOMAINS: OnceLock<Domains> = OnceLock::new();
pub const BUILTIN: &str = include_str!("../assets/domains.txt");
pub fn domains() -> &'static Domains {
    DOMAINS.get_or_init(|| parse_domains(BUILTIN).expect("embedded domain list"))
}
fn parse_domains(text: &str) -> Result<Domains> {
    let mut map = Domains::new();
    for (i, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        let h = line.split('#').next().unwrap_or_default().trim();
        if h.is_empty() {
            continue;
        }
        let h = h.strip_suffix('.').unwrap_or(h).to_ascii_lowercase();
        ensure!(
            h.len() <= 253
                && h.contains('.')
                && h.parse::<std::net::IpAddr>().is_err()
                && h.bytes().any(|b| b.is_ascii_alphabetic())
                && h.split('.').all(|l| (1..=63).contains(&l.len())
                    && !l.starts_with('-')
                    && !l.ends_with('-')
                    && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')),
            "invalid domain on line {}",
            i + 1
        );
        let first = ring::digest::digest(&ring::digest::SHA256, h.as_bytes()).as_ref()[0];
        map.insert(h, first);
    }
    ensure!(!map.is_empty(), "empty domain list");
    Ok(map)
}
pub fn load(path: &Path) -> Result<String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    match fs::File::create_new(path) {
        Ok(mut f) => f.write_all(BUILTIN.as_bytes())?,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    let text = fs::read_to_string(path)?;
    DOMAINS
        .set(parse_domains(&text)?)
        .map_err(|_| anyhow::anyhow!("domain list already loaded"))?;
    Ok(text)
}
pub fn index(host: &str, n: usize, all:bool) -> usize {
    if all {return ring::digest::digest(&ring::digest::SHA256,host.as_bytes()).as_ref()[0] as usize % n;}
    domains()[host] as usize % n
}
fn parse(bytes: &[u8], q: &Message, c: &Config) -> Result<Pool> {
    let m = Message::from_vec(bytes)?;
    ensure!(
        m.message_type() == MessageType::Response
            && m.id() == q.id()
            && !m.truncated()
            && m.response_code() == ResponseCode::NoError
            && m.queries() == q.queries(),
        "unexpected DNS reply: {}",
        m.response_code()
    );
    let mut ips: Pool = m
        .answers()
        .iter()
        .filter_map(|r| match r.data() {
            Some(RData::A(a)) if c.channel_cidr.contains(&a.0) => Some(a.0),
            _ => None,
        })
        .collect();
    ips.sort_by_key(ToString::to_string);
    ips.dedup();
    ensure!(!ips.is_empty(), "no channel addresses");
    Ok(ips)
}
async fn query(c: &Config, host: &str, addr: SocketAddr) -> Result<Pool> {
    let mut q = Message::new();
    q.set_recursion_desired(true).add_query(Query::query(
        Name::from_ascii("scholartool.paktnexa.com.")?,
        RecordType::A,
    ));
    let mut r = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .resolve(host, addr)
        .build()?
        .get(&c.doh_endpoint)
        .query(&[("dns", URL_SAFE_NO_PAD.encode(q.to_vec()?))])
        .header("Accept", "application/dns-message")
        .send()
        .await?
        .error_for_status()?;
    let mut bytes = Vec::new();
    while let Some(chunk) = r.chunk().await? {
        ensure!(bytes.len() + chunk.len() <= 65535, "DNS reply too large");
        bytes.extend_from_slice(&chunk);
    }
    parse(&bytes, &q, c)
}
pub async fn fetch(c: &Config) -> Result<Pool> {
    let url = Url::parse(&c.doh_endpoint)?;
    let host = url.host_str().context("missing host")?;
    let t = Duration::from_secs(c.doh_timeout_seconds);
    let mut last = anyhow::anyhow!("no DoH addresses");
    for round in 0..3 {
        if round > 0 {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let result = timeout(t, async {
            let mut tasks = tokio::task::JoinSet::new();
            let mut seen = HashSet::new();
            for addr in tokio::net::lookup_host((host, url.port_or_known_default().unwrap_or(443)))
                .await?
                .filter(|a| seen.insert(*a))
                .take(16)
            {
                let endpoint = c.doh_endpoint.clone();
                let cidr = c.channel_cidr;
                let name = host.to_owned();
                tasks.spawn(async move {
                    query(
                        &Config {
                            doh_endpoint: endpoint,
                            channel_cidr: cidr,
                            ..Default::default()
                        },
                        &name,
                        addr,
                    )
                    .await
                });
            }
            let mut err = anyhow::anyhow!("empty DoH address list");
            while let Some(v) = tasks.join_next().await {
                match v? {
                    Ok(pool) => return Ok(pool),
                    Err(e) => err = e,
                }
            }
            Err(err)
        })
        .await;
        match result {
            Ok(Ok(p)) => return Ok(p),
            Ok(Err(e)) => last = e,
            Err(e) => last = e.into(),
        }
    }
    Err(last.context("DoH pool lookup failed"))
}
fn connector() -> Result<TlsConnector> {
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(ROOTS.as_bytes()) {
        roots.add(cert?)?;
    }
    ensure!(roots.len() == 4, "expected four Scholar roots");
    #[allow(deprecated)] // Keep the same ring provider as the DoH client.
    let tls = TlsConnector::from(Arc::new(
        ClientConfig::builder_with_provider(Arc::new(
            tokio_rustls::rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth(),
    ));
    Ok(tls)
}
pub async fn probe(host:&str,ip:Ipv4Addr)->Result<()> {
    let stream=TcpStream::connect((ip,443)).await?;
    connector()?.connect(ServerName::try_from(host.to_owned())?,stream).await?;
    Ok(())
}
pub async fn check(c: &Config, ips: &Pool) -> Result<()> {
    let tls=connector()?;
    let mut failed = false;
    for h in &c.sample_hosts {
        let ip = ips[index(h, ips.len(), c.allow_all)];
        let result = timeout(c.dial(), async {
            let s = TcpStream::connect((ip, 443)).await?;
            tls.connect(ServerName::try_from(h.clone())?, s).await?;
            Ok::<_, anyhow::Error>(())
        })
        .await;
        match result {
            Ok(Ok(())) => eprintln!("{h} {ip} TLS OK"),
            x => {
                failed = true;
                eprintln!("{h} {ip} TLS failed: {x:?}")
            }
        }
    }
    ensure!(!failed, "channel validation failed");
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn records() {
        use hickory_proto::rr::{Record, rdata::A};
        assert_eq!(domains().len(), 838);
        let mut m = Message::new();
        m.set_message_type(MessageType::Response);
        let q = Message::new();
        let c = Config::default();
        for ip in ["192.0.2.1", "205.164.1.2", "205.164.1.10", "205.164.1.2"] {
            m.add_answer(Record::from_rdata(
                Name::root(),
                5,
                RData::A(A(ip.parse().unwrap())),
            ));
            if m.answers().len() == 1 {
                assert!(parse(&m.to_vec().unwrap(), &q, &c).is_err());
            }
        }
        assert_eq!(
            parse(&m.to_vec().unwrap(), &q, &c)
                .unwrap()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            ["205.164.1.10", "205.164.1.2"]
        );
        m.set_truncated(true);
        assert!(parse(&m.to_vec().unwrap(), &q, &c).is_err());
    }
}


