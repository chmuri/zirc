//! Threaded Reader/Writer session loop per server using bounded `sync_channel` queues.

use std::io::{ErrorKind, Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::thread::{self, JoinHandle};

use irc_proto::LineFramer;

use crate::transport::write_raw_line;

/// Commands sent to the session writer thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionCommand {
    /// Queues a raw IRC line (without trailing `\r\n`) to be sent.
    SendLine(String),
    /// Signals both reader and writer threads to exit cleanly.
    Shutdown,
}

/// Events emitted by the session reader thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEvent {
    /// A single raw line received from the server with trailing `\r\n` stripped.
    LineReceived(Vec<u8>),
    /// The reader thread exited either cleanly (`None`) or due to an error (`Some(reason)`).
    Closed(Option<String>),
}

/// Tuning parameters for a [`SessionIo`] thread pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionConfig {
    /// Maximum queued outbound commands before backpressure applies.
    pub outbound_capacity: usize,
    /// Maximum queued inbound events before the reader waits.
    pub inbound_capacity: usize,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            outbound_capacity: 256,
            inbound_capacity: 512,
        }
    }
}

/// Owns the dedicated Reader and Writer threads for one active IRC connection.
#[derive(Debug)]
pub struct SessionIo {
    tx_cmd: SyncSender<SessionCommand>,
    rx_event: Receiver<SessionEvent>,
    stop: Arc<AtomicBool>,
    reader_handle: Option<JoinHandle<()>>,
    writer_handle: Option<JoinHandle<()>>,
}

impl SessionIo {
    /// Spawns a Reader and Writer thread pair over independent `reader` and `writer` halves.
    pub fn spawn<R, W>(mut reader: R, mut writer: W, config: SessionConfig) -> Self
    where
        R: Read + Send + 'static,
        W: Write + Send + 'static,
    {
        let (tx_cmd, rx_cmd) =
            mpsc::sync_channel::<SessionCommand>(config.outbound_capacity.max(1));
        let (tx_event, rx_event) =
            mpsc::sync_channel::<SessionEvent>(config.inbound_capacity.max(1));
        let stop = Arc::new(AtomicBool::new(false));

        let stop_reader = Arc::clone(&stop);
        let reader_handle = thread::spawn(move || {
            let mut framer = LineFramer::default();
            let mut chunk = [0u8; 4096];
            let close_reason = loop {
                if stop_reader.load(Ordering::Acquire) {
                    break None;
                }
                match reader.read(&mut chunk) {
                    Ok(0) => break None,
                    Ok(read_len) => {
                        let mut send_failed = false;
                        for frame in framer.push(&chunk[..read_len]) {
                            if tx_event.send(SessionEvent::LineReceived(frame)).is_err() {
                                send_failed = true;
                                break;
                            }
                        }
                        if send_failed {
                            break None;
                        }
                    }
                    Err(err)
                        if err.kind() == ErrorKind::TimedOut
                            || err.kind() == ErrorKind::WouldBlock
                            || err.kind() == ErrorKind::Interrupted =>
                    {
                        continue;
                    }
                    Err(err) => break Some(err.to_string()),
                }
            };
            let _ = tx_event.send(SessionEvent::Closed(close_reason));
        });

        let stop_writer = Arc::clone(&stop);
        let writer_handle = thread::spawn(move || {
            while let Ok(cmd) = rx_cmd.recv() {
                match cmd {
                    SessionCommand::SendLine(line) => {
                        if stop_writer.load(Ordering::Acquire) {
                            break;
                        }
                        if write_raw_line(&mut writer, &line).is_err() {
                            stop_writer.store(true, Ordering::Release);
                            break;
                        }
                    }
                    SessionCommand::Shutdown => {
                        stop_writer.store(true, Ordering::Release);
                        break;
                    }
                }
            }
        });

        Self {
            tx_cmd,
            rx_event,
            stop,
            reader_handle: Some(reader_handle),
            writer_handle: Some(writer_handle),
        }
    }

