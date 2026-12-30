//! A track's audio read in order while it downloads, one bounded range at a time.
//!
//! The stream host serves a plain GET at a trickle and drops long connections halfway without
//! saying so, but it answers a bounded `Range` request at full speed. So the body is asked for
//! a mebibyte at a time, each read has a deadline, and a range that stalls or breaks is asked
//! for again from the byte it stopped at. A url the host refuses partway through, which is what
//! a cold start token gets after its first megabyte or so, is renewed through the client that
//! handed it out, with a minted token when that client needs one, and read on from the same
//! byte.
//!
//! A stream url names two hosts that keep the file, the one it points at and a spare. A host can
//! be out of reach from one network while everything else works, so a host that stays silent has
//! its spare asked as well, and the stream goes on with whichever answers.
//!
//! A [`Locator`] names the same file to anyone who reads it with requests of their own, such as
//! a player starting a second download at a seek's target. It shares the url with the stream,
//! so a url either of them renews is the one the other asks with next.

use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use bytes::Bytes;

use crate::client::YtMusic;
use crate::context::Client;
use crate::models::AudioFormat;
use crate::player::param;

/// How much one request asks for. The stream host answers a range this long at full speed.
pub const CHUNK: u64 = 1024 * 1024;
/// How long a request or a read may go without a byte before the range is asked for again.
const STALL: Duration = Duration::from_secs(8);
/// How long a host may stay silent before the spare one is asked beside it. A host in reach
/// answers in well under half of this.
const HEDGE: Duration = Duration::from_secs(1);
/// How many times in a row the same byte may be asked for before the stream gives up.
const RETRIES: u32 = 3;
/// The headers every request to the stream host carries besides the client's `User-Agent`.
const HEADERS: [(&str, &str); 3] = [
    ("Accept-Encoding", "identity"),
    ("Origin", "https://www.youtube.com"),
    ("Referer", "https://www.youtube.com/"),
];

/// The body of one audio format, handed out chunk by chunk in file order.
pub struct AudioStream {
    http: reqwest::Client,
    locator: Locator,
    /// The next byte to hand out.
    offset: u64,
    /// The last byte the open request covers.
    end: u64,
    response: Option<reqwest::Response>,
    /// How many attempts in a row have failed at `offset`.
    failures: u32,
    /// The byte the last renewal was made at. A renewed url refused at that same byte ends the
    /// stream instead of renewing forever.
    renewed_at: Option<u64>,
}

/// Where the file of one audio stream is fetched from and how, for reading it from any byte
/// with requests of one's own. Clones share the url, so a renewal through one is seen by all.
#[derive(Clone)]
pub struct Locator {
    link: Arc<Mutex<Link>>,
    total: Option<u64>,
    /// How to ask for a fresh url once the host refuses this one. `None` for a stream opened
    /// without a client, which then ends at the first refusal.
    renewal: Option<Arc<Renewal>>,
}

/// The url a file is asked for at, and the user agent of the client that handed it out, which
/// the host expects to go with it.
struct Link {
    url: String,
    agent: &'static str,
}

/// What a stream needs to ask the player for a fresh url of the same file.
struct Renewal {
    client: Weak<YtMusic>,
    video_id: String,
    itag: u32,
    /// The client that handed out the url.
    from: Client,
}

impl AudioStream {
    /// Sends the first range request and checks the stream host accepts it. A refusal here is
    /// the same answer a probe would have got, so a caller can fall back to another url.
    pub async fn open(http: reqwest::Client, format: &AudioFormat) -> Result<Self> {
        let mut stream = Self {
            http,
            locator: Locator {
                link: Arc::new(Mutex::new(Link {
                    url: format.url.clone(),
                    agent: format.user_agent,
                })),
                total: format.content_length,
                renewal: None,
            },
            offset: 0,
            end: 0,
            response: None,
            failures: 0,
            renewed_at: None,
        };
        stream.request().await?;
        Ok(stream)
    }

