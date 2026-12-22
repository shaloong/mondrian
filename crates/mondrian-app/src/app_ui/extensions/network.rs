//! A reviewed, fixed GET endpoint supplies bounded shot data. An Extension
//! never receives a general-purpose socket, an ambient credential, or the
//! ability to repurpose another package's publication.
use super::{admission::Pool, broker, storage};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};
use url::{Host, Url};

const MAX_URL: usize = 2048;
const MAX_DESTINATIONS: usize = 32;
const DEADLINE: Duration = Duration::from_secs(10);
const RECHECK: Duration = Duration::from_millis(100);

// OS name resolution can block after a request is cancelled. Bound those
// calls independently of the HTTP operations and never wait for them when
// the request's deadline expires.
static RESOLVERS: Pool = Pool::new(4, "extension name resolution busy");

async fn resolve_bounded(
    pool: &'static Pool,
    lookup: impl FnOnce() -> std::io::Result<Vec<SocketAddr>> + Send + 'static,
) -> Result<Vec<SocketAddr>> {
    let permit = pool.acquire()?;
    let (sender, receiver) = tokio::sync::oneshot::channel();
    thread::Builder::new().name("extension-resolver".into()).spawn(move || {
        // A timed-out caller cannot release the slot while getaddrinfo runs.
        let _permit = permit;
        let _ = sender.send(lookup());
    })?;
    receiver
        .await
        .context("name resolver stopped")?
        .map_err(|_| anyhow::anyhow!("network endpoint resolution failed"))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Scope {
    #[default]
    Public,
    Local,
}

impl Scope {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Public => "extension-network-scope-public",
            Self::Local => "extension-network-scope-local",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Endpoint {
    pub url: String,
    #[serde(default)]
    pub scope: Scope,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Import {
    pub endpoint: Endpoint,
    pub fields: Vec<broker::Field>,
}

impl Endpoint {
    pub(super) fn parse(&self) -> Result<Url> {
        ensure!(
            (1..=MAX_URL).contains(&self.url.len())
                && self.url.trim() == self.url
                && !self.url.chars().any(char::is_control),
            "invalid network endpoint text"
        );
        let url = Url::parse(&self.url).map_err(|_| anyhow::anyhow!("invalid network endpoint"))?;
        ensure!(
            matches!(url.scheme(), "http" | "https")
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none()
                && url.port_or_known_default().is_some_and(|port| port > 0),
            "expected an HTTP(S) endpoint without credentials or fragment"
        );
        match url.host().context("network endpoint missing host")? {
            Host::Ipv4(address) => self.check_address(address.into())?,
            Host::Ipv6(address) => self.check_address(address.into())?,
            Host::Domain(_) => {}
        }
        Ok(url)
    }

    pub(super) fn display_url(&self) -> String {
        self.parse().map_or_else(|_| self.url.clone(), |url| url.to_string())
    }

    fn check_address(&self, address: IpAddr) -> Result<()> {
        ensure!(
            address_scope(address) == Some(self.scope),
            "network destination outside the declared address scope"
        );
        Ok(())
    }
}

fn v4_scope(ip: Ipv4Addr) -> Option<Scope> {
    let [a, b, c, _] = ip.octets();
    if ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || (a == 100 && (64..=127).contains(&b))
    {
        return Some(Scope::Local);
    }
    // Special-purpose, multicast and reserved ranges aren't general
    // web-service destinations. In particular, 0/8 isn't a public alternative
    // spelling for a local destination.
    if a == 0
        || a >= 224
        || ip.is_documentation()
        || (a == 192 && b == 0 && c == 0)
        || (a == 192 && b == 88 && c == 99)
        || (a == 198 && (b == 18 || b == 19))
    {
        return None;
    }
    Some(Scope::Public)
}

fn v6_scope(ip: Ipv6Addr) -> Option<Scope> {
    if let Some(address) = ip.to_ipv4_mapped() {
        return v4_scope(address);
    }
    if ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local() {
        return Some(Scope::Local);
    }
    let [a, b, c, d, e, f, g, h] = ip.segments();
    // The well-known NAT64 prefix embeds an IPv4 destination.
    if [a, b, c, d, e, f] == [0x64, 0xff9b, 0, 0, 0, 0] {
        return v4_scope(Ipv4Addr::from((u32::from(g) << 16) | u32::from(h)));
    }
    if a & 0xe000 != 0x2000
        || (a == 0x2001 && (b < 0x0200 || b == 0x0db8))
        || a == 0x2002
        || (a == 0x3fff && b & 0xf000 == 0)
    {
        return None;
    }
    Some(Scope::Public)
}

fn address_scope(address: IpAddr) -> Option<Scope> {
    match address {
        IpAddr::V4(ip) => v4_scope(ip),
        IpAddr::V6(ip) => v6_scope(ip),
    }
}

async fn fetch_bytes(endpoint: &Endpoint, check: &impl Fn() -> Result<()>) -> Result<Vec<u8>> {
    check()?;
    let url = endpoint.parse()?;
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .referer(false)
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .connect_timeout(Duration::from_secs(3))
        .timeout(DEADLINE)
        .pool_max_idle_per_host(0);
    if let Some(Host::Domain(name)) = url.host() {
        let port = url.port_or_known_default().context("missing endpoint port")?;
        let lookup_name = name.to_owned();
        let mut addresses = resolve_bounded(&RESOLVERS, move || {
            Ok((lookup_name.as_str(), port)
                .to_socket_addrs()?
                .take(MAX_DESTINATIONS + 1)
                .collect())
        })
        .await?;
        ensure!(
            !addresses.is_empty() && addresses.len() <= MAX_DESTINATIONS,
            "invalid network destination set"
        );
        addresses.retain(|address| endpoint.check_address(address.ip()).is_ok());
        ensure!(
            !addresses.is_empty(),
            "network destination outside the declared address scope"
        );
        // The connection uses the validated addresses without a second
        // resolving step. The original host remains the TLS server name.
        builder = builder.resolve_to_addrs(name, &addresses);
    }
    let client = builder.build().context("network client initialization failed")?;
    check()?;
    let mut response = client
        .get(url)
        .header(reqwest::header::ACCEPT, "application/json")
        .header(reqwest::header::ACCEPT_ENCODING, "identity")
        .header(reqwest::header::USER_AGENT, "Mondrian/extension-network-v1")
        .send()
        .await
        .map_err(|error| error.without_url())
        .context("network request failed")?;
    ensure!(
        response.status().is_success(),
        "network response status {}",
        response.status()
    );
    ensure!(
        response.content_length().is_none_or(|n| n <= broker::SHOT_DATA_MAX),
        "network data exceeds the size limit"
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| error.without_url())
        .context("network response failed")?
    {
        ensure!(
            bytes
                .len()
                .checked_add(chunk.len())
                .is_some_and(|len| len as u64 <= broker::SHOT_DATA_MAX),
            "network data exceeds the size limit"
        );
        bytes.extend_from_slice(&chunk);
    }
    check()?;
    Ok(bytes)
}

async fn wait_revoked(check: &impl Fn() -> Result<()>) -> anyhow::Error {
    loop {
        tokio::time::sleep(RECHECK).await;
        if let Err(error) = check() {
            return error;
        }
    }
}

fn read_with_check(endpoint: &Endpoint, check: impl Fn() -> Result<()>) -> Result<Vec<u8>> {
    check()?;
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    runtime.block_on(async {
        tokio::select! {
            biased;
            error=wait_revoked(&check)=>Err(error),
            response=tokio::time::timeout(DEADLINE,fetch_bytes(endpoint,&check))=>
                response.context("network request deadline exceeded")?,
        }
    })
}

pub(super) fn read(
    endpoint: &Endpoint,
    path: &Path,
    source: storage::Source,
    stop: &AtomicBool,
) -> Result<Vec<Vec<broker::Setting>>> {
    let bytes = read_with_check(endpoint, || {
        ensure!(!stop.load(Ordering::Acquire), "extension cancelled");
        storage::check_source(path, source)
    })?;
    broker::decode_shot_data(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
    };

    #[test]
    fn cancelled_dns_lookup_retains_its_budget_without_stalling_http_shutdown() {
        static POOL: Pool = Pool::new(1, "resolver busy");
        let (started_tx, started) = tokio::sync::oneshot::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        let (finished, shutdown) = std::sync::mpsc::channel();
        let caller = thread::spawn(move || {
            let runtime =
                tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            runtime.block_on(async {
                let lookup = resolve_bounded(&POOL, move || {
                    let _ = started_tx.send(());
                    blocked.recv().unwrap();
                    Ok(Vec::new())
                });
                tokio::pin!(lookup);
                tokio::select! {
                    _ = &mut lookup => panic!("blocked lookup completed"),
                    result = started => result.unwrap(),
                }
                assert!(POOL.acquire().is_err());
            });
            // No Tokio blocking task is left to join.
            drop(runtime);
            finished.send(()).unwrap();
        });
        let stopped = shutdown.recv_timeout(Duration::from_secs(2));
        // The resolver still holds its permit after the caller's shutdown.
        let busy = POOL.acquire().is_err();
        release.send(()).unwrap();
        caller.join().unwrap();
        assert!(stopped.is_ok(), "DNS blocked runtime shutdown");
        assert!(busy, "cancelled DNS lookup released its budget early");
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            if let Ok(permit) = POOL.acquire() {
                drop(permit);
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "resolver permit leaked"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn endpoint_parsing_distinguishes_public_and_local_address_scopes() {
        let parse = |url: &str, scope| Endpoint { url: url.into(), scope }.parse();
        assert!(parse("https://example.com/shots", Scope::Public).is_ok());
        assert!(parse("http://127.0.0.1:1234/shots", Scope::Local).is_ok());
        assert!(parse("http://[::1]:1234/shots", Scope::Local).is_ok());
        for url in [
            "http://127.0.0.1/shots",
            "http://0177.0.0.1/shots",
            "http://[::ffff:127.0.0.1]/shots",
            "http://169.254.169.254/shots",
            "http://224.0.0.1/shots",
            "http://192.0.2.1/shots",
            "https://u:p@example.com/shots",
            "https://example.com/shots#hidden",
            "file:///tmp/file",
        ] {
            assert!(parse(url, Scope::Public).is_err(), "{url}");
        }
        assert!(parse("https://8.8.8.8/shots", Scope::Local).is_err());
        assert_eq!(
            address_scope("64:ff9b::808:808".parse().unwrap()),
            Some(Scope::Public)
        );
        assert_eq!(
            address_scope("64:ff9b::7f00:1".parse().unwrap()),
            Some(Scope::Local)
        );
        assert_eq!(address_scope("2001:db8::1".parse().unwrap()), None);
    }

    fn exchange(reply: String) -> (Endpoint, thread::JoinHandle<String>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let task = thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(4);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            std::time::Instant::now() < deadline,
                            "no authorized request"
                        );
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!("{e}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut buffer = [0; 512];
                let n = stream.read(&mut buffer).unwrap();
                assert!(n > 0 && request.len() + n <= 4096);
                request.extend_from_slice(&buffer[..n]);
            }
            stream.write_all(reply.as_bytes()).unwrap();
            String::from_utf8(request).unwrap()
        });
        (
            Endpoint {
                url: format!("http://localhost:{port}/shots?count=2"),
                scope: Scope::Local,
            },
            task,
        )
    }

    #[test]
    fn broker_uses_only_the_approved_request_and_bounded_response() {
        let body = r#"{"api":1,"rows":[[{"scale":[1.0,2.0]}]]}"#;
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let (endpoint, server) = exchange(reply);
        assert_eq!(
            read_with_check(&endpoint, || Ok(())).unwrap(),
            body.as_bytes()
        );
        let request = server.join().unwrap().to_lowercase();
        assert!(request.starts_with("get /shots?count=2 http/1.1\r\n"));
        for header in ["\r\nauthorization:", "\r\ncookie:", "\r\nreferer:"] {
            assert!(!request.contains(header), "{header}");
        }

        let redirect = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        redirect.set_nonblocking(true).unwrap();
        let reply=format!("HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{}/other\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",redirect.local_addr().unwrap().port());
        let (endpoint, server) = exchange(reply);
        assert!(read_with_check(&endpoint, || Ok(())).is_err());
        server.join().unwrap();
        assert_eq!(
            redirect.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            broker::SHOT_DATA_MAX + 1
        );
        let (endpoint, server) = exchange(reply);
        assert!(read_with_check(&endpoint, || Ok(())).is_err());
        server.join().unwrap();

        let endpoint = Endpoint {
            url: "http://localhost:1/shots".into(),
            scope: Scope::Public,
        };
        assert!(read_with_check(&endpoint, || Ok(()))
            .unwrap_err()
            .to_string()
            .contains("address scope"));
    }
}
