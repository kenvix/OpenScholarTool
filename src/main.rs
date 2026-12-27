mod anonymous;
mod scheduler;
mod segments;
mod tunnel;
mod health;
mod registry;
mod pool;
mod proxy;
use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    net::SocketAddr,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{net::TcpStream, time::timeout};
use url::Url;
const ROOTS: &str = include_str!("../assets/roots.pem");
const PUBLIC: &str = include_str!("../assets/public.pem");
#[derive(Parser)]
#[command(version, about="OpenScholarTool local academic proxy")]
struct Cli {
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// Load a domain list or export the embedded list to a new file.
    #[arg(long, global = true)]
    domains_file: Option<PathBuf>,
    /// Try every target through the channel, ignoring domain files.
    #[arg(long,global=true)]
    allow_all: bool,
    /// Use public Internet for unlisted hosts or unavailable channel routes.
    #[arg(long,global=true)]
    fallback: bool,
    #[command(subcommand)]
    cmd: Cmd,
}
#[derive(Subcommand)]
enum Cmd {
    /// Create a new JSON configuration without replacing existing files.
    Init,
    /// Validate the channel and start both loopback listeners.
    Serve,
    /// Verify the address pool and TLS for the configured sample hosts.
    Doctor,
    /// Print the active domain list.
    Domains,
    /// Export PEM files and print shell assignments.
    Ca {
        #[arg(long)]
        dir: Option<PathBuf>,
        #[arg(long)]
        proxy: bool,
        #[arg(long)]
        powershell: bool,
    },
    /// Launch a command with process-local proxy and CA settings.
    Run {
        #[arg(required = true, last = true)]
        args: Vec<std::ffi::OsString>,
    },
}
#[derive(Deserialize, Serialize)]
struct Auth {
    username: String,
    password: String,
}
#[derive(Deserialize, Serialize)]
#[serde(default)]
struct Config {
    domains_file: Option<PathBuf>,
    #[serde(skip)]
    container: bool,
    allow_all: bool,
    fallback: bool,
    listen_http: SocketAddr,
    listen_socks: SocketAddr,
    auth: Option<Auth>,
    doh_endpoint: String,
    channel_cidr: ipnet::Ipv4Net,
    doh_timeout_seconds: u64,
    dial_timeout_seconds: u64,
    cache_ttl_seconds: u64,
    sample_hosts: Vec<String>,
    require_port: u16,
    allow_ip_literals: bool,
    max_connections: usize,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            domains_file: None,
            container: false,
            allow_all: false,
            fallback: false,
            listen_http: "127.0.0.1:7899".parse().unwrap(),
            listen_socks: "127.0.0.1:1080".parse().unwrap(),
            auth: None,
            doh_endpoint: "https://doh.scholar.work/dns-query".into(),
            channel_cidr: "205.164.0.0/16".parse().unwrap(),
            doh_timeout_seconds: 5,
            dial_timeout_seconds: 10,
            cache_ttl_seconds: 300,
            sample_hosts: ["github.com", "huggingface.co", "registry-1.docker.io"]
                .map(String::from)
                .into(),
            require_port: 443,
            allow_ip_literals: false,
            max_connections: 256,
        }
    }
}
impl Config {
    fn apply_env(&mut self) -> Result<()> {
        macro_rules! setting {
            ($field:ident,$name:literal) => {
                if let Ok(value) = std::env::var($name) {
                    self.$field = value.parse().context($name)?;
                }
            };
        }
        setting!(allow_all, "SG_ALLOW_ALL");
        setting!(fallback, "SG_FALLBACK");
        setting!(container, "SG_CONTAINER");
        setting!(listen_http, "SG_LISTEN_HTTP");
        setting!(listen_socks, "SG_LISTEN_SOCKS");
        setting!(channel_cidr, "SG_CHANNEL_CIDR");
        setting!(doh_timeout_seconds, "SG_DOH_TIMEOUT_SECONDS");
        setting!(dial_timeout_seconds, "SG_DIAL_TIMEOUT_SECONDS");
        setting!(cache_ttl_seconds, "SG_CACHE_TTL_SECONDS");
        setting!(max_connections, "SG_MAX_CONNECTIONS");
        if let Ok(v) = std::env::var("SG_DOH_ENDPOINT") {
            self.doh_endpoint = v;
        }
        if let Ok(v) = std::env::var("SG_SAMPLE_HOSTS") {
            self.sample_hosts = v
                .split(',')
                .map(|h| h.trim().to_ascii_lowercase())
                .collect();
        }
        let username = std::env::var("SG_USERNAME").unwrap_or_default();
        let password = std::env::var("SG_PASSWORD").unwrap_or_default();
        if !username.is_empty() || !password.is_empty() {
            self.auth = Some(Auth { username, password });
        }
        Ok(())
    }
    fn validate(&self) -> Result<()> {
        ensure!(
            self.listen_http != self.listen_socks
                && [self.listen_http, self.listen_socks]
                    .iter()
                    .all(
                        |x| (x.ip().is_loopback() || (self.container && x.ip().is_unspecified()))
                            && x.port() != 0
                    ),
            "expected distinct loopback listeners"
        );
        ensure!(
            self.require_port == 443 && !self.allow_ip_literals,
            "only named HTTPS targets on port 443 are supported"
        );
        ensure!(
            (1..=4096).contains(&self.max_connections)
                && (1..=86400).contains(&self.cache_ttl_seconds)
                && [self.doh_timeout_seconds, self.dial_timeout_seconds]
                    .iter()
                    .all(|t| (1..=120).contains(t)),
            "invalid limits"
        );
        ensure!(
            !self.sample_hosts.is_empty()
                && self
                    .sample_hosts
                    .iter()
                    .all(|s| if self.allow_all { !s.is_empty() } else { pool::domains().contains_key(s.as_str()) }),
            "invalid sample_hosts"
        );
        let u = Url::parse(&self.doh_endpoint)?;
        ensure!(
            u.scheme() == "https"
                && u.has_host()
                && u.query().is_none()
                && u.fragment().is_none()
                && u.username().is_empty()
                && u.password().is_none(),
            "expected HTTPS DoH endpoint"
        );
        if let Some(a) = &self.auth {
            ensure!(
                !a.username.contains(':')
                    && [&a.username, &a.password]
                        .iter()
                        .all(|s| (1..=255).contains(&s.len()) && !s.chars().any(char::is_control)),
                "invalid proxy credentials"
            )
        }
        Ok(())
    }
    fn dial(&self) -> Duration {
        Duration::from_secs(self.dial_timeout_seconds)
    }
    fn env(&self, path: &Path, proxy: bool) -> Result<Vec<(&'static str, String)>> {
        let p = path.to_str().context("invalid path")?;
        let mut vars: Vec<_> = [
            "SSL_CERT_FILE",
            "CURL_CA_BUNDLE",
            "GIT_SSL_CAINFO",
            "REQUESTS_CA_BUNDLE",
            "NODE_EXTRA_CA_CERTS",
        ]
        .into_iter()
        .map(|k| (k, p.to_owned()))
        .collect();
        if proxy {
            for (k, scheme, addr) in [
                ("HTTPS_PROXY", "http", self.listen_http),
                ("HTTP_PROXY", "http", self.listen_http),
                ("ALL_PROXY", "socks5h", self.listen_socks),
            ] {
                let mut url = Url::parse(&format!("{scheme}://{addr}"))?;
                if let Some(a) = &self.auth {
                    url.set_username(&a.username.replace('%', "%25"))
                        .map_err(|_| anyhow::anyhow!("username"))?;
                    url.set_password(Some(&a.password.replace('%', "%25")))
                        .map_err(|_| anyhow::anyhow!("password"))?;
                }
                vars.push((k, url.as_str().trim_end_matches('/').into()));
            }
            vars.push(("NO_PROXY", "localhost,127.0.0.1,::1".into()));
        }
        Ok(vars)
    }
}
fn export(dir: &Path) -> Result<PathBuf> {
    fs::create_dir_all(dir).with_context(|| dir.display().to_string())?;
    let dir = std::path::absolute(dir)?;
    for (name, data) in [
        ("roots.pem", ROOTS.to_owned()),
        ("ca-bundle.pem", format!("{PUBLIC}{ROOTS}")),
    ] {
        let path = dir.join(name);
        if fs::symlink_metadata(&path).is_ok() {
            ensure!(
                path.symlink_metadata()?.is_file(),
                "invalid certificate path {}",
                path.display()
            );
            if fs::read(&path)? == data.as_bytes() {
                continue;
            }
        }
        fs::write(&path, data).with_context(|| path.display().to_string())?;
    }
    Ok(dir)
}
#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let path = match cli.config.clone() {
        Some(p) => p,
        None => dirs::config_dir()
            .context("config directory")?
            .join("OpenScholarTool/config.json"),
    };
    let base = path.parent().context("invalid configuration path")?;
    if matches!(cli.cmd, Cmd::Init) {
        fs::create_dir_all(base)?;
        let mut opt = fs::OpenOptions::new();
        opt.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opt.mode(0o600);
        }
        let mut defaults = Config {allow_all:cli.allow_all, fallback:cli.fallback,..Default::default()};
        if !defaults.allow_all {
        if let Some(file) = cli
            .domains_file
            .or_else(|| std::env::var_os("SG_DOMAINS_FILE").map(PathBuf::from))
        {
            ensure!(
                std::path::absolute(&file)? != std::path::absolute(&path)?,
                "list and configuration must differ"
            );
            pool::load(&file)?;
            defaults.domains_file = Some(std::path::absolute(file)?);
        }
        }
        opt.open(&path)?
            .write_all(&serde_json::to_vec_pretty(&defaults)?)?;
        println!("{}", path.display());
        return Ok(());
    }
    let mut c: Config = if cli.config.is_none() && !path.try_exists()? {
        Config::default()
    } else {
        serde_json::from_slice(&fs::read(&path).with_context(|| path.display().to_string())?)?
    };
    c.apply_env()?;
    c.allow_all |= cli.allow_all;
    c.fallback |= cli.fallback;
    let file = cli
        .domains_file
        .or_else(|| {
            std::env::var_os("SG_DOMAINS_FILE")
                .filter(|x| !x.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| c.domains_file.take().map(|p| base.join(p)));
    let mut text = None;
    if let Some(file) = file.filter(|_| !c.allow_all) {
        text = Some(pool::load(&file).with_context(|| file.display().to_string())?);
        c.sample_hosts.retain(|h| pool::domains().contains_key(h));
        if c.sample_hosts.is_empty() {
            c.sample_hosts = pool::domains().keys().min().cloned().into_iter().collect();
        }
    }
    c.validate()?;
    let certs = base.join("certs");
    match cli.cmd {
        Cmd::Domains if c.allow_all => println!("*"),
        Cmd::Domains => print!("{}", text.as_deref().unwrap_or(pool::BUILTIN)),
        Cmd::Ca {
            dir,
            proxy,
            powershell,
        } => {
            let out = export(&dir.unwrap_or(certs))?.join("ca-bundle.pem");
            for (k, v) in c.env(&out, proxy)? {
                if powershell {
                    println!("$env:{k} = '{}'", v.replace('\'', "''"))
                } else {
                    println!("export {k}='{}'", v.replace('\'', "'\\''"))
                }
            }
        }
        Cmd::Run { args } => {
            timeout(Duration::from_secs(2), TcpStream::connect(c.listen_http)).await??;
            let roots = export(&certs)?.join(if c.fallback {"ca-bundle.pem"} else {"roots.pem"});
            let mut cmd = std::process::Command::new(&args[0]);
            if Path::new(&args[0])
                .file_stem()
                .is_some_and(|x| x.eq_ignore_ascii_case("curl"))
            {
                cmd.args(["-q", "--cacert"]).arg(&roots);
                #[cfg(windows)]
                cmd.arg("--ssl-revoke-best-effort");
            } else if Path::new(&args[0])
                .file_stem()
                .is_some_and(|x| x.eq_ignore_ascii_case("git"))
            {
                cmd.args([
                    "--config-env=http.proxy=HTTPS_PROXY",
                    "-c",
                    "credential.helper=",
                ]);
                #[cfg(windows)]
                cmd.args(["-c", "http.sslBackend=openssl"]);
            }
            for (k, v) in c.env(&roots, true)? {
                if k.ends_with("_PROXY") {
                    cmd.env(k.to_lowercase(), &v);
                }
                cmd.env(k, v);
            }
            let status = cmd.args(&args[1..]).status()?;
            std::process::exit(status.code().unwrap_or(1))
        }
        Cmd::Doctor | Cmd::Serve => {
            let checked=async {
                let ips=pool::fetch(&c).await?;
                pool::check(&c,&ips).await?;
                Ok::<_,anyhow::Error>(ips)
            }.await;
            let ips=match checked {
                Ok(v)=>v,
                Err(e) if c.fallback && matches!(cli.cmd,Cmd::Serve)=>{
                    eprintln!("Channel unavailable, using public Internet: {e:#}");
                    Vec::new()
                }
                Err(e)=>return Err(e)
            };
            if matches!(cli.cmd, Cmd::Serve) {
                proxy::serve(c, ips).await?
            } else {
                println!("RESULT: OK")
            }
        }
        Cmd::Init => unreachable!(),
    }
    Ok(())
}


