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
fn compact(name: &str) -> String {
    name.bytes()
        .filter(u8::is_ascii_alphanumeric)
        .map(|b| b.to_ascii_lowercase() as char)
        .collect()
}

fn sensitive(key: &str) -> bool {
    [
        "auth",
        "token",
        "cookie",
        "secret",
        "password",
        "passwd",
        "apikey",
        "accesskey",
        "privatekey",
        "clientkey",
        "session",
        "credential",
        "signature",
        "bearer",
        "jwt",
        "csrf",
        "xsrf",
        "ticket",
        "registryconfig",
        "clientcert",
        "securitykey",
        "saml",
        "openid",
        "identity",
        "assertion",
        "clientid",
        "account",
        "userid",
        "username",
        "email",
        "impersonate",
        "remoteuser",
        "realip",
        "forwarded",
        "proxyauth",
        "clientip",
        "signedheaders",
        "webhook",
        "passwordreset",
        "passphrase",
    ]
    .iter()
    .any(|word| key.contains(word))
        || matches!(
            key,
            "key"
                | "sig"
                | "pwd"
                | "sid"
                | "otp"
                | "code"
                | "state"
                | "user"
                | "login"
                | "xuser"
                | "xkey"
                | "xuid"
                | "xpassword"
                | "xamzcredential"
                | "xregistryconfig"
        )
}
pub fn forward(name: &str, host: &str, value: &[u8], strip: bool) -> bool {
    let key = compact(name);
    if !strip && key == "authorization" {
        return name.eq_ignore_ascii_case("authorization")
            && host == "registry-1.docker.io"
            && value.starts_with(b"Bearer ");
    }
    if sensitive(&key)
        || key.ends_with("key")
        || key.ends_with("user")
        || [
            "proxy",
            "xoriginal",
            "xrewrite",
            "xhttpmethod",
            "xmethodoverride",
            "xaccel",
            "xssl",
            "xclient",
            "xremote",
            "xenvoy",
            "xregistry",
            "xamz",
            "xgoog",
            "xms",
            "sec",
            "cf",
            "trueclient",
            "xvercel",
            "xazure",
            "xforward",
            "xapikey",
            "xaccess",
            "xsession",
            "xinternal",
            "xreal",
            "xcsr",
            "xtrace",
            "xb3",
            "xrequested",
            "xclusterclient",
        ]
        .iter()
        .any(|prefix| key.starts_with(prefix))
        || matches!(
            key.as_str(),
            "host"
                | "connection"
                | "keepalive"
                | "upgrade"
                | "contentlength"
                | "transferencoding"
                | "te"
                | "trailer"
                | "expect"
                | "via"
                | "referer"
                | "origin"
                | "acceptencoding"
                | "contentencoding"
                | "useragent"
                | "traceparent"
                | "tracestate"
                | "baggage"
                | "dpop"
                | "xrequestid"
                | "xcorrelationid"
                | "maxforwards"
                | "rangeunit"
                | "xhost"
                | "xurl"
                | "xscheme"
                | "xoriginalurl"
                | "serviceworker"
                | "fastlyclientip"
                | "cdnloop"
        )
    {
        return false;
    }
    let first = value.trim_ascii_start();
    ![
        b"Bearer ".as_slice(),
        b"Basic ",
        b"Digest ",
        b"Negotiate ",
        b"NTLM ",
        b"AWS4-HMAC-SHA256 ",
        b"ghp_",
        b"github_pat_",
        b"glpat-",
        b"hf_",
        b"eyJ",
    ]
    .iter()
    .any(|prefix| {
        first
            .get(..prefix.len())
            .is_some_and(|v| v.eq_ignore_ascii_case(prefix))
    })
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
}

#[test]
fn extension_headers() {
    for name in [
        "X-Api_Key",
        "X.My.Auth.Token",
        "X-Forwarded-Host",
        "X-HTTP-Method-Override",
        "X-Client-Cert",
        "X-Csrf-Token",
        "Proxy-Connection",
        "Transfer-Encoding",
        "X-Private-Key",
        "X-Registry-Config",
        "X-Custom-Secret",
        "Cookie",
        "X-Real-IP",
    ] {
        assert!(!forward(name, "github.com", b"test", true), "{name}");
    }
    assert!(forward("x-download-version", "github.com", b"test", true));
    assert!(!forward(
        "x-download-version",
        "github.com",
        b"Bearer example",
        true
    ));
}
