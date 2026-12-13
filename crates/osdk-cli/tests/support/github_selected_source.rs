use super::*;

fn read_github_fixture_request(stream: &mut TcpStream) -> String {
    // macOS can inherit nonblocking mode from the listener. Restore blocking
    // I/O before reading headers, including clients that send them in parts.
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(FIXTURE_SERVER_TIMEOUT))
        .unwrap();
    stream
        .set_write_timeout(Some(FIXTURE_SERVER_TIMEOUT))
        .unwrap();
    let mut bytes = Vec::new();
    let mut byte = [0];
    while !bytes.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).unwrap();
        bytes.push(byte[0]);
    }
    String::from_utf8(bytes).unwrap()
}

#[test]
fn github_fixture_reads_delayed_headers_from_nonblocking_accepted_socket() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    client
        .set_read_timeout(Some(FIXTURE_SERVER_TIMEOUT))
        .unwrap();
    let (mut stream, _) = listener.accept().unwrap();
    // Exercise inherited macOS socket state on every platform.
    stream.set_nonblocking(true).unwrap();
    let (accepted, ready) = std::sync::mpsc::sync_channel(0);
    let server = std::thread::spawn(move || {
        accepted.send(()).unwrap();
        let request = read_github_fixture_request(&mut stream);
        assert_eq!(request, "GET /delayed HTTP/1.1\r\nHost: localhost\r\n\r\n");
        stream.write_all(b"ok").unwrap();
    });
    ready.recv_timeout(FIXTURE_SERVER_TIMEOUT).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    client.write_all(b"GET /delayed HTTP/1.1\r\n").unwrap();
    std::thread::sleep(Duration::from_millis(50));
    client.write_all(b"Host: localhost\r\n\r\n").unwrap();
    let mut response = [0; 2];
    client.read_exact(&mut response).unwrap();
    server.join().unwrap();
    assert_eq!(&response, b"ok");
}

