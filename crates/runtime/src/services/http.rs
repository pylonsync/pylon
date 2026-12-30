//! The HTTP client for service instances.
//!
//! An instance may be silent for a long time and still answer, so a request
//! waits up to [`SILENCE`]. A blocked socket read cannot be stopped from
//! another thread, so each read and write returns every second to check
//! whether the function call still waits.

use std::cell::RefCell;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ureq::{ReadWrite, TlsConnector};

/// How long a request waits for the instance to accept the connection. A
/// sleeping machine wakes within this.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// How long an instance may send or take nothing before the request is
/// dropped.
const SILENCE: Duration = Duration::from_secs(900);
const CHECK_EVERY: Duration = Duration::from_secs(1);

thread_local! {
    /// Set while this thread works for a function call: true once the call
    /// no longer waits. Connections are kept and used again by other
    /// threads, so the flag belongs to the thread.
    static ABANDONED: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

/// Stop the requests of this thread once `abandoned` is true.
pub(super) fn stop_when(abandoned: Arc<AtomicBool>) {
    ABANDONED.with(|a| *a.borrow_mut() = Some(abandoned));
}

fn is_abandoned() -> bool {
    ABANDONED.with(|a| {
        a.borrow()
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::SeqCst))
    })
}

pub(super) struct Client {
    tls: ureq::Agent,
    plain: ureq::Agent,
}

impl Client {
    pub(super) fn new() -> Self {
        let agent = |connector: Connector| {
            ureq::AgentBuilder::new()
                // A redirect would send the instance's token to another host.
                .redirects(0)
                .timeout_connect(CONNECT_TIMEOUT)
                .tls_connector(Arc::new(connector))
                .build()
        };
        Self {
            tls: agent(Connector::Tls(Arc::new(tls_config()))),
            plain: agent(Connector::Plain),
        }
    }

    /// A request to `path` of the instance at `base`.
    pub(super) fn request(&self, method: &str, base: &str, path: &str) -> ureq::Request {
        let plain = base.strip_prefix("http://").map(|authority| {
            // The client calls the connector for https URLs only, so a plain
            // instance has an https URL with its port in it.
            let has_port = authority
                .rsplit_once(':')
                .is_some_and(|(_, port)| port.parse::<u16>().is_ok());
            let port = if has_port { "" } else { ":80" };
            format!("https://{authority}{port}{path}")
        });
        match plain {
            Some(url) => self.plain.request(method, &url),
            None => self.tls.request(method, &format!("{base}{path}")),
        }
    }
}

fn tls_config() -> rustls::ClientConfig {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth()
}

enum Connector {
    Tls(Arc<rustls::ClientConfig>),
    Plain,
}

impl TlsConnector for Connector {
    fn connect(
        &self,
        dns_name: &str,
        io: Box<dyn ReadWrite>,
    ) -> Result<Box<dyn ReadWrite>, ureq::Error> {
        let io = Box::new(Waiting(io));
        match self {
            Self::Tls(config) => config.connect(dns_name, io),
            Self::Plain => Ok(io),
        }
    }
}

/// A connection whose reads and writes wait for [`SILENCE`], and end early
/// when the call is abandoned.
#[derive(Debug)]
struct Waiting(Box<dyn ReadWrite>);

impl Waiting {
    fn wait<T>(
        &mut self,
        mut once: impl FnMut(&mut dyn ReadWrite) -> io::Result<T>,
    ) -> io::Result<T> {
        if let Some(socket) = self.0.socket() {
            socket.set_read_timeout(Some(CHECK_EVERY))?;
            socket.set_write_timeout(Some(CHECK_EVERY))?;
        }
        let started = Instant::now();
        loop {
            if is_abandoned() {
                return Err(io::Error::other("the request was cancelled"));
            }
            match once(&mut *self.0) {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    if started.elapsed() >= SILENCE {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            format!("no data for {} seconds", SILENCE.as_secs()),
                        ));
                    }
                }
                done => return done,
            }
        }
    }
}

impl Read for Waiting {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.wait(|io| io.read(buf))
    }
}

impl Write for Waiting {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.wait(|io| io.write(buf))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl ReadWrite for Waiting {
    fn socket(&self) -> Option<&TcpStream> {
        self.0.socket()
    }
}
