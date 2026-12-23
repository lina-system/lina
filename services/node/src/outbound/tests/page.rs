use std::collections::VecDeque;

use super::*;

/// A name whose answer changes between lookups. `dial` notes the address the gate chose and leads to a stand-in.
pub(in crate::outbound) struct Changing {
    answers: Mutex<VecDeque<IpAddr>>,
    dialed: Mutex<Vec<SocketAddr>>,
    stand_in: SocketAddr,
}

impl Changing {
    pub(in crate::outbound) fn next(&self, port: u16) -> SocketAddr {
        let ip = self.answers.lock().unwrap().pop_front();
        SocketAddr::new(ip.expect("one more lookup than answers"), port)
    }

    pub(in crate::outbound) fn dial(&self, addrs: &[SocketAddr]) -> SocketAddr {
        self.dialed.lock().unwrap().extend(addrs);
        self.stand_in
    }
}

struct Fixture {
    gate: OutboundGate,
    asked: Arc<Mutex<Vec<Value>>>,
    temp: TempDir,
}

async fn fixture(mode: CoreMode, resolver: Resolver) -> Fixture {
    let temp = TempDir::new("outbound-page");
    let (core, asked) = start_mock_core(mode).await;
    let url = format!("http://{core}");
    let gate = OutboundGate::start_with(
        Held {
            run: Uuid::new_v4(),
            claim: Uuid::new_v4(),
        },
        Sends::new(
            &url,
            &Outbound {
                model: Some("http://model.example.com".to_owned()),
                ..Default::default()
            },
        )
        .unwrap(),
        Core::new(&url, "node-token".to_owned()).unwrap(),
        temp.path().join("outbound-ca.pem"),
        temp.path().join(AUDIT_LOG_FILE),
        false,
        Duration::from_secs(2),
        build_upstream_tls(None).unwrap(),
        resolver,
    )
    .await
    .unwrap();
    Fixture { gate, asked, temp }
}

impl Fixture {
    /// Connects as Chromium does. The error is the SOCKS5 code of a refusal.
    async fn connect(&self, host: &str, port: u16) -> Result<TcpStream, u8> {
        let proxy = ("127.0.0.1", self.gate.proxy_port().unwrap());
        let mut s = TcpStream::connect(proxy).await.unwrap();
        let mut hello = vec![5, 1, 0, 5, 1, 0];
        match host.parse::<IpAddr>() {
            Ok(IpAddr::V4(ip)) => {
                hello.push(1);
                hello.extend(ip.octets());
            }
            Ok(IpAddr::V6(ip)) => {
                hello.push(4);
                hello.extend(ip.octets());
            }
            Err(_) => {
                hello.extend([3, u8::try_from(host.len()).unwrap()]);
                hello.extend(host.as_bytes());
            }
        }
        hello.extend(port.to_be_bytes());
        s.write_all(&hello).await.unwrap();
        let mut answer = [0; 12];
        s.read_exact(&mut answer).await.unwrap();
        assert_eq!(answer[..2], [5, 0]);
        if answer[3] == 0 {
            Ok(s)
        } else {
            Err(answer[3])
        }
    }

    async fn exchange(&self, host: &str, request: &str) -> String {
        let mut s = self.connect(host, 80).await.unwrap();
        s.write_all(request.as_bytes()).await.unwrap();
        let mut answer = String::new();
        s.read_to_string(&mut answer).await.unwrap();
        answer
    }
}

#[tokio::test]
async fn a_page_reaches_no_private_address_and_no_service_of_the_run() {
    let f = fixture(CoreMode::Allow, Resolver::System).await;
    let (service, hits) = start_http_target().await;
    for host in [
        "127.0.0.1",
        "localhost",
        "::1",
        "::ffff:127.0.0.1",
        "::ffff:10.0.0.1",
        "10.0.0.1",
        "172.16.0.1",
        "192.168.0.1",
        "169.254.169.254",
        "fe80::1",
        "100.64.0.1",
        "fd00::1",
        "0.0.0.0",
        "printer.local",
        "2130706433",
    ] {
        assert_eq!(
            f.connect(host, service.port()).await.unwrap_err(),
            2,
            "{host}"
        );
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    // The run may send to its model gateway without a question. That right is not the page's, at a public address too.
    let map = HashMap::from([
        (("model.example.com".to_owned(), 80), service),
        (("other.example.com".to_owned(), 80), service),
    ]);
    let f = fixture(CoreMode::Allow, Resolver::Static(Arc::new(map))).await;
    assert_eq!(f.connect("model.example.com", 80).await.unwrap_err(), 2);
    assert!(f.connect("other.example.com", 80).await.is_ok());
}

#[tokio::test]
async fn a_name_that_changes_its_answer_connects_only_to_the_checked_address() {
    let (stand_in, hits) = start_http_target().await;
    let public: IpAddr = "93.184.215.14".parse().unwrap();
    let dns = Arc::new(Changing {
        answers: Mutex::new(VecDeque::from([public, stand_in.ip()])),
        dialed: Mutex::default(),
        stand_in,
    });
    let f = fixture(CoreMode::Refuse, Resolver::Changing(Arc::clone(&dns))).await;
    let read = "GET /data HTTP/1.1\r\nHost: rebind.example.com\r\n\r\n";
    let answer = f.exchange("rebind.example.com", read).await;
    assert!(answer.ends_with("read-ok"), "{answer}");
    assert_eq!(
        *dns.dialed.lock().unwrap(),
        [SocketAddr::new(public, 80)],
        "the gate looked the name up again"
    );
    // The next connection reads the private answer, and nothing is dialed.
    assert_eq!(f.connect("rebind.example.com", 80).await.unwrap_err(), 2);
    assert_eq!(dns.dialed.lock().unwrap().len(), 1);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_page_send_is_held_like_any_other_and_a_refusal_closes_the_connection() {
    let post = "POST /data HTTP/1.1\r\nHost: public.example.com\r\nContent-Length: 4\r\n\r\ntest";
    for (mode, answer, reached) in [(CoreMode::Refuse, "", 0), (CoreMode::Allow, "wrote:4", 1)] {
        let (target, hits) = start_http_target().await;
        let map = HashMap::from([(("public.example.com".to_owned(), 80), target)]);
        let f = fixture(mode, Resolver::Static(Arc::new(map))).await;
        let got = f.exchange("public.example.com", post).await;
        assert!(got.ends_with(answer), "{got}");
        assert_eq!(got.is_empty(), answer.is_empty(), "{got}");
        assert_eq!(hits.load(Ordering::SeqCst), reached);
        let held = json!({"host": "http://public.example.com:80", "size": 4});
        assert_eq!(*f.asked.lock().unwrap(), [held]);

        // A destination that was allowed still opens no WebSocket: the gate could not judge what it sends.
        let upgrade = "GET /data HTTP/1.1\r\nHost: public.example.com\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n";
        assert_eq!(f.exchange("public.example.com", upgrade).await, "");
        assert_eq!(hits.load(Ordering::SeqCst), reached);
        let lines = read_audit_lines(&f.temp.path().join(AUDIT_LOG_FILE));
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1]["outcome"], json!("refused"));
    }
}
