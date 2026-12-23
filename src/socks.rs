//! The SOCKS5 side of dynamic port forwarding (`ssh -D`, RFC 1928): reads
//! where a program wants to go. Names are passed on as they are, so the
//! server looks them up, not this PC.

use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn bad(what: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, what)
}

/// Does the greeting and reads the request. Returns the host and port to
/// connect to. Refusals are answered before the error is returned.
pub async fn accept<S: AsyncReadExt + AsyncWriteExt + Unpin>(s: &mut S) -> std::io::Result<(String, u16)> {
    let mut head = [0u8; 2];
    s.read_exact(&mut head).await?;
    if head[0] != 5 {
        return Err(bad("not SOCKS5"));
    }
    let mut methods = vec![0u8; head[1] as usize];
    s.read_exact(&mut methods).await?;
    if !methods.contains(&0) {
        s.write_all(&[5, 0xff]).await?; // only "no sign-in" is offered
        return Err(bad("no acceptable method"));
    }
    s.write_all(&[5, 0]).await?;
    let mut req = [0u8; 4];
    s.read_exact(&mut req).await?;
    if req[0] != 5 {
        return Err(bad("not SOCKS5"));
    }
    let host = match req[3] {
        1 => {
            let mut a = [0u8; 4];
            s.read_exact(&mut a).await?;
            std::net::Ipv4Addr::from(a).to_string()
        }
        3 => {
            let mut name = vec![0u8; s.read_u8().await? as usize];
            s.read_exact(&mut name).await?;
            String::from_utf8(name).ok().filter(|n| !n.is_empty()).ok_or_else(|| bad("host name"))?
        }
        4 => {
            let mut a = [0u8; 16];
            s.read_exact(&mut a).await?;
            std::net::Ipv6Addr::from(a).to_string()
        }
        _ => {
            answer(s, 8).await?;
            return Err(bad("address type"));
        }
    };
    let port = s.read_u16().await?;
    if req[1] != 1 {
        answer(s, 7).await?; // only CONNECT
        return Err(bad("command"));
    }
    Ok((host, port))
}

async fn answer<S: AsyncWriteExt + Unpin>(s: &mut S, code: u8) -> std::io::Result<()> {
    s.write_all(&[5, code, 0, 1, 0, 0, 0, 0, 0, 0]).await
}

/// Tells the program whether the server could reach the destination.
pub async fn reply<S: AsyncWriteExt + Unpin>(s: &mut S, ok: bool) -> std::io::Result<()> {
    answer(s, if ok { 0 } else { 5 }).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(request: &[u8]) -> (std::io::Result<(String, u16)>, Vec<u8>) {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        rt.block_on(async {
            let (mut client, mut server) = tokio::io::duplex(4096);
            client.write_all(request).await.unwrap();
            client.shutdown().await.unwrap();
            let r = accept(&mut server).await;
            drop(server);
            let mut said = Vec::new();
            client.read_to_end(&mut said).await.unwrap();
            (r, said)
        })
    }

    #[test]
    fn requests() {
        let (r, said) = run(b"\x05\x01\x00\x05\x01\x00\x03\x0cexample.test\x01\xbb");
        assert_eq!(r.unwrap(), ("example.test".into(), 443));
        assert_eq!(said, [5, 0]);
        let (r, _) = run(b"\x05\x02\x02\x00\x05\x01\x00\x01\x7f\x00\x00\x01\x00\x50");
        assert_eq!(r.unwrap(), ("127.0.0.1".into(), 80));
        let mut v6 = b"\x05\x01\x00\x05\x01\x00\x04".to_vec();
        v6.extend([0; 15]);
        v6.extend([1, 0, 22]);
        assert_eq!(run(&v6).0.unwrap(), ("::1".into(), 22));
    }

    #[test]
    fn refusals() {
        assert!(run(b"\x04\x01\x00\x50\x7f\x00\x00\x01\x00").0.is_err(), "SOCKS4");
        let (r, said) = run(b"\x05\x01\x02");
        assert!(r.is_err());
        assert_eq!(said, [5, 0xff]);
        // BIND and UDP are refused with "command not supported".
        let (r, said) = run(b"\x05\x01\x00\x05\x02\x00\x01\x7f\x00\x00\x01\x00\x50");
        assert!(r.is_err());
        assert_eq!(said[3], 7);
        for cut in [&b""[..], b"\x05", b"\x05\x01\x00\x05\x01", b"\x05\x01\x00\x05\x01\x00\x03\xff\x41", b"\x05\x01\x00\x05\x01\x00\x03\x00\x00\x50"] {
            assert!(run(cut).0.is_err(), "{cut:?}");
        }
    }
}
