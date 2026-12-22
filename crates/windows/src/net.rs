//! A WinRT `StreamSocket` as a byte stream. Completions arrive through WinRT async operations, awaited on the main
//! loop.
use std::future::{Future, IntoFuture};
use std::io;
use std::net::IpAddr;
use std::pin::Pin;
use std::task::{ready, Context, Poll};
use windows::core::Interface;
use windows::Foundation::IClosable;
use windows::Networking::Sockets::StreamSocket;
use windows::Storage::Streams::{Buffer, DataReader, DataWriter, InputStreamOptions};

const READ_SIZE: u32 = 64 * 1024;

type Pending<T> = Pin<Box<dyn Future<Output = io::Result<T>>>>;

fn io_error(error: windows::core::Error) -> io::Error {
    io::Error::other(error)
}

/// A connected `StreamSocket` as a byte stream. Closing it (on drop) ends any read or write in flight.
pub struct SocketIo {
    socket: StreamSocket,
    reading: Option<Pending<Vec<u8>>>,
    buffered: Vec<u8>,
    ended: bool,
    writing: Option<Pending<()>>,
}

impl SocketIo {
    /// An accepted socket.
    pub fn from_socket(socket: StreamSocket) -> SocketIo {
        SocketIo { socket, reading: None, buffered: Vec::new(), ended: false, writing: None }
    }

    fn start_read(&self) -> Pending<Vec<u8>> {
        let socket = self.socket.clone();
        Box::pin(async move {
            let buffer = Buffer::Create(READ_SIZE).map_err(io_error)?;
            let input = socket.InputStream().map_err(io_error)?;
            let filled = input.ReadAsync(&buffer, READ_SIZE, InputStreamOptions::Partial).map_err(io_error)?.into_future().await.map_err(io_error)?;
            let length = filled.Length().map_err(io_error)? as usize;
            let mut bytes = vec![0u8; length];
            if length > 0 {
                DataReader::FromBuffer(&filled).and_then(|reader| reader.ReadBytes(&mut bytes)).map_err(io_error)?;
            }
            Ok(bytes)
        })
    }

    fn poll_written(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if let Some(writing) = self.writing.as_mut() {
            let result = ready!(writing.as_mut().poll(cx));
            self.writing = None;
            result?;
        }
        Poll::Ready(Ok(()))
    }
}

impl hyper::rt::Read for SocketIo {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, mut buf: hyper::rt::ReadBufCursor<'_>) -> Poll<io::Result<()>> {
        loop {
            if !self.buffered.is_empty() {
                let count = self.buffered.len().min(buf.remaining());
                buf.put_slice(&self.buffered[..count]);
                self.buffered.drain(..count);
                return Poll::Ready(Ok(()));
            }
            if self.ended {
                return Poll::Ready(Ok(()));
            }
            if self.reading.is_none() {
                self.reading = Some(self.start_read());
            }
            let bytes = ready!(self.reading.as_mut().unwrap().as_mut().poll(cx));
            self.reading = None;
            let bytes = bytes?;
            if bytes.is_empty() {
                self.ended = true;
            }
            self.buffered = bytes;
        }
    }
}

impl hyper::rt::Write for SocketIo {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        ready!(self.poll_written(cx))?;
        // The write starts here, not when the future is next polled: a caller that goes on to read (a TLS
        // handshake) without flushing must still have its bytes sent.
        let writer = DataWriter::new().map_err(io_error)?;
        writer.WriteBytes(buf).map_err(io_error)?;
        let buffer = writer.DetachBuffer().map_err(io_error)?;
        let operation = self.socket.OutputStream().map_err(io_error)?.WriteAsync(&buffer).map_err(io_error)?;
        self.writing = Some(Box::pin(async move {
            operation.into_future().await.map_err(io_error)?;
            Ok(())
        }));
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_written(cx)
    }

    /// Waits for the writes; no half-close. `StreamSocket` has no shutdown, and closing its `OutputStream` (even
    /// after `FlushAsync`) only makes later writes fail: a loopback peer saw no end of input within seconds. The
    /// connection ends when the socket is closed.
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_written(cx)
    }
}

impl desktop_mcp_core::io::Peer for SocketIo {
    fn peer_address(&self) -> Option<IpAddr> {
        let name = self.socket.Information().ok()?.RemoteAddress().ok()?.CanonicalName().ok()?.to_string();
        name.split('%').next()?.trim_start_matches('[').trim_end_matches(']').parse().ok()
    }
}

impl Drop for SocketIo {
    fn drop(&mut self) {
        let _ = self.socket.cast::<IClosable>().and_then(|closable| closable.Close());
    }
}

