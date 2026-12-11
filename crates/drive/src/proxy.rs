//! Going somewhere through the proxy the client is set up with: what is said to it is
//! `torrent_core::socks`'s, and here is the socket it is said over.

use std::io;

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpStream, lookup_host},
};
use torrent_core::socks::{self, Proxy, Rest, To, Way};

/// Goes to the proxy and has it take us somewhere: the connection is one to there from
/// then on, and nothing of what the proxy said is left in it. Whoever asks says how
/// long it may take.
pub(crate) async fn through(proxy: &Proxy, to: To<'_>) -> io::Result<TcpStream> {
    // What cannot be asked for is not gone to the proxy with.
    let take_us = socks::take_us(to).map_err(io::Error::other)?;
    let not_there = |error: io::Error| io::Error::new(error.kind(), format!("the proxy cannot be reached: {error}"));
    let mut stream = TcpStream::connect((proxy.host.as_str(), proxy.port)).await.map_err(not_there)?;
    let _ = stream.set_nodelay(true);
    let mut two = [0; 2];
    stream.write_all(&socks::greeting(proxy)).await?;
    stream.read_exact(&mut two).await?;
    if socks::chosen(proxy, two).map_err(io::Error::other)? == Way::Login {
        stream.write_all(&socks::login(proxy)).await?;
        stream.read_exact(&mut two).await?;
        socks::let_in(two).map_err(io::Error::other)?;
    }
    stream.write_all(&take_us).await?;
    let mut head = [0; 4];
    stream.read_exact(&mut head).await?;
    let rest = match socks::taken(head).map_err(io::Error::other)? {
        Rest::Bytes(rest) => rest,
        Rest::Counted => usize::from(stream.read_u8().await?) + 2,
    };
    // Where the proxy went from: read, so that what comes next is not the proxy's.
    let mut from = [0; 257];
    stream.read_exact(&mut from[..rest]).await?;
    Ok(stream)
}

/// Goes through the proxy to a server known by its name: the proxy looks the name up
/// if it is one that does, and nobody here is asked whose it is; else it is looked up
/// here and the proxy asked to go to the address.
pub(crate) async fn through_to(proxy: &Proxy, host: &str, port: u16) -> io::Result<TcpStream> {
    if proxy.names {
        return through(proxy, To::Name(host, port)).await;
    }
    let nobodys = || io::Error::new(io::ErrorKind::NotFound, "its name is nobody's");
    let addr = lookup_host((host, port)).await?.next().ok_or_else(nobodys)?;
    through(proxy, To::Addr(addr)).await
}