    /// Lets the stream renew its url through `client` when the host refuses it partway through.
    /// `from` is the client that handed the url out, which decides how a new one is asked for.
    pub(crate) fn renewing(
        mut self,
        client: &Arc<YtMusic>,
        video_id: &str,
        itag: u32,
        from: Client,
    ) -> Self {
        self.locator.renewal = Some(Arc::new(Renewal {
            client: Arc::downgrade(client),
            video_id: video_id.to_string(),
            itag,
            from,
        }));
        self
    }

    /// The length of the body, when the player response gave one.
    pub fn total(&self) -> Option<u64> {
        self.locator.total
    }

    /// Where this stream's file is fetched from, for reading it from another byte. It shares
    /// the url with this stream, renewals included.
    pub fn locator(&self) -> Locator {
        self.locator.clone()
    }

    /// The next part of the body, or `None` once all of it has been handed out. Fails when the
    /// stream host refuses a range and the url cannot be renewed, or the same byte has stalled
    /// `RETRIES` times.
    pub async fn chunk(&mut self) -> Result<Option<Bytes>> {
        loop {
            if self.locator.total.is_some_and(|total| self.offset >= total) {
                return Ok(None);
            }
            if self.response.is_none() {
                match self.request().await {
                    Ok(()) => {}
                    Err(error) if error.is::<Refused>() => {
                        self.renew(error).await?;
                        continue;
                    }
                    Err(error) => {
                        self.retry(error)?;
                        continue;
                    }
                }
            }
            let Some(response) = self.response.as_mut() else {
                continue;
            };
            match tokio::time::timeout(STALL, response.chunk()).await {
                Ok(Ok(Some(chunk))) => {
                    self.offset += chunk.len() as u64;
                    self.failures = 0;
                    return Ok(Some(chunk));
                }
                Ok(Ok(None)) => {
                    self.response = None;
                    if self.offset <= self.end {
                        // Without a length, a range that ended early is the end of the file.
                        if self.locator.total.is_none() {
                            return Ok(None);
                        }
                        self.retry(anyhow::anyhow!("the range ended early"))?;
                    }
                }
                Ok(Err(error)) => self.retry(anyhow::Error::new(error.without_url()))?,
                Err(elapsed) => self.retry(anyhow::Error::new(elapsed))?,
            }
        }
    }

    /// Asks for the next range from `offset`.
    async fn request(&mut self) -> Result<()> {
        let end = match self.locator.total {
            Some(total) => (self.offset + CHUNK - 1).min(total.saturating_sub(1)),
            None => self.offset + CHUNK - 1,
        };
        let (url, agent) = self.locator.link();
        let (served, response) = request(&self.http, &url, agent, self.offset, end).await?;
        if served != url {
            self.locator.moved(&url, served);
        }
        self.end = end;
        self.response = Some(response);
        Ok(())
    }

    /// Swaps in a fresh url for the same file after the host refused this one, or hands back
    /// `refused` when there is no way to renew or a renewed url was already refused here.
    async fn renew(&mut self, refused: anyhow::Error) -> Result<()> {
        if self.locator.renewal.is_none() || self.renewed_at == Some(self.offset) {
            return Err(refused);
        }
        self.renewed_at = Some(self.offset);
        log::debug!(
            "player: {} was refused at byte {}, renewing the url",
            self.locator.video_id(),
            self.offset
        );
        self.locator
            .renew()
            .await
            .map_err(|error| refused.context(format!("cannot renew the url: {error:#}")))?;
        Ok(())
    }

    /// Drops the broken range so the next read asks again from `offset`, or gives up.
    fn retry(&mut self, error: anyhow::Error) -> Result<()> {
        self.response = None;
        self.failures += 1;
        if self.failures > RETRIES {
            return Err(error.context(format!(
                "the stream stalled at byte {} {RETRIES} times",
                self.offset
            )));
        }
        log::debug!(
            "player: the stream broke at byte {}, asking again: {error:#}",
            self.offset
        );
        Ok(())
    }
}

