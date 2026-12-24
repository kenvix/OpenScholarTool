use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const DOMAINS_FILE_ENV: &str = "SG_DOMAINS_FILE";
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
            "openscholartool-domains-{label}-{}-{timestamp}-{sequence}",
            std::process::id()
        ));
    fs::create_dir_all(&path).expect("temporary test directory should be created");
    path
}

fn write_config(directory: &Path, sample_host: &str) -> PathBuf {
    let path = directory.join("config.json");
    let contents = format!(r#"{{"sample_hosts":["{sample_host}"]}}"#);
    fs::write(&path, contents).expect("test config should be writable");
    path
}

fn run_domains(config_path: &Path, domains_path: Option<&Path>) -> Output {
    let mut command = Command::new(binary());
    command
        .arg("--config")
        .arg(config_path)
        .env_remove(DOMAINS_FILE_ENV)
        .current_dir(env!("CARGO_MANIFEST_DIR"));
    if let Some(path) = domains_path {
        command.arg("--domains-file").arg(path);
    }
    command
        .arg("domains")
        .output()
        .expect("openscholartool domains should start")
}

#[test]
fn domains_exports_embedded_file_when_path_is_absent() {
    let directory = unique_temp_dir("embedded-export");
    let config_path = write_config(&directory, "github.com");
    let domains_path = directory.join("domains.txt");
    let embedded_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/domains.txt");
    let embedded_contents =
        fs::read(&embedded_path).expect("embedded domains file should be readable");

    assert!(!domains_path.exists(), "domains file should start absent");
    let output = run_domains(&config_path, Some(&domains_path));

    assert!(
        output.status.success(),
        "domains failed with {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read(&domains_path).expect("embedded domains file should be exported"),
        embedded_contents
    );
    assert_eq!(output.stdout, embedded_contents);
}

#[test]
fn domains_prints_existing_custom_file_without_reformatting() {
    let directory = unique_temp_dir("custom-file");
    let domains_path = directory.join("custom-domains.txt");
    let config_path = write_config(&directory, "custom.example");
    let custom_contents = b"# Local domains\ncustom.example\nwww.custom.example\n";
    fs::write(&domains_path, custom_contents).expect("custom domains file should be writable");

    let output = run_domains(&config_path, Some(&domains_path));

    assert!(
        output.status.success(),
        "domains failed with {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, custom_contents);
    assert_eq!(
        fs::read(&domains_path).expect("custom domains file should remain readable"),
        custom_contents
    );
}

#[test]
fn domains_uses_sg_domains_file_when_cli_path_is_omitted() {
    let directory = unique_temp_dir("environment-file");
    let domains_path = directory.join("environment-domains.txt");
    let config_path = write_config(&directory, "env.example");
    let custom_contents = b"env.example\nwww.env.example\n";
    fs::write(&domains_path, custom_contents)
        .expect("environment domains file should be writable");

    let output = Command::new(binary())
        .arg("--config")
        .arg(&config_path)
        .arg("domains")
        .env(DOMAINS_FILE_ENV, &domains_path)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("openscholartool domains should start");

    assert!(
        output.status.success(),
        "domains failed with {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, custom_contents);
}

#[test]
fn domains_cli_path_takes_precedence_over_sg_domains_file() {
    let directory = unique_temp_dir("cli-precedence");
    let cli_path = directory.join("cli-domains.txt");
    let environment_path = directory.join("environment-domains.txt");
    let config_path = write_config(&directory, "cli.example");
    let cli_contents = b"cli.example\nwww.cli.example\n";
    fs::write(&cli_path, cli_contents).expect("CLI domains file should be writable");
    fs::write(&environment_path, b"env.example\n")
        .expect("environment domains file should be writable");

    let output = Command::new(binary())
        .arg("--config")
        .arg(&config_path)
        .arg("--domains-file")
        .arg(&cli_path)
        .arg("domains")
        .env(DOMAINS_FILE_ENV, &environment_path)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("openscholartool domains should start");

    assert!(
        output.status.success(),
        "domains failed with {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, cli_contents);
}

#[test]
fn domains_rejects_invalid_ip_and_empty_custom_lists() {
    let invalid_directory = unique_temp_dir("invalid-ip");
    let invalid_path = invalid_directory.join("domains.txt");
    let invalid_config = write_config(&invalid_directory, "127.0.0.1");
    fs::write(&invalid_path, b"127.0.0.1\n")
        .expect("invalid IP domains file should be writable");

    let invalid_output = run_domains(&invalid_config, Some(&invalid_path));
    assert!(
        !invalid_output.status.success(),
        "domains should reject an invalid IP entry"
    );

    let empty_directory = unique_temp_dir("empty-list");
    let empty_path = empty_directory.join("domains.txt");
    let empty_config = write_config(&empty_directory, "github.com");
    fs::write(&empty_path, b"").expect("empty domains file should be writable");

    let empty_output = run_domains(&empty_config, Some(&empty_path));
    assert!(
        !empty_output.status.success(),
        "domains should reject an empty custom list"
    );
}


#[test]
fn allow_all_ignores_missing_and_invalid_lists() {
    let dir=unique_temp_dir("all");
    let file=dir.join("unused.txt");
    for existing in [false,true] {
        if existing {fs::write(&file,"not a domain").unwrap();}
        let out=Command::new(binary()).args(["--allow-all","--domains-file"]).arg(&file).arg("domains").output().unwrap();
        assert!(out.status.success());
        assert_eq!(String::from_utf8(out.stdout).unwrap().trim(),"*");
        assert_eq!(file.exists(),existing);
    }
}
