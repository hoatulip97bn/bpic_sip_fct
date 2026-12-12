//! TCP fixture link: the byte-exact [`UartPort`] contract over a LAN/IP
//! socket.
//!
//! Why this exists (audit F6 — `docs/BPIC_CYG_Wire_Audit_and_Transports.md`
//! §4): the vendor's own device layer runs ONE API over three transports —
//! `ZmqDevice.lua:31-35`, `type ∈ {tcp, serial, zmqclient}` — and its TCP
//! backend (`ZmqTcpClient.lua`) carries the same verb surface as its serial
//! one (ClearBuffer/WriteString/WaitDetect/Read). The fixture's wire
//! contract (LF-terminated commands, `_done\r\n` completions) is
//! transport-agnostic; the vendor even exposes UART services as TCP ports
//! (`TesterConfig/zmqports.json`: `UART_PORT 7000`, `FIXTURE_CTRL_PORT
//! 6490`). A station whose fixture sits behind a device server on the LAN
//! therefore speaks the same bytes over a socket — the transport belongs in
//! `hal`, never in the codec.
//!
//! What this is NOT: a ZMQ client. The vendor's ZMQ mesh (TEST_ENGINE,
//! SEQUENCER, DATALOGGER services) is internal to its test manager. If the
//! station ever reaches a fixture through one of those services, the service
//! itself speaks this byte stream on a TCP port and `TcpLink` connects to it
//! directly — no ZMQ dependency needed here.

use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use bpic_domain::Result;

use crate::UartPort;

/// Default connect wait: a fixture endpoint that is not there must fail
/// fast and say why, exactly like a missing COM port does.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

/// Per-read wait. Small on purpose: exchange loops poll the port, and a read
/// that blocks for seconds would mask a dead peer as slowness.
pub const DEFAULT_READ_TIMEOUT: Duration = Duration::from_millis(50);

/// One TCP connection to a fixture endpoint (`ip:port`).
///
/// Implements the same [`UartPort`] contract as the Windows serial port:
/// exact bytes in, exact bytes out, no newline conversion anywhere.
#[derive(Debug)]
pub struct TcpLink {
    stream: TcpStream,
}

impl TcpLink {
    /// Connect to `addr` (`ip:port`) with the default bounded waits.
    pub fn connect(addr: &str) -> Result<Self> {
        Self::connect_with(addr, DEFAULT_CONNECT_TIMEOUT, DEFAULT_READ_TIMEOUT)
    }

    /// Connect with explicit timeouts (tests, and any caller that needs a
    /// different poll granularity).
    pub fn connect_with(
        addr: &str,
        connect_timeout: Duration,
        read_timeout: Duration,
    ) -> Result<Self> {
        let mut addrs = addr
            .to_socket_addrs()
            .map_err(|e| format!("cannot resolve fixture endpoint '{addr}': {e}"))?;
        let target = addrs
            .next()
            .ok_or_else(|| format!("fixture endpoint '{addr}' resolved to nothing"))?;
        let stream = TcpStream::connect_timeout(&target, connect_timeout).map_err(|e| {
            format!("cannot connect fixture endpoint '{addr}': {e} (is the device server up?)")
        })?;
        // Small text frames: latency beats throughput here — a nagled byte
        // would wait for its companion instead of going out now.
        let _ = stream.set_nodelay(true);
        stream
            .set_read_timeout(Some(read_timeout))
            .map_err(|e| format!("cannot set read timeout on '{addr}': {e}"))?;
        Ok(Self { stream })
    }
}

impl UartPort for TcpLink {
    fn write_bytes(&mut self, bytes: &[u8]) -> Result<()> {
        self.stream
            .write_all(bytes)
            .map_err(|e| format!("tcp write failed: {e}"))?;
        Ok(())
    }

    fn read_bytes(&mut self, max: usize) -> Result<Vec<u8>> {
        let mut buf = vec![0u8; max];
        match self.stream.read(&mut buf) {
            Ok(0) => Err("fixture endpoint closed the connection".into()),
            Ok(n) => {
                buf.truncate(n);
                Ok(buf)
            }
            // A quiet socket is not an error: the exchange loop keeps polling
            // until its own deadline. Anything else is.
            Err(ref e)
                if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut =>
            {
                Ok(Vec::new())
            }
            Err(e) => Err(format!("tcp read failed: {e}").into()),
        }
    }

