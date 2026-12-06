//! Loopback ports a test holds from the moment it picks them.
//!
//! Binding port 0, reading the number and closing the socket hands the
//! number back to the operating system: until something binds it again, any
//! other test in the process (or another process) can be given the same
//! port, and the later bind fails with `AddrInUse` or, worse, the test talks
//! to a stranger's server. A [`ReservedPort`] keeps the socket bound, so the
//! port is never free in between.
//!
//! Until a test serves on it, a reserved port behaves as a server that is
//! down: every connection is accepted and closed at once, before a byte is
//! read or written. [`ReservedPort::listen`] hands the same socket to the
//! test's own server, with no window.
//!
//! Why not a socket that is bound and never listens, which looks more like a
//! closed port? Linux refuses a connection to one, but macOS drops it, so the
//! client waits out its whole connect timeout.

use std::net::SocketAddr;

/// A loopback TCP port bound for one test, closing every connection until
/// [`Self::listen`] hands it to the test's server.
///
/// While it lives, nothing else can bind the port. Dropping it releases the
/// port.
#[derive(Debug)]
pub struct ReservedPort {
    port: u16,
    /// Ends the closing loop, which then returns the listener.
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    closing: Option<tokio::task::JoinHandle<tokio::net::TcpListener>>,
}

impl ReservedPort {
    /// Bind an ephemeral loopback port and close every connection to it.
    ///
    /// # Panics
    ///
    /// Outside a Tokio runtime, or when the operating system has no loopback
    /// port to give.
    pub fn new() -> Self {
        let std = std::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .expect("bind a loopback port");
        std.set_nonblocking(true)
            .expect("make the reserved socket nonblocking");
        let listener =
            tokio::net::TcpListener::from_std(std).expect("register the reserved socket");
        let port = listener
            .local_addr()
            .expect("read the reserved socket's address")
            .port();
        let (stop, mut stopped) = tokio::sync::oneshot::channel::<()>();
        let closing = tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = &mut stopped => return listener,
                    accepted = listener.accept() => {
                        // An error that persists (out of file descriptors)
                        // leaves the connection queued; without a pause the
                        // loop would spin on it.
                        if accepted.is_err() {
                            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                        }
                    }
                }
            }
        });
        Self {
            port,
            stop: Some(stop),
            closing: Some(closing),
        }
    }

    /// The port number.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Stop closing connections and return the socket, still bound and
    /// listening, for the test's own server. A connection waiting in the
    /// backlog meanwhile is the new server's to accept.
    ///
    /// # Panics
    ///
    /// When the closing loop panicked.
    pub async fn listen(mut self) -> tokio::net::TcpListener {
        let stop = self.stop.take().expect("listen is called once");
        let closing = self.closing.take().expect("listen is called once");
        let _ = stop.send(());
        closing
            .await
            .expect("the closing loop returns the listener")
    }
}

impl Default for ReservedPort {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for ReservedPort {
    fn drop(&mut self) {
        if let Some(closing) = self.closing.take() {
            closing.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    #[tokio::test]
    async fn a_reserved_port_closes_connections_and_cannot_be_bound_elsewhere() {
        let reserved = ReservedPort::new();
        let addr = SocketAddr::from(([127, 0, 0, 1], reserved.port()));
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let mut byte = [0u8; 1];
        let read = tokio::time::timeout(std::time::Duration::from_secs(10), stream.read(&mut byte))
            .await
            .expect("closed at once, not left hanging");
        assert!(
            matches!(read, Ok(0) | Err(_)),
            "nothing is served: {read:?}"
        );
        // `TcpListener::bind` sets SO_REUSEADDR, as every server in the suite
        // does; it still cannot take the port.
        let taken = tokio::net::TcpListener::bind(addr).await.unwrap_err();
        assert_eq!(taken.kind(), std::io::ErrorKind::AddrInUse);
    }

    #[tokio::test]
    async fn listen_serves_on_the_reserved_port() {
        let reserved = ReservedPort::new();
        let port = reserved.port();
        let listener = reserved.listen().await;
        assert_eq!(listener.local_addr().unwrap().port(), port);
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let (connected, accepted) =
            tokio::join!(tokio::net::TcpStream::connect(addr), listener.accept());
        connected.unwrap();
        accepted.unwrap();
    }
}
