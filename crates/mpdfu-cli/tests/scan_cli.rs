//! CLI tests for the SANE adapter using a local fake `scanimage` helper.
//!
//! The fake is a Python script generated in a temp directory and selected via
//! the documented `MPDFU_SCANIMAGE` test override. It writes original PNG
//! bytes, records argv, and can simulate failure or a hang. No hardware and
//! no network are involved.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_mpdfu")
}

const FAKE_SCANIMAGE: &str = r#"
import os, struct, sys, time, zlib

def chunk(tag, data):
    return struct.pack('>I', len(data)) + tag + data + struct.pack('>I', zlib.crc32(tag + data) & 0xffffffff)

def make_png():
    w, h = 2, 2
    raw = b''.join(b'\x00' + bytes([200, 150, 100] * w) for _ in range(h))
    return (b'\x89PNG\r\n\x1a\n'
            + chunk(b'IHDR', struct.pack('>IIBBBBB', w, h, 8, 2, 0, 0, 0))
            + chunk(b'IDAT', zlib.compress(raw))
            + chunk(b'IEND', b''))

args = sys.argv[1:]
log = os.environ.get('FAKE_SCAN_LOG')
if log:
    with open(log, 'a', encoding='utf-8') as handle:
        handle.write(repr(args) + '\n')
if '--version' in args:
    print('fake scanimage 1.0')
elif '-L' in args:
    print("device `fake-scanner' is a local test scanner")
elif '-A' in args:
    print('--duplex  --resolution 50..1200')
else:
    print('SETTING|resolution=unsupported;using=200', file=sys.stderr)
    if os.environ.get('FAKE_SCAN_SLEEP'):
        time.sleep(float(os.environ['FAKE_SCAN_SLEEP']))
    if os.environ.get('FAKE_SCAN_FAIL'):
        sys.stderr.write('fake scanimage failure\n')
        sys.exit(1)
    batch = next((a.split('=', 1)[1] for a in args if a.startswith('--batch=')), None)
    count = 1
    for i, a in enumerate(args):
        if a == '--batch-count' and i + 1 < len(args):
            count = min(int(args[i + 1]), 10)
    data = make_png()
    if batch:
        for page in range(1, count + 1):
            with open(batch % page, 'wb') as handle:
                handle.write(data)
    else:
        out = next((a for a in args if a.endswith('.png')), None)
        if out:
            with open(out, 'wb') as handle:
                handle.write(data)
        else:
            sys.stdout.buffer.write(data)
sys.exit(0)
"#;

struct Fixture {
    dir: tempfile::TempDir,
    command: String,
    log: PathBuf,
    temp_root: PathBuf,
}

impl Fixture {
    fn new() -> TestResult<Self> {
        let dir = tempfile::tempdir()?;
        let script = dir.path().join("fake_scanimage.py");
        fs::write(&script, FAKE_SCANIMAGE)?;
        let temp_root = dir.path().join("runtime-temp");
        fs::create_dir_all(&temp_root)?;
        let log = dir.path().join("argv.log");
        Ok(Self {
            dir,
            command: format!(
                "{}|{}",
                if cfg!(windows) { "python" } else { "python3" },
                script.display()
            ),
            log,
            temp_root,
        })
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(binary())
            .args(args)
            .env("MPDFU_SCANIMAGE", &self.command)
            .env("FAKE_SCAN_LOG", &self.log)
            .env("MPDFU_TEMP_DIR", &self.temp_root)
            .env("MPDFU_CONFIG_DIR", self.dir.path().join("config"))
            .env_remove("MPDFU_TESSERACT")
            .output()
            .unwrap_or_else(|err| {
                eprintln!("spawn failed: {err}");
                std::process::exit(9)
            })
    }

    fn argv(&self) -> String {
        fs::read_to_string(&self.log).unwrap_or_default()
    }

    fn temp_leftovers(&self) -> Vec<PathBuf> {
        fs::read_dir(&self.temp_root)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.path())
                    .collect()
            })
            .unwrap_or_default()
    }
}

#[test]
fn single_page_capture_streams_stdout_into_the_page() -> TestResult {
    let fixture = Fixture::new()?;
    let out_dir = fixture.dir.path().join("out");
    fs::create_dir_all(&out_dir)?;
    let out_dir = out_dir.to_string_lossy().to_string();
    let output = fixture.run(&[
        "scan",
        "--backend",
        "sane",
        "--device",
        "fake-scanner",
        "--dpi",
        "200",
        "--color",
        "grayscale",
        "--duplex",
        "single",
        "--single-page",
        "--base-stem",
        "single",
        "--out-dir",
        &out_dir,
    ]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(Path::new(&out_dir).join("single-scan.pdf").is_file());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("scanner setting: resolution=unsupported"),
        "text mode must show helper setting notices"
    );
    let argv = fixture.argv();
    assert!(argv.contains("--resolution"), "argv={argv}");
    assert!(argv.contains("'200'"), "argv={argv}");
    assert!(argv.contains("'Gray'"), "argv={argv}");
    assert!(argv.contains("'--format', 'png'"), "argv={argv}");
    assert!(!argv.contains("--batch="), "single page must not batch");
    assert!(fixture.temp_leftovers().is_empty(), "temp workspace leaked");
    Ok(())
}