#[cfg(not(windows))]
#[test]
fn github_token_official_download_does_not_fall_back_to_enabled_relay() {
    for persistent in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::write(root.join("osdk.toml"), "").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let server = std::thread::spawn({
            let stop = stop.clone();
            let seen = seen.clone();
            move || {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let mut stream = match listener.accept() {
                        Ok((s, _)) => s,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(1));
                            continue;
                        }
                        Err(e) => panic!("{e}"),
                    };
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(FIXTURE_SERVER_TIMEOUT))
                        .unwrap();
                    let mut bytes = Vec::new();
                    let mut byte = [0];
                    while !bytes.ends_with(b"\r\n\r\n") {
                        stream.read_exact(&mut byte).unwrap();
                        bytes.push(byte[0]);
                    }
                    seen.lock().unwrap().push(String::from_utf8(bytes).unwrap());
                    stream.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                }
            }
        });
        let tool = "github:fixture-owner/fixture-repo";
        let added = run_isolated(
            root,
            &[
                "source",
                "add",
                tool,
                "--id",
                "relay",
                "--download-url",
                &format!("{endpoint}/relay/"),
                "--index-url",
                &format!("{endpoint}/relay/"),
            ],
        );
        assert!(added.status.success());
        if persistent {
            assert!(run_isolated(root, &["source", "pin", tool, "github"])
                .status
                .success());
        }
        let catalog=serde_json::json!({"schema":1,"releases":[{"tag":"v1.2.3","assets":[{"name":"fixture-tool","url":"https://github.com/fixture-owner/fixture-repo/releases/download/v1.2.3/fixture-tool","checksum":format!("sha256:{}","a".repeat(64)),"os":"linux","arch":"x64","libc":"gnu"}]}]}).to_string();
        let path = root.join("catalog.json");
        std::fs::write(&path, &catalog).unwrap();
        let digest = osdk_core::pipeline::verify::hash_bytes(
            catalog.as_bytes(),
            osdk_core::pipeline::HashAlgo::Sha256,
        );
        let option = format!("catalog-url={}", path.display());
        let checksum = format!("catalog-sha256={digest}");
        let mut args = if persistent {
            vec![
                "install",
                "github:fixture-owner/fixture-repo@1.2.3",
                "-o",
                &option,
                "-o",
                &checksum,
            ]
        } else {
            vec![
                "--source",
                "github",
                "install",
                "github:fixture-owner/fixture-repo@1.2.3",
                "-o",
                &option,
                "-o",
                &checksum,
            ]
        };
        // This transport test uses a fixed catalog asset. Pin its target so
        // every Unix host reaches the download instead of filtering it out.
        args.extend(["-o", "os=linux", "-o", "arch=x64", "-o", "libc=gnu"]);
        let out = run_isolated_in_with_env(
            root,
            root,
            &args,
            &[
                ("GITHUB_TOKEN", "fixture-token"),
                ("HTTPS_PROXY", endpoint.as_str()),
                ("HTTP_PROXY", endpoint.as_str()),
                ("NO_PROXY", "127.0.0.1,localhost"),
            ],
        );
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        server.join().unwrap();
        let requests = seen.lock().unwrap();
        assert!(!out.status.success());
        assert!(!requests.is_empty());
        assert!(
            requests
                .iter()
                .all(|r| r.starts_with("CONNECT github.com:443 ")),
            "{requests:?}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[cfg(not(windows))]
#[test]
fn github_token_explicit_official_and_relay_keep_the_selected_actual_route() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    };
    for (pin, persistent) in [
        ("github", false),
        ("github", true),
        ("relay", false),
        ("relay", true),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::write(root.join("osdk.toml"), "").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let server = std::thread::spawn({
            let stop = stop.clone();
            let seen = seen.clone();
            move || {
                while !stop.load(Ordering::Relaxed) {
                    let mut stream = match listener.accept() {
                        Ok((s, _)) => s,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(1));
                            continue;
                        }
                        Err(e) => panic!("{e}"),
                    };
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(FIXTURE_SERVER_TIMEOUT))
                        .unwrap();
                    let mut bytes = Vec::new();
                    let mut b = [0];
                    while !bytes.ends_with(b"\r\n\r\n") {
                        stream.read_exact(&mut b).unwrap();
                        bytes.push(b[0]);
                    }
                    let request = String::from_utf8(bytes).unwrap();
                    seen.lock().unwrap().push(request.clone());
                    let (status, body) = if request.starts_with("CONNECT ") {
                        ("502 Bad Gateway", "")
                    } else {
                        ("200 OK", r#"[{"tag_name":"v1.2.3"}]"#)
                    };
                    // A CONNECT client can disconnect as soon as it sees 502.
                    // Send a complete response instead of writing each format
                    // argument separately to a socket the peer may have closed.
                    let response = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    stream.write_all(response.as_bytes()).unwrap();
                }
            }
        });
        let tool = "github:fixture-owner/fixture-repo";
        let out = run_isolated(
            root,
            &[
                "source",
                "add",
                tool,
                "--id",
                "relay",
                "--index-url",
                &format!("{endpoint}/relay/"),
                "--download-url",
                &format!("{endpoint}/relay/"),
            ],
        );
        assert!(out.status.success());
        if persistent {
            let out = run_isolated(root, &["source", "pin", tool, pin]);
            assert!(out.status.success());
        }
        let args = if persistent {
            vec!["list-remote", tool]
        } else {
            vec!["--source", pin, "list-remote", tool]
        };
        let out = run_isolated_in_with_env(
            root,
            root,
            &args,
            &[
                ("GITHUB_TOKEN", "fixture-token"),
                ("HTTPS_PROXY", endpoint.as_str()),
                ("HTTP_PROXY", endpoint.as_str()),
                ("NO_PROXY", "127.0.0.1,localhost"),
            ],
        );
        stop.store(true, Ordering::Relaxed);
        server.join().unwrap();
        let requests = seen.lock().unwrap();
        assert!(!requests.is_empty());
        assert!(requests
            .iter()
            .all(|r| !r.to_ascii_lowercase().contains("\r\nauthorization:")));
        if pin == "github" {
            assert!(
                !out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stdout)
            );
            assert!(
                requests[0].starts_with("CONNECT api.github.com:443 "),
                "{requests:?}"
            );
            assert!(
                requests
                    .iter()
                    .all(|r| r.starts_with("CONNECT api.github.com:443 ")),
                "{requests:?}"
            );
        } else {
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(
                requests[0].starts_with("GET /relay/repos/fixture-owner/fixture-repo/releases?"),
                "{requests:?}"
            );
            assert!(String::from_utf8_lossy(&out.stdout).contains("1.2.3"));
        }
    }
}

