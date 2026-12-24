//! Page traffic: what the pages of a run's browser ask for (lina#1206). The browser host points Chromium at the
//! gate's own port as a SOCKS5 proxy, and nothing else in a run speaks SOCKS5, so the protocol marks the traffic and
//! no second route exists. A page reaches public addresses only, none on a network the node itself is on, and none of
//! the run's own services under the address the run was given: the run's right to send to the core is not the page's.
//! What a page may send stays with the gate's ordinary judgement.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;

use lina_core::nodes::outbound::Origin;
use tokio::io::{
    AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, BufReader,
};

use super::{GateState, HEADER_TIMEOUT, Outcome, Unreachable, io, serve_request, serve_tls};

pub(super) const SOCKS5: u8 = 5;
const NO_AUTH: u8 = 0;
const NO_METHOD: u8 = 0xff;
const CONNECT: u8 = 1;
const GRANTED: u8 = 0;
const NOT_ALLOWED: u8 = 2;
const HOST_UNREACHABLE: u8 = 4;
const NOT_SUPPORTED: u8 = 7;
const TLS_HANDSHAKE: u8 = 0x16;

pub(super) async fn handle<S>(mut stream: BufReader<S>, state: Arc<GateState>) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let asked = tokio::time::timeout(HEADER_TIMEOUT, destination(&mut stream)).await??;
    let Some(asked) = asked else {
        reply(&mut stream, NOT_SUPPORTED).await?;
        return stream.shutdown().await;
    };
    let (to, addrs) = match checked(&asked, &state).await {
        Ok(checked) => checked,
        Err((code, reason)) => {
            if state.page_refusals.take(&state, &asked) {
                let run = state.held.run;
                state
                    .audit
                    .record(run, &asked, None, Outcome::Refused, Some(reason));
            }
            reply(&mut stream, code).await?;
            return stream.shutdown().await;
        }
    };
    reply(&mut stream, GRANTED).await?;
    let first = tokio::time::timeout(HEADER_TIMEOUT, stream.fill_buf()).await??;
    let https = match first.first() {
        None => return Ok(()),
        Some(&byte) => byte == TLS_HANDSHAKE,
    };
    let origin = Origin { https, ..to };
    if https {
        serve_tls(stream, origin, Some(addrs), &state).await
    } else {
        serve_request(&mut stream, origin, Some(addrs), &state).await
    }
}

/// The destination and the addresses the connection may use, or the SOCKS5 code and the reason of the refusal.
async fn checked(
    asked: &str,
    state: &GateState,
) -> Result<(Origin, Vec<SocketAddr>), (u8, &'static str)> {
    let to = Origin::asked(false, asked).map_err(|_| (NOT_ALLOWED, "not a host"))?;
    let own = [false, true].into_iter().any(|https| {
        state.sends.own(&Origin {
            https,
            ..to.clone()
        })
    });
    if own {
        return Err((NOT_ALLOWED, "a service of the run"));
    }
    let addrs = match state.resolver.resolve(&to, false).await {
        Ok(addrs) => addrs,
        Err(Unreachable::Unresolved(_)) => {
            return Err((HOST_UNREACHABLE, "the name does not resolve"));
        }
        Err(Unreachable::NotPublic) => return Err((NOT_ALLOWED, "not a public address")),
    };
    let networks = state
        .resolver
        .networks()
        .map_err(|_| (NOT_ALLOWED, "the node's own networks are not known"))?;
    if addrs
        .iter()
        .any(|addr| networks.iter().any(|network| network.holds(addr.ip())))
    {
        return Err((NOT_ALLOWED, "an address on the node's own network"));
    }
    Ok((to, addrs))
}

/// Reads the SOCKS5 greeting and request (RFC 1928): the authority of a CONNECT, or `None` for any other command.
async fn destination<S>(stream: &mut S) -> io::Result<Option<String>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let _version = stream.read_u8().await?;
    let mut methods = vec![0; usize::from(stream.read_u8().await?)];
    stream.read_exact(&mut methods).await?;
    if !methods.contains(&NO_AUTH) {
        stream.write_all(&[SOCKS5, NO_METHOD]).await?;
        return Err(io::Error::other("no SOCKS5 method in common"));
    }
    stream.write_all(&[SOCKS5, NO_AUTH]).await?;
    stream.flush().await?;
    let mut head = [0; 4];
    stream.read_exact(&mut head).await?;
    let host = match head[3] {
        1 => Ipv4Addr::from(stream.read_u32().await?).to_string(),
        3 => {
            let mut name = vec![0; usize::from(stream.read_u8().await?)];
            stream.read_exact(&mut name).await?;
            String::from_utf8(name).map_err(io::Error::other)?
        }
        4 => format!("[{}]", Ipv6Addr::from(stream.read_u128().await?)),
        _ => return Err(io::Error::other("unknown SOCKS5 address type")),
    };
    let port = stream.read_u16().await?;
    Ok((head[1] == CONNECT).then(|| format!("{host}:{port}")))
}

async fn reply(stream: &mut (impl AsyncWrite + Unpin), code: u8) -> io::Result<()> {
    stream
        .write_all(&[SOCKS5, code, 0, 1, 0, 0, 0, 0, 0, 0])
        .await?;
    stream.flush().await
}