impl Locator {
    /// The url to ask for the file at now and the headers every request for it has to carry,
    /// the client's `User-Agent` among them. Both are read at once, so a renewal never pairs
    /// one client's url with another client's headers.
    pub fn request(&self) -> (String, Vec<(&'static str, &'static str)>) {
        let (url, agent) = self.link();
        let headers = std::iter::once(("User-Agent", agent))
            .chain(HEADERS)
            .collect();
        (url, headers)
    }

    /// The length of the file, when the player response gave one.
    pub fn total(&self) -> Option<u64> {
        self.total
    }

    /// Asks the player for a fresh url of the same file after the host refused the current one,
    /// and makes it the url every holder of this locator asks with. It fails for a stream opened
    /// without a client, once the client is gone, or when the fresh url names a file of another
    /// length.
    pub async fn renew(&self) -> Result<String> {
        let Some(renewal) = &self.renewal else {
            bail!("the stream has no way to renew its url");
        };
        let Some(client) = renewal.client.upgrade() else {
            bail!("the client that opened the stream is gone");
        };
        let format = client
            .renewed_audio(&renewal.video_id, renewal.itag, renewal.from)
            .await?;
        self.adopt(format)
    }

    /// Makes the url of `format` the one every holder asks with, just as it is, since the host
    /// it points at has been checked. Fails when it names a file of another length.
    fn adopt(&self, format: AudioFormat) -> Result<String> {
        if format.content_length != self.total {
            bail!(
                "the renewed url for {} is {:?} bytes long, not {:?}",
                self.video_id(),
                format.content_length,
                self.total
            );
        }
        let mut link = self.link.lock().unwrap_or_else(PoisonError::into_inner);
        link.url.clone_from(&format.url);
        link.agent = format.user_agent;
        Ok(format.url)
    }

    /// Makes `served` the url every holder asks with, after its host answered in place of the
    /// one in `asked`. A url renewed in the meantime stays.
    fn moved(&self, asked: &str, served: String) {
        let mut link = self.link.lock().unwrap_or_else(PoisonError::into_inner);
        if link.url == asked {
            link.url = served;
        }
    }

    /// The url and user agent to ask with now.
    fn link(&self) -> (String, &'static str) {
        let link = self.link.lock().unwrap_or_else(PoisonError::into_inner);
        (link.url.clone(), link.agent)
    }

    /// The video the file belongs to, for the log.
    fn video_id(&self) -> &str {
        self.renewal
            .as_ref()
            .map_or("the stream", |renewal| renewal.video_id.as_str())
    }
}

/// The stream host answered a range with an error status. Asking again gets the same answer.
#[derive(Debug)]
pub(crate) struct Refused(reqwest::StatusCode);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "stream host refused the download with status {} \
             (the proof-of-origin token it carried was not accepted)",
            self.0
        )
    }
}

impl std::error::Error for Refused {}

/// Asks for one range and hands back the response with the url that served it. The host `url`
/// points at is asked first, and its spare as well once that host fails or stays silent for
/// `HEDGE`. A refusal is about the url rather than the host, so it is final at once.
pub(crate) async fn request(
    http: &reqwest::Client,
    url: &str,
    agent: &'static str,
    start: u64,
    end: u64,
) -> Result<(String, reqwest::Response)> {
    let Some(spare) = spare(url) else {
        let response = ask(http, url, agent, start, end).await?;
        return Ok((url.to_string(), response));
    };
    let started = Instant::now();
    let mut first = std::pin::pin!(ask(http, url, agent, start, end));
    let failed = match tokio::time::timeout(HEDGE, &mut first).await {
        Ok(Ok(response)) => return Ok((url.to_string(), response)),
        Ok(Err(error)) if error.is::<Refused>() => return Err(error),
        Ok(Err(error)) => Some(error),
        Err(_) => None,
    };
    match &failed {
        Some(error) => log::debug!("player: {error:#}, asking {} instead", host(&spare)),
        None => log::debug!(
            "player: {} is silent after {HEDGE:?}, asking {} as well",
            host(url),
            host(&spare)
        ),
    }
    let mut second = std::pin::pin!(ask(http, &spare, agent, start, end));
    let answered = match failed {
        Some(error) => second.await.map_err(|other| neither(error, other)),
        None => tokio::select! {
            answered = &mut first => match answered {
                Ok(response) => return Ok((url.to_string(), response)),
                Err(error) if error.is::<Refused>() => return Err(error),
                Err(error) => second.await.map_err(|other| neither(error, other)),
            },
            answered = &mut second => match answered {
                Ok(response) => Ok(response),
                Err(other) => match first.await {
                    Ok(response) => return Ok((url.to_string(), response)),
                    Err(error) => Err(neither(error, other)),
                },
            },
        },
    }?;
    log::debug!(
        "player: {} serves the stream in place of {}, after {:?}",
        host(&spare),
        host(url),
        started.elapsed()
    );
    Ok((spare.clone(), answered))
}

