use std::collections::VecDeque;

use rustls::pki_types::pem::PemObject as _;

use super::*;
use crate::outbound::near::Network;

/// A name whose answer changes between lookups. `dial` notes the address the gate chose and leads to a stand-in.
pub(in crate::outbound) struct Changing {
    answers: Mutex<VecDeque<IpAddr>>,
    dialed: Mutex<Vec<SocketAddr>>,
    stand_in: SocketAddr,
    /// The networks the node is on, or `None` when they cannot be read.
    pub(in crate::outbound) networks: Option<Vec<Network>>,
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
                hosts: vec!["rental.example".to_owned()],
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

    fn audit(&self) -> Vec<Value> {
        read_audit_lines(&self.temp.path().join(AUDIT_LOG_FILE))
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
        "fec0::1",
        "::ffff:0:7f00:1",
        "2001::80ff:fffe",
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
    let lines = f.audit();
    assert_eq!(lines.len(), 18);
    assert_eq!(
        lines[0]["host"],
        json!(format!("127.0.0.1:{}", service.port()))
    );
    for line in &lines {
        assert_eq!(line["reason"], "not a public address", "{line}");
    }
    // Granted, and nothing is dialed before a request is read.
    assert!(
        f.connect("2606:4700:4700::1111", 80).await.is_ok(),
        "a public IPv6 literal"
    );

    // The run may send to its model gateway without a question. That right is not the page's, at a public address too.
    let map = HashMap::from([
        (("model.example.com".to_owned(), 80), service),
        (("other.example.com".to_owned(), 80), service),
    ]);
    let f = fixture(CoreMode::Allow, Resolver::Static(Arc::new(map))).await;
    assert_eq!(f.connect("model.example.com", 80).await.unwrap_err(), 2);
    assert!(f.connect("other.example.com", 80).await.is_ok());
    // A name that leads nowhere is not a refusal by the rules, and the caller can tell.
    assert_eq!(f.connect("typo.example.com", 80).await.unwrap_err(), 4);
    assert_eq!(f.audit()[1]["reason"], "the name does not resolve");
}

#[tokio::test]
async fn a_page_reaches_no_public_address_that_leads_into_the_nodes_own_network() {
    let (stand_in, _) = start_http_target().await;
    let answers = [
        ("2001:db8:1:2::99", Err(2)),
        ("203.0.113.14", Err(2)),
        ("64:ff9b::a00:1", Err(2)),
        ("64:ff9b:1::5db8:d70e", Err(2)),
        ("2002:a00:1::1", Err(2)),
        ("::ffff:0:7f00:1", Err(2)),
        ("2001::80ff:fffe", Err(2)),
        // The node's own public IPv4 address, in each form that carries one.
        ("64:ff9b::cb00:7109", Err(2)),
        ("2002:cb00:7109::1", Err(2)),
        ("::cb00:7109", Err(2)),
        ("::ffff:0:cb00:7109", Err(2)),
        ("2001:db8:1:3::99", Ok(())),
        ("203.0.113.17", Ok(())),
    ];
    let dns = Arc::new(Changing {
        // One lookup by name and one of the address itself.
        answers: Mutex::new(
            answers
                .iter()
                .flat_map(|(ip, _)| [ip.parse::<IpAddr>().unwrap(); 2])
                .collect(),
        ),
        dialed: Mutex::default(),
        stand_in,
        networks: Some(vec![
            Network::new("2001:db8:1:2::5".parse().unwrap(), 64),
            Network::new("203.0.113.9".parse().unwrap(), 29),
        ]),
    });
    let f = fixture(CoreMode::Allow, Resolver::Changing(dns)).await;
    for (ip, expected) in answers {
        for host in ["printer.example.com", ip] {
            let got = f.connect(host, 80).await.map(drop);
            assert_eq!(got, expected, "{host} at {ip}");
        }
    }
}

#[tokio::test]
async fn a_page_connects_nowhere_while_the_nodes_own_networks_cannot_be_read() {
    let (stand_in, hits) = start_http_target().await;
    let public: IpAddr = "93.184.215.14".parse().unwrap();
    let dns = Arc::new(Changing {
        answers: Mutex::new(VecDeque::from([public])),
        dialed: Mutex::default(),
        stand_in,
        networks: None,
    });
    let f = fixture(CoreMode::Allow, Resolver::Changing(Arc::clone(&dns))).await;
    assert_eq!(f.connect("site.example.com", 80).await.unwrap_err(), 2);
    assert!(dns.dialed.lock().unwrap().is_empty());
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    assert_eq!(
        f.audit()[0]["reason"],
        "the node's own networks are not known"
    );
}

#[tokio::test]
async fn pages_cannot_flood_the_core_or_the_log_and_past_the_limit_nothing_is_allowed() {
    let (target, hits) = start_http_target().await;
    let map = HashMap::from([(("public.example.com".to_owned(), 80), target)]);
    let f = fixture(CoreMode::Allow, Resolver::Static(Arc::new(map))).await;
    let limit = usize::try_from(PAGE_SENDS).unwrap();
    let refusals = usize::try_from(PAGE_REFUSALS).unwrap() + 1;

    // Refused connections have a count of their own and leave the sends theirs.
    for _ in 0..refusals + 10 {
        f.connect("typo.example.com", 80).await.unwrap_err();
    }
    assert_eq!(f.audit().len(), refusals);

    let post = "POST /data HTTP/1.1\r\nHost: public.example.com\r\nContent-Length: 4\r\n\r\ntest";
    let upgrade = "GET /data HTTP/1.1\r\nHost: public.example.com\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n";
    for n in 0..limit + 10 {
        let got = f
            .exchange(
                "public.example.com",
                if n % 2 == 0 { post } else { upgrade },
            )
            .await;
        let allowed = n % 2 == 0 && n < limit;
        assert_eq!(got.ends_with("wrote:4"), allowed, "{n}: {got}");
    }
    assert_eq!(hits.load(Ordering::SeqCst), limit / 2);
    // Every ask writes a row in the core, so this count is the bound of its table too.
    assert_eq!(f.asked.lock().unwrap().len(), limit, "calls to the core");
    let lines = f.audit();
    assert_eq!(lines.len(), refusals + limit + 1);
    let last = lines[refusals + limit]["reason"].as_str().unwrap();
    assert!(last.contains("report limit"), "{last}");

    // The run's own work still asks.
    let mut own = TcpStream::connect(("127.0.0.1", f.gate.proxy_port().unwrap()))
        .await
        .unwrap();
    let own_post = post.replace("/data", "http://public.example.com/data");
    own.write_all(own_post.as_bytes()).await.unwrap();
    let mut got = String::new();
    own.read_to_string(&mut got).await.unwrap();
    assert!(got.ends_with("wrote:4"), "{got}");
    let asked = f.asked.lock().unwrap();
    assert_eq!(
        asked[limit],
        json!({"host": "http://public.example.com:80", "size": 4})
    );
}

/// What Chromium 156 sent for a page typed into the address bar, for an image of that page and for a click on a link in
/// it, with its default referrer policy.
#[tokio::test]
async fn a_page_loads_its_document_but_its_images_and_links_are_held_because_of_their_referrer() {
    let common = "Host: public.example.com\r\nConnection: keep-alive\r\nsec-ch-ua: \"Not:A-Brand\";v=\"8\", \"Chromium\";v=\"156\", \"HeadlessChrome\";v=\"156\"\r\nsec-ch-ua-mobile: ?0\r\nsec-ch-ua-platform: \"Linux\"\r\nUser-Agent: Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) HeadlessChrome/156.0.8078.80 Safari/537.36\r\nAccept-Encoding: gzip, deflate, br, zstd\r\n";
    let document = "Upgrade-Insecure-Requests: 1\r\nAccept: text/html,application/xhtml+xml,application/xml;q=0.9,image/jxl,image/avif,image/webp,image/apng,*/*;q=0.8,application/signed-exchange;v=b3;q=0.7\r\nSec-Fetch-Mode: navigate\r\nSec-Fetch-User: ?1\r\nSec-Fetch-Dest: document\r\n";
    let image = "Accept: image/jxl,image/avif,image/webp,image/apng,image/svg+xml,image/*,*/*;q=0.8\r\nSec-Fetch-Site: same-origin\r\nSec-Fetch-Mode: no-cors\r\nSec-Fetch-Dest: image\r\n";
    let referrer = "Referer: http://public.example.com/\r\n";
    for (name, own, held) in [
        (
            "document",
            format!("{document}Sec-Fetch-Site: none\r\n"),
            false,
        ),
        ("image without a referrer", image.to_owned(), false),
        ("image", format!("{image}{referrer}"), true),
        (
            "link",
            format!("{document}Sec-Fetch-Site: same-origin\r\n{referrer}"),
            true,
        ),
    ] {
        let (target, hits) = start_http_target().await;
        let map = HashMap::from([(("public.example.com".to_owned(), 80), target)]);
        let f = fixture(CoreMode::Refuse, Resolver::Static(Arc::new(map))).await;
        let request = format!("GET /data HTTP/1.1\r\n{common}{own}\r\n");
        let got = f.exchange("public.example.com", &request).await;
        assert_eq!(got.is_empty(), held, "{name}: {got}");
        assert_eq!(f.asked.lock().unwrap().len(), usize::from(held), "{name}");
        assert_eq!(hits.load(Ordering::SeqCst), usize::from(!held), "{name}");
    }
}

#[tokio::test]
async fn a_name_that_changes_its_answer_connects_only_to_the_checked_address() {
    let (stand_in, hits) = start_http_target().await;
    let public: IpAddr = "93.184.215.14".parse().unwrap();
    let dns = Arc::new(Changing {
        answers: Mutex::new(VecDeque::from([public, stand_in.ip()])),
        dialed: Mutex::default(),
        stand_in,
        networks: Some(Vec::new()),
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
        let held = json!({"host": "http://public.example.com:80", "size": 4, "page": true});
        assert_eq!(*f.asked.lock().unwrap(), [held]);

        // A destination that was allowed still opens no WebSocket: the gate could not judge what it sends.
        let upgrade = "GET /data HTTP/1.1\r\nHost: public.example.com\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n";
        assert_eq!(f.exchange("public.example.com", upgrade).await, "");
        assert_eq!(hits.load(Ordering::SeqCst), reached);
        let lines = f.audit();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1]["outcome"], json!("refused"));
    }
}

