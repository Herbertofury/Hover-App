use hover_browser_host::write_native_message;
use std::io::Write;
use std::process::{Command, Output, Stdio};

fn run_host(input: &[u8]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_hover-browser-host"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start disposable host");
    child
        .stdin
        .take()
        .expect("stdio")
        .write_all(input)
        .expect("synthetic frames");
    // stdin was closed when its owned handle dropped. No browser, remote
    // destination, resident app or profile participates in this test.
    let output = child.wait_with_output().expect("host exited");
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    output
}

#[test]
fn actual_host_rejects_ambiguous_frames_then_recovers_at_valid_boundary() {
    let mut input = Vec::new();
    for payload in [
        br#"{"type":"hover","url":"https://example.invalid/a"} trailing"#.as_slice(),
        br#"{"type":"hover","url":"https://example.invalid/a","url":"https://example.invalid/b"}"#,
        b"{\"type\":\"hover\",\"url\":\"https://example.invalid/\xff\"}",
        br#"{"type":"exit","url":"https://example.invalid/a"}"#,
        br#"{"url":"https://example.invalid/a?x=\u0026", "type" : "hover"}"#,
        br#"{"type":"exit"}"#,
    ] {
        write_native_message(&mut input, payload).unwrap();
    }
    let mut expected = Vec::new();
    for _ in 0..4 {
        write_native_message(&mut expected, br#"{"ok":false,"accepted":false}"#).unwrap();
    }
    write_native_message(&mut expected, br#"{"ok":true,"accepted":true}"#).unwrap();
    assert_eq!(run_host(&input).stdout, expected);
}

#[test]
fn actual_host_closes_on_bad_frame_length_without_reinterpreting_following_bytes() {
    for length in [0u32, 1024 * 1024 + 1] {
        let mut input = length.to_le_bytes().to_vec();
        write_native_message(
            &mut input,
            br#"{"type":"hover","url":"https://example.invalid/a"}"#,
        )
        .unwrap();
        assert!(run_host(&input).stdout.is_empty());
    }
    for length in 0..4 {
        assert!(run_host(&[0u8; 3][..length]).stdout.is_empty());
    }
    let mut partial = 20u32.to_le_bytes().to_vec();
    partial.extend_from_slice(b"{}");
    assert!(run_host(&partial).stdout.is_empty());
}
