use std::error::Error as StdError;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{ACCEPT, CONTENT_TYPE};
use reqwest::redirect::Policy;
use reqwest::{Client, StatusCode, Url};
use thiserror::Error;
use tokio::net;

/// Together with the time that the sandbox needs to open an image, this must stay below the
/// time that ragent waits for a tool.
const TIME_LIMIT: Duration = Duration::from_secs(30);
const MAX_BYTES: usize = 20_000_000;
const MAX_REDIRECTS: usize = 5;
// Some sites refuse programs that do not say what they are.
const USER_AGENT: &str = concat!("ragent/", env!("CARGO_PKG_VERSION"));

#[derive(Debug, Error)]
pub enum DownloadError {
    #[error("{0:?} is not a web address that starts with http:// or https://")]
    InvalidAddress(String),
    #[error("{0} is not on the public internet, so it is not opened")]
    NotPublic(String),
    #[error("the server replied {0}")]
    Status(StatusCode),
    #[error(
        "this address leads to a page, not to an image: use the address of the image itself, \
         which may be in the page"
    )]
    Page,
    #[error("the file is larger than {} MB", MAX_BYTES / 1_000_000)]
    TooLarge,
    #[error("the download failed")]
    Failed(#[from] reqwest::Error),
}

/// Whether a server at this address may be contacted.
type Allowed = fn(IpAddr) -> bool;

/// Downloads files from the public internet only, so that the model cannot reach the
/// services of this machine and its network.
pub struct Downloader {
    client: Client,
    allowed: Allowed,
}

impl Downloader {
    pub fn new() -> Result<Self, DownloadError> {
        Self::with_allowed(is_public)
    }

    pub fn with_allowed(allowed: Allowed) -> Result<Self, DownloadError> {
        let redirects = Policy::custom(move |attempt| {
            if attempt.previous().len() > MAX_REDIRECTS {
                return attempt.error("too many redirects");
            }
            match check(attempt.url(), allowed) {
                Ok(()) => attempt.follow(),
                Err(error) => attempt.error(error),
            }
        });
        let client = Client::builder()
            .user_agent(USER_AGENT)
            .timeout(TIME_LIMIT)
            .redirect(redirects)
            .dns_resolver(AllowedOnly(allowed))
            // A proxy would look up names itself, past the check.
            .no_proxy()
            .build()?;
        Ok(Self { client, allowed })
    }

    /// Returns the contents of what should be an image. Only opening it can tell.
    pub async fn download(&self, address: &str) -> Result<Vec<u8>, DownloadError> {
        let url =
            Url::parse(address).map_err(|_| DownloadError::InvalidAddress(address.to_string()))?;
        check(&url, self.allowed)?;
        let mut response = self
            .client
            .get(url)
            .header(ACCEPT, "image/png,image/jpeg,image/webp,image/*;q=0.8")
            .send()
            .await?;
        if !response.status().is_success() {
            return Err(DownloadError::Status(response.status()));
        }
        let is_page = response
            .headers()
            .get(CONTENT_TYPE)
            .is_some_and(|kind| kind.as_bytes().starts_with(b"text/html"));
        if is_page {
            return Err(DownloadError::Page);
        }
        let mut file = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if file.len() + chunk.len() > MAX_BYTES {
                return Err(DownloadError::TooLarge);
            }
            file.extend_from_slice(&chunk);
        }
        Ok(file)
    }
}

/// Checks what the resolver does not see: the scheme, and a host given as an IP address.
fn check(url: &Url, allowed: Allowed) -> Result<(), DownloadError> {
    let host = match url.host_str() {
        Some(host) if matches!(url.scheme(), "http" | "https") => host,
        _ => return Err(DownloadError::InvalidAddress(url.to_string())),
    };
    let literal = host.trim_start_matches('[').trim_end_matches(']');
    match literal.parse() {
        Ok(ip) if !allowed(ip) => Err(DownloadError::NotPublic(host.to_string())),
        _ => Ok(()),
    }
}

/// Looks names up, and leaves out the addresses that are not allowed. The connection is made
/// to one of the others, so a name cannot lead elsewhere after the check.
struct AllowedOnly(Allowed);

impl Resolve for AllowedOnly {
    fn resolve(&self, name: Name) -> Resolving {
        let allowed = self.0;
        Box::pin(async move {
            let found: Vec<SocketAddr> = net::lookup_host((name.as_str(), 0))
                .await?
                .filter(|address| allowed(address.ip()))
                .collect();
            if found.is_empty() {
                let refusal = DownloadError::NotPublic(name.as_str().to_string());
                return Err(Box::new(refusal) as Box<dyn StdError + Send + Sync>);
            }
            Ok(Box::new(found.into_iter()) as Addrs)
        })
    }
}

fn is_public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => is_public_v4(ip),
        IpAddr::V6(ip) => is_public_v6(ip),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let special = match ip.octets() {
        [0, ..] => true,
        // Shared by the customers of a provider.
        [100, second, ..] => (64..128).contains(&second),
        [192, 0, 0, _] => true,
        // For measuring networks.
        [198, 18 | 19, ..] => true,
        // Multicast, reserved and broadcast.
        [224..=255, ..] => true,
        _ => false,
    };
    !(special || ip.is_private() || ip.is_loopback() || ip.is_link_local() || ip.is_documentation())
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    match ip.segments() {
        // Tunnels and other special uses, some of which contain an IPv4 address.
        [0x2001, second, ..] => second >= 0x200 && second != 0xdb8,
        [0x2002, ..] => false,
        [0x3fff, second, ..] => second >= 0x1000,
        // The only part from which public addresses are given out.
        [first, ..] => (0x2000..0x4000).contains(&first),
    }
}