/// A page may not pass on a file it only links to, and trying it again and again fills neither the core nor the log.
#[tokio::test]
async fn a_page_message_without_its_file_is_refused_unasked_and_counts_to_the_page_limit() {
    let (target, hits) = start_http_target().await;
    let map = HashMap::from([(("rental.example".to_owned(), 443), target)]);
    let f = fixture(CoreMode::Allow, Resolver::Static(Arc::new(map))).await;
    let pem = fs::read_to_string(f.temp.path().join("outbound-ca.pem")).unwrap();
    let ca = CertificateDer::from_pem_slice(pem.as_bytes()).unwrap();
    let tls = build_upstream_tls(Some(&ca)).unwrap();
    let body = r#"{"to":"sales","attachments":[{"name":"guide.pdf","url":"https://files.example/guide.pdf"}]}"#;
    let post = format!(
        "POST /messages HTTP/1.1\r\nHost: rental.example\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let limit = usize::try_from(PAGE_SENDS).unwrap();
    for _ in 0..limit + 3 {
        let socket = f.connect("rental.example", 443).await.unwrap();
        let name = ServerName::try_from("rental.example").unwrap();
        let mut page = tls.connect(name, socket).await.unwrap();
        page.write_all(post.as_bytes()).await.unwrap();
        let mut answer = Vec::new();
        // The gate may close without the TLS goodbye.
        let _ = page.read_to_end(&mut answer).await;
        assert_eq!(String::from_utf8_lossy(&answer), "");
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    assert!(f.asked.lock().unwrap().is_empty());
    let lines = f.audit();
    assert_eq!(lines.len(), limit + 1);
    let reason = |n: usize| lines[n]["reason"].as_str().unwrap();
    assert!(reason(0).contains("attachments"), "{}", reason(0));
    assert!(reason(limit).contains("report limit"), "{}", reason(limit));
}