/// Sends one range request to the host `url` points at and hands back the response once its
/// status says the body follows. An error names the host and what it was asked for, and never
/// the url, which is signed.
async fn ask(
    http: &reqwest::Client,
    url: &str,
    agent: &'static str,
    start: u64,
    end: u64,
) -> Result<reqwest::Response> {
    let mut sent = http
        .get(url)
        .header("Range", format!("bytes={start}-{end}"))
        .header("User-Agent", agent);
    for (name, value) in HEADERS {
        sent = sent.header(name, value);
    }
    let response = tokio::time::timeout(STALL, sent.send())
        .await
        .with_context(|| format!("{} did not answer", host(url)))?
        .map_err(|error| {
            let stage = match error.is_connect() {
                true => "connect to",
                false => "get an answer from",
            };
            anyhow::Error::new(error.without_url()).context(format!("cannot {stage} {}", host(url)))
        })?;
    let status = response.status();
    if !status.is_success() {
        return Err(
            anyhow::Error::new(Refused(status)).context(format!("{} refused the range", host(url)))
        );
    }
    Ok(response)
}

/// The error for a range neither host served. A refusal by the spare host leads, since a fresh
/// url may still get past it.
fn neither(first: anyhow::Error, spare: anyhow::Error) -> anyhow::Error {
    match spare.is::<Refused>() {
        true => spare.context(format!("{first:#}, and the spare host refused")),
        false => first.context(format!("neither stream host answered ({spare:#})")),
    }
}

/// `url` at the other host that keeps the same file. `mn` lists the nodes that have it and
/// `fvip` is the number of the server to ask at a node other than the first, which is how the
/// web player finds its way around a host it cannot reach. `None` when no other node is named.
fn spare(url: &str) -> Option<String> {
    let mut parsed = reqwest::Url::parse(url).ok()?;
    let (server, rest) = parsed.host_str()?.split_once("---")?;
    let (node, domain) = rest.split_once('.')?;
    let listed = param(&parsed, "mn")?;
    let other = listed
        .split(',')
        .find(|other| !other.is_empty() && *other != node)?;
    let server = match param(&parsed, "fvip") {
        Some(number) => {
            let kind = server.trim_end_matches(|digit: char| digit.is_ascii_digit());
            format!("{kind}{number}")
        }
        None => server.to_string(),
    };
    let host = format!("{server}---{other}.{domain}");
    parsed.set_host(Some(&host)).ok()?;
    Some(parsed.into())
}