/// Replies to one request after the other, and returns the address to send them to.
#[cfg(test)]
pub fn serve(replies: Vec<Vec<u8>>) -> std::io::Result<String> {
    use std::io::{BufRead, BufReader, Write};

    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let address = format!("http://{}", listener.local_addr()?);
    std::thread::spawn(move || {
        for reply in replies {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let request = BufReader::new(&stream).lines().map_while(Result::ok);
            request.take_while(|line| !line.is_empty()).for_each(drop);
            // The client may hang up before the end.
            let _ = stream.write_all(&reply);
        }
    });
    Ok(address)
}

#[cfg(test)]
pub fn reply(status: &str, header: &str, body: &[u8]) -> Vec<u8> {
    let head = format!("HTTP/1.1 {status}\r\n{header}\r\nConnection: close\r\n\r\n");
    [head.as_bytes(), body].concat()
}

#[cfg(test)]
pub fn is_mock(ip: IpAddr) -> bool {
    ip == Ipv4Addr::LOCALHOST
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &str = "Content-Type: image/png";

    async fn download(replies: Vec<Vec<u8>>) -> Result<Vec<u8>, String> {
        let address = serve(replies).unwrap();
        download_from(Downloader::with_allowed(is_mock).unwrap(), &address).await
    }

    async fn download_from(downloader: Downloader, address: &str) -> Result<Vec<u8>, String> {
        let result = downloader.download(address).await;
        result.map_err(|error| format!("{:#}", anyhow::Error::from(error)))
    }

    #[tokio::test]
    async fn returns_the_file() {
        let file = download(vec![reply("200 OK", PNG, b"\x89PNG")]).await;

        assert_eq!(file.unwrap(), b"\x89PNG");
    }

    #[tokio::test]
    async fn follows_a_redirect() {
        let moved = reply("302 Found", "Location: /image.png", b"");

        let file = download(vec![moved, reply("200 OK", PNG, b"image")]).await;

        assert_eq!(file.unwrap(), b"image");
    }

    #[tokio::test]
    async fn gives_up_after_too_many_redirects() {
        let moved = reply("302 Found", "Location: /again", b"");

        let error = download(vec![moved; 10]).await.unwrap_err();

        assert!(error.contains("too many redirects"), "{error}");
    }

    #[tokio::test]
    async fn does_not_follow_a_redirect_to_an_address_that_is_not_allowed() {
        for (target, reason) in [
            ("http://127.0.0.2:1/", "not on the public internet"),
            ("file:///etc/passwd", "replied 302"),
        ] {
            let moved = reply("302 Found", &format!("Location: {target}"), b"");

            let error = download(vec![moved]).await.unwrap_err();

            assert!(error.contains(reason), "{error}");
        }
    }

    #[tokio::test]
    async fn refuses_this_machine_by_address_and_by_name() {
        let address = serve(vec![reply("200 OK", PNG, b"secret")]).unwrap();
        let port = address.rsplit(':').next().unwrap();

        for host in ["127.0.0.1", "localhost", "2130706433", "[::ffff:127.0.0.1]"] {
            let address = format!("http://{host}:{port}/");
            let error = download_from(Downloader::new().unwrap(), &address)
                .await
                .unwrap_err();

            assert!(error.contains("not on the public internet"), "{error}");
        }
    }

    #[tokio::test]
    async fn refuses_what_is_not_a_web_address() {
        for address in ["image.png", "file:///etc/passwd", "data:image/png,x"] {
            let error = download_from(Downloader::new().unwrap(), address)
                .await
                .unwrap_err();

            assert!(error.contains("not a web address"), "{error}");
        }
    }

    #[tokio::test]
    async fn explains_that_a_page_is_not_an_image() {
        let html = "Content-Type: text/html; charset=utf-8";

        let error = download(vec![reply("200 OK", html, b"<p>")]).await;

        assert!(error.unwrap_err().contains("leads to a page"));
    }

    #[tokio::test]
    async fn reports_the_status_of_a_failure() {
        let error = download(vec![reply("404 Not Found", PNG, b"")]).await;

        assert_eq!(error.unwrap_err(), "the server replied 404 Not Found");
    }

    #[tokio::test]
    async fn stops_at_a_file_that_is_too_large() {
        let file = vec![0; MAX_BYTES + 1];

        let error = download(vec![reply("200 OK", PNG, &file)]).await;

        assert_eq!(error.unwrap_err(), "the file is larger than 20 MB");
    }

    #[test]
    fn knows_which_addresses_are_public() {
        for ip in ["1.1.1.1", "172.32.0.1", "100.128.0.1", "2606:4700::1111"] {
            assert!(is_public(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "0.0.0.0",
            "10.0.0.1",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "172.17.0.1",
            "192.0.0.1",
            "192.168.1.1",
            "198.18.0.1",
            "203.0.113.1",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::ffff:10.0.0.1",
            "64:ff9b::a00:1",
            "2001:0:1::1",
            "2001:db8::1",
            "2002:a00:1::1",
            "3fff::1",
            "fc00::1",
            "fe80::1",
            "ff02::1",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
    }
}
