use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

fn pick() -> Command {
    Command::new(env!("CARGO_BIN_EXE_pick"))
}

fn stdin_run(args: &[&str], input: &[u8]) -> Output {
    let mut child = pick()
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    child.wait_with_output().unwrap()
}

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let path = std::env::temp_dir().join(format!(
                "pick-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("cannot create fixture: {error}"),
            }
        }
    }
    fn file(&self, name: &str, data: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, data).unwrap();
        path
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn assert_failure(output: Output, diagnostic: &str) {
    assert!(!output.status.success());
    assert!(
        output.stdout.is_empty(),
        "unexpected stdout: {:?}",
        output.stdout
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(diagnostic), "unexpected stderr: {stderr}");
    assert!(!stderr.contains("panicked"), "unexpected panic: {stderr}");
}

#[test]
fn default_count_is_one() {
    let output = stdin_run(&[], b"only\n");
    assert!(output.status.success());
    assert_eq!(output.stdout, b"only\n");
    assert!(output.stderr.is_empty());
}

#[test]
fn count_on_stdin_and_unicode() {
    let output = stdin_run(&["--count", "3"], "Grüße\r\n".as_bytes());
    assert!(output.status.success());
    assert_eq!(output.stdout, "Grüße\nGrüße\nGrüße\n".as_bytes());
}

#[test]
fn file_input_overrides_stdin() {
    let fixture = Fixture::new();
    let path = fixture.file("with spaces.txt", b"file");
    let stdin_path = fixture.file("stdin.txt", b"not the file\n");
    let output = pick()
        .args(["-c", "2"])
        .arg(path)
        .stdin(Stdio::from(fs::File::open(stdin_path).unwrap()))
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"file\nfile\n");
}

#[test]
fn unique_file_values() {
    let fixture = Fixture::new();
    let path = fixture.file("duplicates.txt", b"a\na\nb\nc\n");
    let output = pick()
        .args(["--unique", "-c", "3"])
        .arg(path)
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(
        lines.into_iter().collect::<HashSet<_>>(),
        HashSet::from(["a", "b", "c"])
    );
}

#[test]
fn unique_exhaustion_returns_all_available_values_successfully() {
    let output = stdin_run(&["-u", "-c", "3"], b"a\na\nb\n");
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let text = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(
        lines.into_iter().collect::<HashSet<_>>(),
        HashSet::from(["a", "b"])
    );
}

#[test]
fn unique_exhaustion_with_identical_file_lines_returns_one() {
    let fixture = Fixture::new();
    let path = fixture.file("duplicates.txt", b"a\na\na\n");
    let output = pick()
        .args(["-u", "-c", "65535"])
        .arg(path)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    assert_eq!(output.stdout, b"a\n");
}

#[test]
fn unique_empty_input_succeeds_without_output() {
    let fixture = Fixture::new();
    let path = fixture.file("empty.txt", b"");
    for output in [
        stdin_run(&["-u"], b""),
        pick().arg("-u").arg(path).output().unwrap(),
    ] {
        assert!(output.status.success());
        assert!(output.stdout.is_empty());
        assert!(output.stderr.is_empty());
    }
}

#[test]
fn blank_line_is_valid_input() {
    let output = stdin_run(&["-u"], b"\n");
    assert!(output.status.success());
    assert_eq!(output.stdout, b"\n");
}

#[test]
fn empty_stdin_and_file_fail() {
    assert_failure(stdin_run(&[], b""), "input contains no lines");
    let fixture = Fixture::new();
    let path = fixture.file("empty.txt", b"");
    assert_failure(
        pick().arg(path).output().unwrap(),
        "input contains no lines",
    );
}

#[test]
fn missing_file_and_directory_fail() {
    let fixture = Fixture::new();
    assert_failure(
        pick().arg(fixture.0.join("missing.txt")).output().unwrap(),
        "cannot open",
    );
    let output = pick().arg(&fixture.0).output().unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("cannot open") || stderr.contains("cannot read"),
        "{stderr}"
    );
    assert!(!stderr.contains("panicked"));
}

#[test]
fn invalid_utf8_fails_without_partial_output() {
    assert_failure(stdin_run(&[], b"valid\n\xff\n"), "cannot read stdin");
    let fixture = Fixture::new();
    let path = fixture.file("invalid.txt", b"valid\n\xff\n");
    assert_failure(pick().arg(path).output().unwrap(), "cannot read");
}

#[test]
fn invalid_counts_and_arguments_fail() {
    for count in ["0", "65536", "-1", "abc"] {
        assert_failure(
            pick().arg(format!("--count={count}")).output().unwrap(),
            "error:",
        );
    }
    assert_failure(pick().arg("--unknown").output().unwrap(), "error:");
    assert_failure(pick().arg("--count").output().unwrap(), "error:");
}

#[test]
fn upper_count_bound_is_accepted() {
    let output = stdin_run(&["-c", "65535"], b"x\n");
    assert!(output.status.success());
    assert_eq!(output.stdout, b"x\n".repeat(65535));
}

#[test]
fn help_and_version_are_available() {
    let help = pick().arg("--help").output().unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("--unique"));
    let version = pick().arg("--version").output().unwrap();
    assert!(version.status.success());
    assert!(String::from_utf8_lossy(&version.stdout).contains(env!("CARGO_PKG_VERSION")));
}

#[cfg(unix)]
#[test]
fn closed_output_pipe_is_not_a_panic() {
    let fixture = Fixture::new();
    let path = fixture.file("large-output.txt", b"a long enough line to fill the pipe\n");
    let mut child = pick()
        .args(["-c", "65535"])
        .arg(path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
}

#[test]
fn large_file_streams_in_both_modes_and_rejects_late_invalid_utf8() {
    let fixture = Fixture::new();
    let path = fixture.0.join("large.txt");
    let a = "a".repeat(8191);
    let b = "b".repeat(8191);
    let mut file = std::io::BufWriter::new(fs::File::create(&path).unwrap());
    for _ in 0..2049 {
        writeln!(file, "{a}\n{b}").unwrap();
    }
    file.flush().unwrap();
    drop(file);
    assert!(fs::metadata(&path).unwrap().len() > 32 * 1024 * 1024);
    let output = pick().args(["-c", "40"]).arg(&path).output().unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(text.lines().count(), 40);
    assert!(text.lines().all(|line| line == a || line == b));
    let output = pick().args(["-u", "-c", "20"]).arg(&path).output().unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(text.lines().count(), 2);
    assert_eq!(
        text.lines().collect::<HashSet<_>>(),
        HashSet::from([a.as_str(), b.as_str()])
    );
    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"\xff\n")
        .unwrap();
    for args in [vec!["-c", "2"], vec!["-u", "-c", "2"]] {
        assert_failure(
            pick().args(args).arg(&path).output().unwrap(),
            "cannot read",
        );
    }
}