/// The host of `url` for the log, which must not carry the signed rest of it.
fn host(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
        .unwrap_or_else(|| "the stream host".to_string())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    use super::*;

    const NEAR: &str = "rr4---sn-near.googlevideo.com";
    const SPARE: &str = "rr2---sn-spare.googlevideo.com";

    /// How the mocked host nearest to the listener takes a request.
    #[derive(Clone, Copy)]
    enum Near {
        Silent,
        Refusing,
        /// Answers that the body follows and closes before all of it has.
        Broken,
        /// Answers that the body follows and that it is empty.
        Empty,
        Late(Duration),
    }

    /// How many requests each of the mocked hosts got.
    #[derive(Default)]
    struct Asked {
        near: AtomicUsize,
        spare: AtomicUsize,
    }

    /// Both stream hosts on one local port, told apart by the `Host` header. The spare one
    /// always serves.
    async fn hosts(near: Near) -> (reqwest::Client, String, Arc<Asked>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let asked = Arc::new(Asked::default());
        let count = asked.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let count = count.clone();
                tokio::spawn(async move {
                    let mut head = vec![0; 4096];
                    let read = socket.read(&mut head).await.unwrap_or_default();
                    let head = String::from_utf8_lossy(&head[..read]).into_owned();
                    let mut status = "206 Partial Content";
                    let mut body = "abcd";
                    let mut length = body.len();
                    let at_spare = head.contains(SPARE);
                    match at_spare {
                        true => count.spare.fetch_add(1, Ordering::SeqCst),
                        false => count.near.fetch_add(1, Ordering::SeqCst),
                    };
                    match (at_spare, near) {
                        (true, _) => {}
                        (false, Near::Broken) => body = "ab",
                        (false, Near::Empty) => (body, length) = ("", 0),
                        (false, Near::Silent) => std::future::pending().await,
                        (false, Near::Refusing) => status = "403 Forbidden",
                        (false, Near::Late(wait)) => tokio::time::sleep(wait).await,
                    }
                    let answer = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}"
                    );
                    socket.write_all(answer.as_bytes()).await.ok();
                });
            }
        });
        (client(address), signed(address.port()), asked)
    }

    fn client(address: std::net::SocketAddr) -> reqwest::Client {
        reqwest::Client::builder()
            .no_proxy()
            .resolve(NEAR, address)
            .resolve(SPARE, address)
            .build()
            .unwrap()
    }

    fn signed(port: u16) -> String {
        format!("http://{NEAR}:{port}/videoplayback?mn=sn-near%2Csn-spare&fvip=2&sig=SECRET")
    }

    fn format(url: String) -> AudioFormat {
        AudioFormat {
            itag: 141,
            url,
            mime: "audio/mp4".into(),
            codec: "mp4a.40.2".into(),
            bitrate: 256_000,
            duration: None,
            content_length: Some(4),
            loudness_db: None,
            user_agent: "test",
        }
    }

    #[test]
    fn finds_the_spare_host() {
        let url = "https://rr4---sn-a.googlevideo.com/videoplayback?mn=sn-a%2Csn-b&fvip=2&sig=x%3D";
        let other =
            "https://rr2---sn-b.googlevideo.com/videoplayback?mn=sn-a%2Csn-b&fvip=2&sig=x%3D";
        assert_eq!(spare(url).as_deref(), Some(other));
        assert_eq!(host(&spare(other).unwrap()), "rr2---sn-a.googlevideo.com");
        for lone in [
            "https://rr4---sn-a.googlevideo.com/videoplayback?mn=sn-a&fvip=2",
            "https://rr4---sn-a.googlevideo.com/videoplayback",
            "https://example.com/videoplayback?mn=sn-a%2Csn-b&fvip=2",
        ] {
            assert_eq!(spare(lone), None);
        }
    }

    #[tokio::test]
    async fn a_silent_host_gives_way_to_the_spare() {
        let (http, url, asked) = hosts(Near::Silent).await;
        let started = Instant::now();
        let mut stream = AudioStream::open(http, &format(url)).await.unwrap();
        assert!(started.elapsed() < STALL / 2);
        assert_eq!(stream.chunk().await.unwrap().as_deref(), Some(&b"abcd"[..]));
        assert_eq!(asked.spare.load(Ordering::SeqCst), 1);
        // A second download started from the locator goes straight to the host that answered.
        assert_eq!(host(&stream.locator().request().0), SPARE);
    }

    #[tokio::test]
    async fn a_renewed_url_keeps_the_host_it_was_checked_at() {
        let (http, url, _) = hosts(Near::Silent).await;
        let stream = AudioStream::open(http, &format(url.clone())).await.unwrap();
        let locator = stream.locator();
        assert_eq!(host(&locator.request().0), SPARE);
        assert_eq!(locator.adopt(format(url.clone())).unwrap(), url);
        assert_eq!(locator.request().0, url);
    }

    #[tokio::test]
    async fn a_check_reads_the_body_and_names_the_host_that_served() {
        let checked = async |near| {
            let (http, url, _) = hosts(near).await;
            let mut api = YtMusic::anonymous();
            api.http = http;
            api.served(format(url)).await
        };
        assert_eq!(host(&checked(Near::Silent).await.unwrap().url), SPARE);
        let broken = format!("{:#}", checked(Near::Broken).await.unwrap_err());
        assert!(broken.contains("cannot read"), "{broken}");
        assert!(!broken.contains("SECRET"), "{broken}");
        assert!(checked(Near::Empty).await.is_err());
        assert!(checked(Near::Refusing).await.unwrap_err().is::<Refused>());
    }

    #[tokio::test]
    async fn a_download_stays_with_the_host_that_answered() {
        let (http, url, asked) = hosts(Near::Silent).await;
        let mut api = YtMusic::anonymous();
        api.http = http;
        let ranges = 12;
        let whole = AudioFormat {
            content_length: Some(ranges * CHUNK),
            ..format(url)
        };
        let data = api.download(&whole).await.unwrap();
        assert_eq!(data, b"abcd".repeat(ranges as usize));
        // Only the ranges asked for before any answer came in go to the silent host.
        assert_eq!(asked.near.load(Ordering::SeqCst), crate::player::PARALLEL);
        assert_eq!(asked.spare.load(Ordering::SeqCst), ranges as usize);
    }

    #[tokio::test]
    async fn a_refusal_is_final_without_the_spare() {
        let (http, url, asked) = hosts(Near::Refusing).await;
        let refused = AudioStream::open(http, &format(url)).await.err().unwrap();
        assert!(refused.is::<Refused>());
        let told = format!("{refused:#}");
        assert!(told.contains(NEAR) && !told.contains("SECRET"), "{told}");
        assert_eq!(asked.spare.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_late_answer_within_the_hedge_keeps_the_host() {
        let (http, url, asked) = hosts(Near::Late(HEDGE / 4)).await;
        let stream = AudioStream::open(http, &format(url)).await.unwrap();
        assert_eq!(host(&stream.locator().request().0), NEAR);
        assert_eq!(asked.spare.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn an_error_names_the_hosts_and_not_the_signed_url() {
        let closed = {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            listener.local_addr().unwrap()
        };
        let url = signed(closed.port());
        let error = AudioStream::open(client(closed), &format(url))
            .await
            .err()
            .unwrap();
        let told = format!("{error:#}");
        assert!(told.contains(NEAR) && told.contains(SPARE), "{told}");
        assert!(told.contains("cannot connect to"), "{told}");
        assert!(
            !told.contains("SECRET") && !told.contains("videoplayback"),
            "{told}"
        );
    }

    /// A stream over one local host that gives every request the same `answer`.
    async fn answering(answer: &'static str) -> Result<AudioStream> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let _ = socket.read(&mut [0; 4096]).await;
                let _ = socket.write_all(answer.as_bytes()).await;
            }
        });
        let format = AudioFormat {
            content_length: Some(8),
            ..format(format!(
                "http://127.0.0.1:{port}/videoplayback?ip=203.0.113.7"
            ))
        };
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        AudioStream::open(http, &format).await
    }

    #[tokio::test]
    async fn a_host_that_sends_nothing_ends_the_stream() {
        let empty =
            "HTTP/1.1 206 Partial Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let mut stream = answering(empty).await.unwrap();
        let read = tokio::time::timeout(Duration::from_secs(5), stream.chunk()).await;
        assert!(read.expect("the stream gives up").is_err());
    }

    #[tokio::test]
    async fn errors_leave_the_signed_url_out() {
        let broken =
            "HTTP/1.1 206 Partial Content\r\nContent-Length: 8\r\nConnection: close\r\n\r\nabcd";
        let mut stream = answering(broken).await.unwrap();
        assert_eq!(stream.chunk().await.unwrap().as_deref(), Some(&b"abcd"[..]));
        let unanswered = answering("").await.err().expect("no answer is an error");
        let told = format!("{unanswered:#}");
        assert!(
            told.contains("cannot get an answer from") && !told.contains("203.0.113.7"),
            "{told}"
        );
    }
}
