//! Going somewhere through the proxy the client is set up with, a SOCKS5 proxy or one
//! of the web: what is said to it is `torrent_core::socks`'s, and here is the socket
//! it is said over.

use std::io;

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use torrent_core::socks::{self, Proxy, Rest, To, Way, connect};

use crate::net::Net;

/// Goes to the proxy and has it take us somewhere: the connection is one to there from
/// then on, and nothing of what the proxy said is left in it. Whoever asks says how
/// long it may take.
pub(crate) async fn through(net: &Net, proxy: &Proxy, to: To<'_>) -> io::Result<TcpStream> {
    went(net, proxy, to).await.map_err(|(_, error)| error)
}

/// As [`through`]; and of what went wrong, whether it was only that the proxy, which
/// was there and let us in, could not get where it was asked to: then another place
/// may be asked of it.
pub(crate) async fn went(net: &Net, proxy: &Proxy, to: To<'_>) -> Result<TcpStream, (bool, io::Error)> {
    let mut there = false;
    talked(net, proxy, to, &mut there).await.map_err(|error| (there, error))
}

async fn talked(net: &Net, proxy: &Proxy, to: To<'_>, there: &mut bool) -> io::Result<TcpStream> {
    // What cannot be asked for is not gone to the proxy with.
    let take_us = match proxy.http {
        true => connect::take_us(proxy, to),
        false => socks::take_us(to),
    };
    let take_us = take_us.map_err(io::Error::other)?;
    let not_there = |error: io::Error| io::Error::new(error.kind(), format!("the proxy cannot be reached: {error}"));
    let mut stream = reached(net, proxy).await.map_err(not_there)?;
    let _ = stream.set_nodelay(true);
    if proxy.http {
        stream.write_all(&take_us).await?;
        // A byte at a time, up to the empty line its answer ends with and no
        // further: what comes after that is from where we were taken, and is not
        // to be read here. It is a few lines, once for each one gone to.
        let mut answer = Vec::with_capacity(128);
        while !connect::whole(&answer) {
            if answer.len() >= connect::LONGEST_ANSWER {
                return Err(io::Error::other(socks::Error::NotHttp));
            }
            answer.push(stream.read_u8().await?);
        }
        return match connect::answered(&answer) {
            Ok(()) => Ok(stream),
            Err(error) => {
                *there = matches!(error, socks::Error::Failed(_));
                Err(io::Error::other(error))
            }
        };
    }
    let mut two = [0; 2];
    stream.write_all(&socks::greeting(proxy)).await?;
    stream.read_exact(&mut two).await?;
    if socks::chosen(proxy, two).map_err(io::Error::other)? == Way::Login {
        stream.write_all(&socks::login(proxy).map_err(io::Error::other)?).await?;
        stream.read_exact(&mut two).await?;
        socks::let_in(two).map_err(io::Error::other)?;
    }
    stream.write_all(&take_us).await?;
    let mut head = [0; 4];
    stream.read_exact(&mut head).await?;
    let rest = match socks::taken(head) {
        Ok(Rest::Bytes(rest)) => rest,
        Ok(Rest::Counted) => usize::from(stream.read_u8().await?) + 2,
        Err(error) => {
            *there = matches!(error, socks::Error::Failed(_));
            return Err(io::Error::other(error));
        }
    };
    // Where the proxy went from: read, so that what comes next is not the proxy's.
    let mut from = [0; 257];
    stream.read_exact(&mut from[..rest]).await?;
    Ok(stream)
}

/// Gets to the proxy, by whichever of the addresses its name is the name of gets there:
/// by the one network everything goes by, where there is one, as everything else is.
async fn reached(net: &Net, proxy: &Proxy) -> io::Result<TcpStream> {
    let mut why = io::Error::new(io::ErrorKind::NotFound, "its name is nobody's");
    for at in net.names((proxy.host.clone(), proxy.port)).await? {
        match net.tcp(at).await {
            Ok(stream) => return Ok(stream),
            Err(error) => why = error,
        }
    }
    Err(why)
}