#[cfg(not(windows))]
#[test]
fn github_token_replays_legacy_proxy_lock_through_pinned_relay() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    };

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let tool = "github:fixture-owner/fixture-repo";
    std::fs::write(
        root.join("osdk.toml"),
        format!("[tools]\n\"{tool}\"='1.2.3'\n"),
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let stop = Arc::new(AtomicBool::new(false));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let body = b"#!/bin/sh\necho new-relay\n";
    let checksum =
        osdk_core::pipeline::verify::hash_bytes(body, osdk_core::pipeline::HashAlgo::Sha256);
    std::fs::write(root.join("osdk.lock"), format!(r#"schema=4
[platforms.{platform}.tools."{tool}"]
request="1.2.3"
version="1.2.3"
[platforms.{platform}.tools."{tool}".artifact]
url="https://gh-proxy.com/https://github.com/fixture-owner/fixture-repo/releases/download/v1.2.3/fixture-tool"
file_name="fixture-tool"
checksum="sha256:{checksum}"
"#, platform=platform_key())).unwrap();
    let added = run_isolated(
        root,
        &[
            "source",
            "add",
            tool,
            "--id",
            "relay",
            "--download-url",
            &format!("{endpoint}/relay/"),
        ],
    );
    assert!(added.status.success(), "{added:?}");
    assert!(run_isolated(root, &["source", "pin", tool, "relay"])
        .status
        .success());
    let server = std::thread::spawn({
        let stop = stop.clone();
        let seen = seen.clone();
        move || {
            while !stop.load(Ordering::Relaxed) {
                let mut stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(1));
                        continue;
                    }
                    Err(error) => panic!("{error}"),
                };
                let request = read_github_fixture_request(&mut stream);
                seen.lock().unwrap().push(request.clone());
                if request.starts_with("CONNECT ") {
                    stream.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                    continue;
                }
                assert!(
                    request.starts_with(
                        "GET /relay/fixture-owner/fixture-repo/releases/download/v1.2.3/fixture-tool "
                    ),
                    "{request}"
                );
                assert!(
                    !request.to_ascii_lowercase().contains("\r\nauthorization:"),
                    "{request}"
                );
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .unwrap();
                stream.write_all(body).unwrap();
            }
        }
    });
    let output = run_isolated_in_with_env(
        root,
        root,
        &["install"],
        &[
            ("GITHUB_TOKEN", "fixture-token"),
            ("HTTPS_PROXY", endpoint.as_str()),
            ("NO_PROXY", "127.0.0.1,localhost"),
        ],
    );
    stop.store(true, Ordering::Relaxed);
    server.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = seen.lock().unwrap();
    assert!(
        requests
            .iter()
            .all(|request| !request.starts_with("CONNECT gh-proxy.com:")),
        "legacy proxy was accessed before the selected relay: {requests:?}"
    );
    assert_eq!(
        requests.len(),
        1,
        "unexpected transport requests: {requests:?}"
    );
    let installed = walkdir::WalkDir::new(root.join("installs"))
        .into_iter()
        .filter_map(Result::ok)
        .find(|entry| entry.file_type().is_file() && entry.file_name() == "fixture-repo")
        .unwrap();
    assert_eq!(std::fs::read(installed.path()).unwrap(), body);
}