    /// Attempts to enqueue an outbound command without blocking the caller.
    pub fn try_send(&self, cmd: SessionCommand) -> Result<(), TrySendError<SessionCommand>> {
        self.tx_cmd.try_send(cmd)
    }

    /// Returns a reference to the bounded inbound event receiver.
    pub fn events(&self) -> &Receiver<SessionEvent> {
        &self.rx_event
    }

    /// Signals both threads to stop and joins them cleanly.
    pub fn shutdown(mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = self.tx_cmd.try_send(SessionCommand::Shutdown);
        if let Some(handle) = self.writer_handle.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.reader_handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for SessionIo {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = self.tx_cmd.try_send(SessionCommand::Shutdown);
        if let Some(handle) = self.writer_handle.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.reader_handle.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::{Shutdown, TcpListener, TcpStream};
    use std::time::Duration;

    #[test]
    fn session_io_sends_receives_and_shuts_down_cleanly() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind should succeed");
        let addr = listener.local_addr().expect("local addr should exist");

        let server_thread = thread::spawn(move || {
            let (mut conn, _) = listener.accept().expect("accept should succeed");
            conn.set_read_timeout(Some(Duration::from_secs(2)))
                .expect("timeout should set");
            let mut reader = BufReader::new(conn.try_clone().expect("clone should succeed"));
            let mut received = String::new();
            reader
                .read_line(&mut received)
                .expect("read should succeed");
            assert_eq!(received, "PING :hello\r\n");
            conn.write_all(b"PONG :hello\r\n")
                .expect("write should succeed");
            let _ = conn.shutdown(Shutdown::Both);
        });

        let client = TcpStream::connect(addr).expect("connect should succeed");
        client
            .set_read_timeout(Some(Duration::from_millis(200)))
            .expect("timeout should set");
        let reader = client.try_clone().expect("clone should succeed");
        let session = SessionIo::spawn(reader, client, SessionConfig::default());

        session
            .try_send(SessionCommand::SendLine("PING :hello".to_owned()))
            .expect("send should succeed");

        let event = session
            .events()
            .recv_timeout(Duration::from_secs(2))
            .expect("event should arrive");
        assert_eq!(event, SessionEvent::LineReceived(b"PONG :hello".to_vec()));

        session.shutdown();
        server_thread.join().expect("server thread should finish");
    }

    #[test]
    fn session_io_survives_non_utf8_bytes_and_oversized_lines() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind should succeed");
        let addr = listener.local_addr().expect("local addr should exist");

        let server_thread = thread::spawn(move || {
            let (mut conn, _) = listener.accept().expect("accept should succeed");
            conn.write_all(b"PRIVMSG #archlinux :caf\xe9 \xff\r\n")
                .expect("write non-utf8 line");
            let mut oversized = vec![b'A'; irc_proto::MAX_LINE_LEN + 64];
            oversized.extend_from_slice(b"\r\n");
            conn.write_all(&oversized).expect("write oversized line");
            conn.write_all(b"PONG :ok\r\n").expect("write final line");
            let _ = conn.shutdown(Shutdown::Both);
        });

        let client = TcpStream::connect(addr).expect("connect should succeed");
        client
            .set_read_timeout(Some(Duration::from_millis(200)))
            .expect("timeout should set");
        let reader = client.try_clone().expect("clone should succeed");
        let session = SessionIo::spawn(reader, client, SessionConfig::default());

        let first = session
            .events()
            .recv_timeout(Duration::from_secs(2))
            .expect("first event should arrive");
        assert_eq!(
            first,
            SessionEvent::LineReceived(b"PRIVMSG #archlinux :caf\xe9 \xff".to_vec())
        );

        let second = session
            .events()
            .recv_timeout(Duration::from_secs(2))
            .expect("second event should arrive");
        assert_eq!(second, SessionEvent::LineReceived(b"PONG :ok".to_vec()));

        session.shutdown();
        server_thread.join().expect("server thread should finish");
    }
}
