use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::time::timeout;

use super::lina_node::Scratch;

fn node() -> Command {
    let mut command = Command::new("sh");
    command
        .args([
            "-c",
            "umask 000; exec \"$@\"",
            "sh",
            env!("CARGO_BIN_EXE_lina-node"),
        ])
        .kill_on_drop(true)
        .stderr(Stdio::piped());
    command
}

#[tokio::test]
async fn linked_state_is_refused_before_contact() {
    let Scratch(ref root) = Scratch::new("state-link");
    let work = root.join("tasks/test/work");
    fs::create_dir_all(&work).unwrap();
    let target = root.join("target");
    fs::write(&target, "untouched").unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
    symlink(&target, root.join("state.json")).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let mut join = node();
    join.args(["join", &url, "one-use", "--folder"]).arg(root);
    let mut run = node();
    run.arg("run").arg(root);
    let mut fetch = node();
    fetch.current_dir(work).args(["fetch", &"a".repeat(64)]);
    for command in [&mut join, &mut run, &mut fetch] {
        let out = tokio::select! {
            _ = listener.accept() => panic!("linked state allowed a request"),
            result = timeout(Duration::from_secs(10), command.output()) => result.unwrap().unwrap(),
        };
        assert!(!out.status.success());
        let error = String::from_utf8(out.stderr).unwrap();
        assert!(
            error.contains(&format!("os error {}", libc::ELOOP)),
            "{error}"
        );
        assert_eq!(fs::read(&target).unwrap(), b"untouched");
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o644
        );
    }
}

#[tokio::test]
async fn failed_install_preserves_the_previous_state() {
    let Scratch(ref root) = Scratch::new("state-install");
    let path = root.join("state.json");
    fs::write(&path, "previous").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let child = node()
        .args(["join", &url, "one-use", "--folder"])
        .arg(root)
        .spawn()
        .unwrap();
    let bound = Duration::from_secs(10);
    let (mut stream, _) = timeout(bound, listener.accept()).await.unwrap().unwrap();
    let prefix = b"POST /api/lina/node/join ";
    let mut request = [0; b"POST /api/lina/node/join ".len()];
    timeout(bound, stream.read_exact(&mut request))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&request, prefix);
    let staging = fs::read_dir(root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p != &path)
        .expect("missing private sibling before redemption");
    let meta = fs::metadata(&staging).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    assert_eq!(meta.len(), 0);
    fs::remove_file(staging).unwrap();
    let body = r#"{"node":"00000000-0000-0000-0000-000000000001","token":"private-value"}"#;
    let reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(reply.as_bytes()).await.unwrap();
    let out = timeout(bound, child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert!(!out.status.success());
    let error = String::from_utf8(out.stderr).unwrap();
    assert!(error.contains("renew"), "{error}");
    assert!(!error.contains("one-use") && !error.contains("private-value"));
    assert_eq!(fs::read(path).unwrap(), b"previous");
}