#[test]
fn multipage_duplex_uses_batch_and_bounded_count() -> TestResult {
    let fixture = Fixture::new()?;
    let out_dir = fixture.dir.path().join("out");
    fs::create_dir_all(&out_dir)?;
    let out_dir = out_dir.to_string_lossy().to_string();
    let output = fixture.run(&[
        "--json",
        "scan",
        "--backend",
        "sane",
        "--device",
        "fake-scanner",
        "--dpi",
        "300",
        "--duplex",
        "long-edge",
        "--multi-page",
        "--max-pages",
        "3",
        "--base-stem",
        "multi",
        "--out-dir",
        &out_dir,
    ]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let envelope: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(envelope["result"]["scan"]["pages"], 3);
    assert!(
        envelope["warnings"]
            .as_array()
            .is_some_and(|warnings| warnings.iter().any(|value| {
                value
                    .as_str()
                    .is_some_and(|text| text.contains("scanner setting: resolution=unsupported"))
            })),
        "helper SETTING notices must reach the JSON envelope warnings"
    );
    let warnings = envelope["result"]["scan"]["warnings"]
        .as_array()
        .ok_or("no warnings array")?;
    assert!(
        warnings.iter().any(|value| value
            .as_str()
            .is_some_and(|text| text.contains("scanner setting: resolution=unsupported"))),
        "helper SETTING notices must be surfaced"
    );
    let argv = fixture.argv();
    assert!(argv.contains("--batch-count"), "argv={argv}");
    assert!(argv.contains("'3'"), "argv={argv}");
    assert!(argv.contains("--duplex"), "argv={argv}");
    assert!(fixture.temp_leftovers().is_empty(), "temp workspace leaked");
    Ok(())
}

#[test]
fn helper_failure_and_timeout_remove_temp_space() -> TestResult {
    let fixture = Fixture::new()?;
    let out_dir_path = fixture.dir.path().join("out");
    fs::create_dir_all(&out_dir_path)?;
    let out_dir = out_dir_path.to_string_lossy().to_string();
    let base = [
        "scan",
        "--backend",
        "sane",
        "--device",
        "fake-scanner",
        "--base-stem",
        "bad",
        "--out-dir",
        &out_dir,
    ];

    let failed = Command::new(binary())
        .args(base)
        .env("MPDFU_SCANIMAGE", &fixture.command)
        .env("FAKE_SCAN_FAIL", "1")
        .env("MPDFU_TEMP_DIR", &fixture.temp_root)
        .output()?;
    assert_eq!(failed.status.code(), Some(5));
    assert!(
        !out_dir_path.join("bad-scan.pdf").exists()
            || out_dir_path.join("bad-scan.pdf").metadata()?.len() == 0
    );
    assert!(
        fixture.temp_leftovers().is_empty(),
        "temp workspace leaked on failure"
    );

    let mut timeout_args: Vec<String> = base.iter().map(|item| (*item).to_owned()).collect();
    timeout_args.extend(["--timeout".to_owned(), "1".to_owned()]);
    let timed_out = Command::new(binary())
        .args(&timeout_args)
        .env("MPDFU_SCANIMAGE", &fixture.command)
        .env("FAKE_SCAN_SLEEP", "5")
        .env("MPDFU_TEMP_DIR", &fixture.temp_root)
        .output()?;
    assert_eq!(timed_out.status.code(), Some(8));
    assert!(
        String::from_utf8_lossy(&timed_out.stderr).contains("timed out"),
        "stderr={}",
        String::from_utf8_lossy(&timed_out.stderr)
    );
    assert!(
        fixture.temp_leftovers().is_empty(),
        "temp workspace leaked on timeout"
    );
    Ok(())
}

#[test]
fn dry_run_plans_without_helper_and_validates_first() -> TestResult {
    let fixture = Fixture::new()?;
    let out_dir_path = fixture.dir.path().join("out");
    fs::create_dir_all(&out_dir_path)?;
    let out_dir = out_dir_path.to_string_lossy().to_string();

    // Invalid page size is a usage error before any helper check.
    let invalid = Command::new(binary())
        .args([
            "scan",
            "--backend",
            "sane",
            "--page-size",
            "not-a-size",
            "--dry-run",
        ])
        .env("MPDFU_TEMP_DIR", &fixture.temp_root)
        .output()?;
    assert_eq!(invalid.status.code(), Some(2));

    // A valid dry run plans an output with no helper available at all.
    let planned = Command::new(binary())
        .args([
            "--json",
            "scan",
            "--backend",
            "sane",
            "--dry-run",
            "--base-stem",
            "planned",
            "--out-dir",
            &out_dir,
            "--save-settings",
        ])
        .env("MPDFU_SCANIMAGE", "definitely-missing-helper")
        .env("MPDFU_CONFIG_DIR", fixture.dir.path().join("config"))
        .env("MPDFU_TEMP_DIR", &fixture.temp_root)
        .output()?;
    assert_eq!(
        planned.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&planned.stderr)
    );
    let envelope: Value = serde_json::from_slice(&planned.stdout)?;
    assert_eq!(envelope["result"]["dry_run"], true);
    assert!(!out_dir_path.join("planned-scan.pdf").exists());
    assert!(
        fixture
            .dir
            .path()
            .join("config")
            .join("presets")
            .join("scan-capture.json")
            .is_file(),
        "--save-settings should persist during dry run"
    );

    // Without --dry-run the same absent helper is a clear unsupported error.
    let real = Command::new(binary())
        .args(["scan", "--backend", "sane", "--base-stem", "real"])
        .env("MPDFU_SCANIMAGE", "definitely-missing-helper")
        .env("MPDFU_TEMP_DIR", &fixture.temp_root)
        .output()?;
    assert_eq!(real.status.code(), Some(5));
    assert!(fixture.temp_leftovers().is_empty());
    Ok(())
}