    /// Drain whatever the OS already buffered for this connection.
    ///
    /// TCP has no `DiscardInBuffer`: bytes that have arrived can only be
    /// removed by reading them, so purge = read-and-drop until the socket
    /// goes quiet. Bytes still in flight on the wire cannot be recalled —
    /// the same class of race the serial purge has — and the exchange
    /// protocol (one command, one reply, completion marker) is what makes it
    /// safe. Each transport states its own purge semantics; this is TCP's.
    fn purge_input(&mut self) -> Result<()> {
        // Non-blocking drain: flip the socket to non-blocking for the
        // duration, restore after. (std rejects a zero read timeout;
        // set_nonblocking is the portable equivalent.) A drain that waited a
        // full read timeout per empty read would turn purge into a stall.
        self.stream
            .set_nonblocking(true)
            .map_err(|e| format!("tcp purge: cannot set non-blocking read: {e}"))?;
        let result = self.drain();
        self.stream
            .set_nonblocking(false)
            .map_err(|e| format!("tcp purge: cannot restore blocking read: {e}"))?;
        result
    }
}

impl TcpLink {
    /// Read-and-drop until the socket would block (or dies). Caller has the
    /// read timeout set to zero.
    fn drain(&mut self) -> Result<()> {
        let mut buf = [0u8; 4096];
        loop {
            match self.stream.read(&mut buf) {
                Ok(0) => return Err("fixture endpoint closed the connection".into()),
                Ok(_) => continue, // still draining
                Err(ref e) if e.kind() == ErrorKind::WouldBlock => return Ok(()), // quiet
                Err(ref e) if e.kind() == ErrorKind::TimedOut => return Ok(()),
                Err(e) => return Err(format!("tcp purge failed: {e}").into()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::time::Instant;

    /// One-shot fixture stand-in: accepts one connection, reads one
    /// LF-terminated request, answers with the canned CYG frame. Returns the
    /// request bytes it saw, so tests can assert the wire verbatim.
    fn spawn_fixture(reply: Vec<u8>) -> (String, mpsc::Receiver<Vec<u8>>, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let n = sock.read(&mut buf).unwrap_or(0);
            let seen = buf[..n].to_vec();
            let _ = tx.send(seen);
            let _ = sock.write_all(&reply);
            // Keep the socket alive until the test is done reading.
            let mut sink = [0u8; 16];
            let _ = sock.read(&mut sink);
        });
        (addr, rx, handle)
    }

    fn fast(addr: &str) -> TcpLink {
        TcpLink::connect_with(addr, Duration::from_secs(2), Duration::from_millis(20)).unwrap()
    }

    #[test]
    fn loopback_carries_the_vendor_frame_verbatim() {
        let reply = b"tt_info\r\nboard_detect=0\r\nfixture_done\r\n".to_vec();
        let (addr, rx, handle) = spawn_fixture(reply.clone());
        let mut link = fast(&addr);
        // LF-terminated request — the audit F1 contract — byte-exact through
        // the socket, no newline conversion on either side.
        link.write_bytes(b"tt_info\n").unwrap();
        assert_eq!(rx.recv().unwrap(), b"tt_info\n", "the request arrived verbatim");
        let mut got = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !got.ends_with(b"fixture_done\r\n") && Instant::now() < deadline {
            got.extend_from_slice(&link.read_bytes(4096).unwrap());
            if got.ends_with(b"fixture_done\r\n") {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(got, reply, "the reply arrived verbatim");
        // The server parks on a sink read until the client lets go.
        drop(link);
        handle.join().unwrap();
    }

    #[test]
    fn purge_drains_bytes_the_os_already_buffered() {
        // A stale frame from a timed-out command is already in the OS buffer
        // when purge runs; purge must drop it so the next command starts
        // clean (TCP's purge semantics — see the method docs).
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let handle = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            // Push without waiting for a request: the stale bytes are in
            // flight before any command is sent.
            let _ = sock.write_all(b"stale reply from a timed-out command\r\n_done\r\n");
            let mut sink = [0u8; 16];
            let _ = sock.read(&mut sink);
        });
        let mut link = fast(&addr);
        // Give the server a moment to push, then purge and verify silence.
        std::thread::sleep(Duration::from_millis(100));
        link.purge_input().unwrap();
        let after = link.read_bytes(4096).unwrap();
        assert!(after.is_empty(), "purged bytes must not surface as a reply: {after:?}");
        drop(link);
        handle.join().unwrap();
    }

    #[test]
    fn connect_to_a_dead_endpoint_is_an_error_not_a_hang() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        drop(listener); // nothing listens any more
        let err = TcpLink::connect_with(&addr, Duration::from_secs(1), Duration::from_millis(20))
            .expect_err("a dead endpoint must refuse");
        assert!(err.to_string().contains("cannot connect"), "got: {err}");
    }

    #[test]
    fn peer_close_surfaces_as_an_error() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let handle = std::thread::spawn(move || {
            if let Ok((sock, _)) = listener.accept() {
                drop(sock); // close immediately
            }
        });
        let mut link = fast(&addr);
        std::thread::sleep(Duration::from_millis(100));
        let err = link.read_bytes(64).expect_err("a closed peer is a link error");
        assert!(err.to_string().contains("closed"), "got: {err}");
        handle.join().unwrap();
    }
}