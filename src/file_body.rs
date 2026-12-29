//! A file that is sent over the network while it is read, so that a large backup never has to fit
//! into memory.

use axum::body::{Bytes, HttpBody};
use http_body::{Frame, SizeHint};
use std::io::{Error, Read, Result};
use std::path::Path;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::sync::mpsc::{channel, Receiver};

const PIECE: u64 = 256 * 1024;

pub struct FileBody {
    pieces: Receiver<Result<Bytes>>,
    left: u64,
}

impl FileBody {
    /// Reads as fast as it is sent, and stops when nobody wants the rest.
    pub fn open(path: &Path) -> Result<Self> {
        let mut file = std::fs::File::open(path)?;
        let size = file.metadata()?.len();
        let (to, pieces) = channel(2);
        tokio::task::spawn_blocking(move || {
            let mut left = size;
            while left > 0 {
                let mut piece = vec![0; left.min(PIECE) as usize];
                left -= piece.len() as u64;
                let read = file.read_exact(&mut piece).map(|()| piece.into());
                if read.is_err() {
                    left = 0;
                }
                if to.blocking_send(read).is_err() {
                    break;
                }
            }
        });
        Ok(Self { pieces, left: size })
    }
}

impl HttpBody for FileBody {
    type Data = Bytes;
    type Error = Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>>>> {
        let piece = std::task::ready!(self.pieces.poll_recv(cx));
        if let Some(Ok(p)) = &piece {
            self.left -= p.len() as u64;
        }
        Poll::Ready(piece.map(|p| p.map(Frame::data)))
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.left)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sends_all_of_it() {
        let path = std::env::temp_dir().join(format!("layra-file-body-{}", std::process::id()));
        for size in [0, 1, PIECE as usize, 3 * PIECE as usize + 7] {
            let data: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
            std::fs::write(&path, &data).unwrap();
            let body = axum::body::Body::new(FileBody::open(&path).unwrap());
            assert_eq!(body.size_hint().exact(), Some(size as u64), "becomes the content length");
            assert!(axum::body::to_bytes(body, usize::MAX).await.unwrap() == data);
        }
        // cut off while it is sent: the other side has to notice
        let mut body = FileBody::open(&path).unwrap();
        std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_len(PIECE).unwrap();
        let mut failed = false;
        while let Some(piece) = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await {
            failed = piece.is_err();
        }
        assert!(failed);
        let _ = std::fs::remove_file(&path);
        assert!(FileBody::open(&path).is_err());
    }
}
