use super::*;
use reqwest::{
    Method,
    header::{HeaderMap, HeaderValue},
};
use std::{collections::HashMap, net::Ipv4Addr, sync::Arc, time::Instant};
use tokio::sync::Mutex;

pub fn enabled() -> Result<bool> {
    match std::env::var("SG_STRIP_CLIENT_CREDENTIALS") {
        Ok(s) => Ok(s
            .parse::<bool>()
            .context("SG_STRIP_CLIENT_CREDENTIALS must be true or false")?),
        Err(std::env::VarError::NotPresent) => Ok(false),
        Err(_) => bail!("invalid credential policy"),
    }
}
pub fn forward(name: &str, host: &str, value: &[u8], strip: bool) -> bool {
    matches!(
        name,
        "accept" | "range" | "if-range" | "if-none-match" | "if-modified-since"
    ) || (!strip
        && (name == "user-agent"
            || (name == "authorization"
                && host == "registry-1.docker.io"
                && value.starts_with(b"Bearer "))))
}
pub fn clean(url: &mut Url) {
    let host = url.host_str().unwrap_or_default();
    let docker = host == "registry-1.docker.io";
    let xet = host.ends_with(".hf.co") && url.path().starts_with("/xet-bridge-");
    let signed = matches!(
        host,
        "release-assets.githubusercontent.com"
            | "objects.githubusercontent.com"
            | "production.cloudflare.docker.com"
            | "production.cloudfront.docker.com"
    ) || host.ends_with(".r2.cloudflarestorage.com")
        || host.ends_with(".hf.co")
        || host.ends_with(".huggingface.co");
    let Some(query) = url.query() else { return };
    // Preserve the original encoding of signed download URLs.
    let kept = query
        .split('&')
        .filter(|pair| {
            let Some((key, _)) = pair.split_once('=') else {
                return false;
            };
            let key = key.to_ascii_lowercase();
            if docker {
                return matches!(key.as_str(), "n" | "last" | "artifacttype");
            }
            (xet && matches!(key.as_str(), "xip" | "hash-algorithm"))
                || matches!(
                    key.as_str(),
                    "download"
                        | "raw"
                        | "ref"
                        | "revision"
                        | "page"
                        | "per_page"
                        | "recursive"
                        | "expand"
                        | "format"
                        | "filename"
                        | "response-content-disposition"
                        | "response-content-type"
                )
                || signed
                    && matches!(
                        key.as_str(),
                        "expires"
                            | "signature"
                            | "key-pair-id"
                            | "policy"
                            | "user_id"
                            | "x-id"
                            | "x-xet-cas-uid"
                            | "x-xet-signed-range"
                            | "x-amz-algorithm"
                            | "x-amz-credential"
                            | "x-amz-date"
                            | "x-amz-expires"
                            | "x-amz-signedheaders"
                            | "x-amz-signature"
                            | "x-amz-security-token"
                            | "x-amz-content-sha256"
                            | "x-amz-checksum-mode"
                            | "sp"
                            | "sv"
                            | "sr"
                            | "se"
                            | "st"
                            | "spr"
                            | "sig"
                            | "skt"
                            | "ske"
                            | "sks"
                            | "skv"
                            | "sktid"
                            | "skoid"
                            | "rscd"
                            | "rsct"
                            | "jwt"
                            | "response-cache-control"
                            | "response-content-encoding"
                            | "response-content-language"
                            | "response-expires"
                    )
        })
        .collect::<Vec<_>>()
        .join("&");
    url.set_query((!kept.is_empty()).then_some(kept.as_str()));
}
fn repository(path: &str) -> Option<&str> {
    let tail = path.strip_prefix("/v2/")?;
    let (prefix, item) = tail.rsplit_once('/')?;
    let (repo, op) = prefix.rsplit_once('/')?;
    if !matches!(op, "manifests" | "blobs" | "tags" | "referrers")
        || item.is_empty()
        || repo.len() > 255
        || repo.split('/').any(|part| {
            part.is_empty()
                || !part
                    .bytes()
                    .all(|v| v.is_ascii_lowercase() || v.is_ascii_digit() || b"._-".contains(&v))
        })
    {
        return None;
    }
    Some(repo)
}

