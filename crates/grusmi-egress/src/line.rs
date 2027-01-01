use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;

use crate::network::BoxFuture;

pub struct Line {
    pub reader: Box<dyn AsyncRead + Send + Unpin>,
    pub writer: Box<dyn AsyncWrite + Send + Unpin>,
    pub held: Box<dyn Send>,
}

impl From<TcpStream> for Line {
    fn from(stream: TcpStream) -> Line {
        let _ = stream.set_nodelay(true);
        let (reader, writer) = stream.into_split();
        Line {
            reader: Box::new(reader),
            writer: Box::new(writer),
            held: Box::new(()),
        }
    }
}

pub trait LocalServer: Send + Sync {
    fn open(&self) -> BoxFuture<'_, Option<Line>>;
}
