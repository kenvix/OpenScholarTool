use serde_json::{Value, json};
use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const CAPTURE_FILE_ENV: &str = "OST_CLI_TEST_CAPTURE_FILE";
static NEXT_TEMP_DIR: AtomicU64 = AtomicU64::new(0);

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_openscholartool")
}

fn unique_temp_dir(label: &str) -> PathBuf {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock should be after the Unix epoch")
        .as_nanos();
    let sequence = NEXT_TEMP_DIR.fetch_add(1, Ordering::Relaxed);
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!(
            "openscholartool-cli-{label}-{}-{timestamp}-{sequence}",
            std::process::id()
        ));
    fs::create_dir_all(&path).expect("temporary test directory should be created");
    path
}

fn initialize_config(path: &Path) {
    let output = Command::new(binary())
        .arg("--config")
        .arg(path)
        .arg("init")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("openscholartool init should start");
    assert_success(&output, "init");
}

fn read_config(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).expect("config file should be readable"))
        .expect("config file should contain JSON")
}

fn write_config(path: &Path, config: &Value) {
    fs::write(
        path,
        serde_json::to_vec_pretty(config).expect("config should serialize"),
    )
    .expect("config file should be writable");
}

fn assert_success(output: &Output, command: &str) {
    assert!(
        output.status.success(),
        "{command} failed with {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn certificate_count(path: &Path) -> usize {
    let contents = fs::read_to_string(path).expect("PEM file should be readable as UTF-8");
    contents.matches("-----BEGIN CERTIFICATE-----").count()
}

#[test]
fn init_writes_default_loopback_listeners() {
    let directory = unique_temp_dir("init");
    let config_path = directory.join("config.json");

    initialize_config(&config_path);

    let config = read_config(&config_path);
    assert_eq!(config["listen_http"], "127.0.0.1:7899");
    assert_eq!(config["listen_socks"], "127.0.0.1:1080");
}

#[test]
fn ca_writes_expected_pem_files_and_only_posix_exports() {
    let directory = unique_temp_dir("ca");
    let config_path = directory.join("config.json");
    initialize_config(&config_path);

    let mut config = read_config(&config_path);
    config["listen_http"] = json!("127.0.0.1:34567");
    write_config(&config_path, &config);

    let ca_directory = directory.join("generated-certs");
    let output = Command::new(binary())
        .arg("--config")
        .arg(&config_path)
        .arg("ca")
        .arg("--dir")
        .arg(&ca_directory)
        .arg("--proxy")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("openscholartool ca should start");
    assert_success(&output, "ca --proxy");

    let stdout = String::from_utf8(output.stdout).expect("ca output should be UTF-8");
    let lines = stdout.lines().collect::<Vec<_>>();
    assert!(!lines.is_empty(), "ca should print export commands");
    assert!(
        lines.iter().all(|line| line.starts_with("export ")),
        "ca output should contain only POSIX export commands:\n{stdout}"
    );
    assert!(
        lines.iter().any(|line| {
            line.starts_with("export HTTPS_PROXY=") && line.contains("127.0.0.1:34567")
        }),
        "HTTPS_PROXY should use the configured HTTP port:\n{stdout}"
    );
    assert!(
        lines.iter().any(|line| {
            line.starts_with("export HTTP_PROXY=") && line.contains("127.0.0.1:34567")
        }),
        "HTTP_PROXY should use the configured HTTP port:\n{stdout}"
    );

    let roots_path = ca_directory.join("roots.pem");
    let bundle_path = ca_directory.join("ca-bundle.pem");
    assert_eq!(certificate_count(&roots_path), 4);
    assert_eq!(certificate_count(&bundle_path), 122);
}

#[test]
fn ca_fails_when_roots_pem_is_a_directory() {
    let directory = unique_temp_dir("ca-roots-directory");
    let config_path = directory.join("config.json");
    initialize_config(&config_path);

    let ca_directory = directory.join("generated-certs");
    fs::create_dir_all(ca_directory.join("roots.pem"))
        .expect("roots.pem directory should be created");

    let output = Command::new(binary())
        .arg("--config")
        .arg(&config_path)
        .arg("ca")
        .arg("--dir")
        .arg(&ca_directory)
        .arg("--proxy")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("openscholartool ca should start");

    assert!(
        !output.status.success(),
        "ca should reject a roots.pem directory"
    );
    assert!(
        !output.stderr.is_empty(),
        "ca should report the roots.pem write error on stderr"
    );
}

#[test]
fn run_passes_url_encoded_auth_and_roots_to_child() {
    let directory = unique_temp_dir("run");
    let config_path = directory.join("config.json");
    initialize_config(&config_path);

    let http_listener =
        TcpListener::bind(("127.0.0.1", 0)).expect("loopback HTTP listener should bind");
    let http_address = http_listener
        .local_addr()
        .expect("loopback listener should have an address")
        .to_string();
    let socks_address = "127.0.0.1:45678";

    let username = "learner@example.edu";
    let password = "p@ss word:/?#%";
    let mut config = read_config(&config_path);
    config["listen_http"] = json!(http_address);
    config["listen_socks"] = json!(socks_address);
    config["auth"] = json!({"username": username, "password": password});
    write_config(&config_path, &config);

    let capture_path = directory.join("child-env.json");
    let test_executable = std::env::current_exe().expect("test executable path should exist");
    let output = Command::new(binary())
        .arg("--config")
        .arg(&config_path)
        .arg("run")
        .arg("--")
        .arg(test_executable)
        .arg("--exact")
        .arg("child_capture_environment")
        .arg("--nocapture")
        .env(CAPTURE_FILE_ENV, &capture_path)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("openscholartool run should start");
    assert_success(&output, "run child");

    let child_env: Value = serde_json::from_slice(
        &fs::read(&capture_path).expect("child should write its environment capture"),
    )
    .expect("child environment capture should contain JSON");
    let expected_http_proxy =
        format!("http://learner%40example.edu:p%40ss%20word%3A%2F%3F%23%25@{http_address}");
    let expected_all_proxy =
        format!("socks5h://learner%40example.edu:p%40ss%20word%3A%2F%3F%23%25@{socks_address}");
    assert_eq!(child_env["HTTPS_PROXY"], expected_http_proxy);
    assert_eq!(child_env["ALL_PROXY"], expected_all_proxy);

    let roots_path = PathBuf::from(
        child_env["SSL_CERT_FILE"]
            .as_str()
            .expect("SSL_CERT_FILE should be set for the child"),
    );
    assert_eq!(
        roots_path.file_name().and_then(|name| name.to_str()),
        Some("roots.pem")
    );
    assert_eq!(certificate_count(&roots_path), 4);
}

#[test]
fn child_capture_environment() {
    let Some(capture_path) = std::env::var_os(CAPTURE_FILE_ENV) else {
        return;
    };

    let captured = json!({
        "HTTPS_PROXY": std::env::var("HTTPS_PROXY").ok(),
        "ALL_PROXY": std::env::var("ALL_PROXY").ok(),
        "SSL_CERT_FILE": std::env::var("SSL_CERT_FILE").ok(),
    });
    fs::write(
        capture_path,
        serde_json::to_vec(&captured).expect("child environment should serialize"),
    )
    .expect("child environment capture should be writable");
}

#[test]
#[ignore = "requires channel access, curl and Git"]
fn live_channel() {
    let dir = unique_temp_dir("live");
    let config = dir.join("config.json");
    let addr = || {
        TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
    };
    let (http, socks) = (addr(), addr());
    write_config(
        &config,
        &json!({"listen_http":http,"listen_socks":socks,
      "auth":{"username":"local","password":"test@1"}}),
    );
    let gate = || {
        let mut cmd = Command::new(binary());
        cmd.arg("--config").arg(&config);
        cmd
    };
    struct Service(std::process::Child);
    impl Drop for Service {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut service = Service(gate().arg("serve").spawn().unwrap());
    let start = std::time::Instant::now();
    while std::net::TcpStream::connect(http).is_err() {
        assert!(service.0.try_wait().unwrap().is_none() && start.elapsed().as_secs() < 60);
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    for (url, via_socks, expected, code) in [
        ("https://github.com/", false, "200 200", 0),
        ("https://github.com/", true, "000 200", 0),
        ("https://example.org/", false, "403 000", 56),
        ("https://huggingface.co/", false, "200 200", 0),
        ("https://registry-1.docker.io/v2/", false, "200 401", 0),
    ] {
        let mut cmd = gate();
        cmd.args([
            "run",
            "--",
            "curl",
            "-sS",
            "--head",
            "--max-time",
            "20",
            "-o",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
            "-w",
            "%{http_connect} %{http_code}",
        ]);
        if via_socks {
            cmd.arg("--proxy")
                .arg(format!("socks5h://local:test%401@{socks}"));
        }
        let output = cmd.arg(url).output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(code),
            "{url} {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, expected.as_bytes(), "{url}");
    }
    let out = gate()
        .args([
            "run",
            "--",
            "git",
            "ls-remote",
            "--exit-code",
            "https://github.com/kenvix/OpenScholarTool.git",
            "HEAD",
        ])
        .output()
        .unwrap();
    assert_success(&out, "git ls-remote");
    assert!(!out.stdout.is_empty());
}