type Entry = Arc<Mutex<Option<(Instant, HeaderValue)>>>;
static CACHE: std::sync::LazyLock<Mutex<HashMap<String, Entry>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));
#[derive(Deserialize)]
struct Grant {
    token: String,
    expires_in: Option<u64>,
}
async fn grant(repo: &str, ips: &[Ipv4Addr]) -> Result<(Instant, HeaderValue)> {
    let mut endpoint = Url::parse("https://auth.docker.io/token")?;
    endpoint
        .query_pairs_mut()
        .append_pair("service", "registry.docker.io")
        .append_pair("scope", &format!("repository:{repo}:pull"));
    let mut jobs = tokio::task::JoinSet::new();
    for ip in health::routes(health::Service::Auth, ips, 0)
        .into_iter()
        .take(4)
    {
        let url = endpoint.clone();
        jobs.spawn(async move {
            let mut response = registry::request(ip, url, Method::GET, HeaderMap::new())
                .await?
                .error_for_status()?;
            let mut data = Vec::new();
            while let Some(chunk) = response.chunk().await? {
                ensure!(data.len() + chunk.len() <= 65536, "oversized grant");
                data.extend_from_slice(&chunk);
            }
            let grant: Grant = serde_json::from_slice(&data)?;
            ensure!(!grant.token.is_empty(), "empty anonymous grant");
            let mut value = HeaderValue::from_str(&format!("Bearer {}", grant.token))?;
            value.set_sensitive(true);
            let ttl = grant.expires_in.unwrap_or(60).min(240).saturating_sub(15);
            Ok::<_, anyhow::Error>((Instant::now() + Duration::from_secs(ttl), value))
        });
        if jobs.len() == 2 {
            break;
        }
    }
    while let Some(result) = jobs.join_next().await {
        if let Ok(Ok(pair)) = result {
            return Ok(pair);
        }
    }
    bail!("anonymous pull authorization unavailable")
}
pub async fn authorize(url: &Url, ips: &[Ipv4Addr], headers: &mut HeaderMap) -> Result<()> {
    let repo = repository(url.path()).context("unsupported repository operation")?;
    let entry = {
        let mut cache = CACHE.lock().await;
        if cache.len() >= 128 {
            cache.retain(|_, entry| Arc::strong_count(entry) > 1);
        }
        cache.entry(repo.to_owned()).or_default().clone()
    };
    let mut current = entry.lock().await;
    if current
        .as_ref()
        .is_none_or(|(until, _)| *until <= Instant::now())
    {
        *current = Some(timeout(Duration::from_secs(8), grant(repo, ips)).await??);
    }
    if let Some((_, value)) = current.as_ref() {
        headers.insert("authorization", value.clone());
    }
    Ok(())
}

#[test]
fn strip_credentials() {
    for name in [
        "authorization",
        "proxy-authorization",
        "cookie",
        "cookie2",
        "x-api-key",
        "api-key",
        "x-auth-token",
        "private-token",
        "x-registry-auth",
        "x-registry-config",
        "x-amz-security-token",
        "x-forwarded-for",
        "x-custom-secret",
        "user-agent",
    ] {
        assert!(!forward(
            name,
            "registry-1.docker.io",
            b"Bearer example",
            true
        ));
    }
    assert!(forward("range", "github.com", b"bytes=0-1", true));
    assert!(forward(
        "authorization",
        "registry-1.docker.io",
        b"Bearer example",
        false
    ));
    assert_eq!(
        repository("/v2/pytorch/pytorch/manifests/latest"),
        Some("pytorch/pytorch")
    );
    assert_eq!(
        repository("/v2/library/mysql/blobs/sha256:example"),
        Some("library/mysql")
    );
    assert!(repository("/v2/repo:push/manifests/latest").is_none());
    let mut url=Url::parse("https://registry-1.docker.io/v2/test/tags/list?n=10&account=demo&access_token=example&%74oken=example").unwrap();
    clean(&mut url);
    assert_eq!(url.query(), Some("n=10"));
    let mut url = Url::parse(
        "https://release-assets.githubusercontent.com/file?sig=a%2Bb&api_key=example&se=123",
    )
    .unwrap();
    clean(&mut url);
    assert_eq!(url.query(), Some("sig=a%2Bb&se=123"));
    let mut xet=Url::parse("https://us.aws.cdn.hf.co/xet-bridge-us/a/b?xip=1&Policy=ab%2Bc&token=example&Hash-Algorithm=sha256&Signature=ab%2Fcd").unwrap();
    clean(&mut xet);
    assert_eq!(
        xet.query(),
        Some("xip=1&Policy=ab%2Bc&Hash-Algorithm=sha256&Signature=ab%2Fcd")
    );
}
