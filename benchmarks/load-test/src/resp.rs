//! A Redis client just big enough for `bench --cold`'s wipe: connect to a
//! `redis://` URL, list every key with `SCAN` and delete some with `DEL`.
//!
//! It speaks RESP2 over a plain TCP socket with the standard library alone,
//! so a cold run needs neither `redis-cli` on the machine nor another crate
//! in this one. `rediss://` (TLS) and Unix sockets are refused with a clear
//! error: a benchmark site's Redis is a local, plain one.

use std::io::{self, BufRead, BufReader, Write};
use std::net::TcpStream;
use std::time::Duration;

/// One reply, as RESP2 encodes it.
#[derive(Debug, PartialEq, Eq)]
pub enum Reply {
    /// `+OK`
    Simple(String),
    /// `-ERR ...`
    Error(String),
    /// `:1`
    Int(i64),
    /// `$3\r\nfoo`, or `$-1` (none)
    Bulk(Option<Vec<u8>>),
    /// `*2\r\n...`, or `*-1` (none)
    Array(Option<Vec<Reply>>),
}

/// Where a `redis://` URL points: `host:port`, the password (with its user,
/// if one is named) and the database number.
#[derive(Debug, PartialEq, Eq)]
pub struct Target {
    /// `host:port`, the port defaulting to 6379.
    pub addr: String,
    /// The user `AUTH` names, if the URL has one.
    pub user: Option<String>,
    /// The password `AUTH` sends, if the URL has one.
    pub password: Option<String>,
    /// The database `SELECT`ed, 0 by default.
    pub db: u32,
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

/// `url` fit to print: a password in it is replaced by `***`, so an error
/// message never discloses it.
#[must_use]
pub fn redact(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    let authority_end = rest.find(['/', '?']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(authority_end);
    match authority.rsplit_once('@') {
        Some((userinfo, host)) => {
            let user = userinfo.split_once(':').map_or(userinfo, |(user, _)| user);
            let secret = if userinfo.contains(':') { ":***" } else { "" };
            format!("{scheme}://{user}{secret}@{host}{tail}")
        }
        None => url.to_string(),
    }
}

/// `%XX` escapes decoded, as a URL's user and password may carry them.
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(hex) = s.get(i + 1..i + 3)
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parse `redis://[user[:password]@]host[:port][/db][?query]`. The host may
/// be a bracketed IPv6 address; the query (client options such as
/// `protocol=resp3`) is ignored.
///
/// # Errors
///
/// Any other scheme (`rediss://`, `unix://`), or a database that is not a
/// number.
pub fn parse_url(url: &str) -> io::Result<Target> {
    let rest = url.strip_prefix("redis://").ok_or_else(|| {
        invalid(format!(
            "{:?}: only plain redis:// URLs are supported (no TLS, no Unix socket)",
            redact(url)
        ))
    })?;
    let rest = rest.split_once('?').map_or(rest, |(before, _)| before);
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((userinfo, hostport)) => (Some(userinfo), hostport),
        None => (None, authority),
    };
    let (user, password) = match userinfo {
        None => (None, None),
        Some(info) => match info.split_once(':') {
            Some((user, password)) => (
                (!user.is_empty()).then(|| percent_decode(user)),
                Some(percent_decode(password)),
            ),
            // A user with no password: nothing to AUTH with.
            None => (Some(percent_decode(info)), None),
        },
    };
    let hostport = if hostport.is_empty() {
        "127.0.0.1"
    } else {
        hostport
    };
    // The port is whatever follows the last `:` after the host, which for
    // a bracketed IPv6 address means after its closing `]`.
    let host_end = hostport.rfind(']').map_or(0, |i| i + 1);
    let addr = match hostport[host_end..].rsplit_once(':') {
        Some((_, port)) if !port.is_empty() => hostport.to_string(),
        _ => format!("{}:6379", hostport.trim_end_matches(':')),
    };
    let db = path.trim_matches('/');
    let db = if db.is_empty() {
        0
    } else {
        db.parse().map_err(|_| {
            invalid(format!(
                "{:?}: the database {db:?} is not a number",
                redact(url)
            ))
        })?
    };
    Ok(Target {
        addr,
        user,
        password,
        db,
    })
}

/// Read one reply off `r`.
///
/// # Errors
///
/// The connection failed, or the bytes are not RESP2.
pub fn read_reply<R: BufRead>(r: &mut R) -> io::Result<Reply> {
    let mut line = String::new();
    if r.read_line(&mut line)? == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "Redis closed the connection",
        ));
    }
    let line = line.trim_end_matches(['\r', '\n']);
    let (kind, rest) = line.split_at_checked(1).unwrap_or(("", ""));
    let number = || -> io::Result<i64> {
        rest.parse()
            .map_err(|_| invalid(format!("not a RESP length or integer: {line:?}")))
    };
    match kind {
        "+" => Ok(Reply::Simple(rest.to_string())),
        "-" => Ok(Reply::Error(rest.to_string())),
        ":" => Ok(Reply::Int(number()?)),
        "$" => {
            let Ok(len) = usize::try_from(number()?) else {
                return Ok(Reply::Bulk(None));
            };
            let mut data = vec![0; len + 2];
            r.read_exact(&mut data)?;
            data.truncate(len);
            Ok(Reply::Bulk(Some(data)))
        }
        "*" => {
            let Ok(len) = usize::try_from(number()?) else {
                return Ok(Reply::Array(None));
            };
            let mut items = Vec::with_capacity(len);
            for _ in 0..len {
                items.push(read_reply(r)?);
            }
            Ok(Reply::Array(Some(items)))
        }
        _ => Err(invalid(format!("not a RESP reply: {line:?}"))),
    }
}

/// One connection to a Redis server.
pub struct Conn {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
}

impl Conn {
    /// Connect to `url`, `AUTH` and `SELECT` as it says.
    ///
    /// # Errors
    ///
    /// The URL is not a plain `redis://` one, the server cannot be reached,
    /// or it refuses the password or the database.
    pub fn connect(url: &str) -> io::Result<Self> {
        let target = parse_url(url)?;
        let writer = TcpStream::connect(&target.addr)?;
        writer.set_read_timeout(Some(Duration::from_secs(30)))?;
        let reader = BufReader::new(writer.try_clone()?);
        let mut conn = Self { reader, writer };
        // A user without a password is not authenticated: Redis's AUTH
        // takes a password, with or without a user.
        if let Some(password) = &target.password {
            match &target.user {
                Some(user) => conn.command(&["AUTH", user, password])?,
                None => conn.command(&["AUTH", password])?,
            };
        }
        if target.db != 0 {
            conn.command(&["SELECT", &target.db.to_string()])?;
        }
        Ok(conn)
    }

    /// Send one command and read its reply.
    ///
    /// # Errors
    ///
    /// The connection failed, or Redis answered with an error.
    pub fn command<S: AsRef<str>>(&mut self, args: &[S]) -> io::Result<Reply> {
        let mut out = format!("*{}\r\n", args.len()).into_bytes();
        for arg in args {
            let arg = arg.as_ref();
            out.extend_from_slice(format!("${}\r\n", arg.len()).as_bytes());
            out.extend_from_slice(arg.as_bytes());
            out.extend_from_slice(b"\r\n");
        }
        self.writer.write_all(&out)?;
        match read_reply(&mut self.reader)? {
            Reply::Error(e) => Err(io::Error::other(format!("Redis: {e}"))),
            reply => Ok(reply),
        }
    }

    /// Every key in the selected database, by `SCAN` (never `KEYS`, which
    /// blocks the server while it walks them all).
    ///
    /// # Errors
    ///
    /// The connection failed, or a reply was not the shape `SCAN` answers.
    pub fn keys(&mut self) -> io::Result<Vec<String>> {
        let mut keys = Vec::new();
        let mut cursor = "0".to_string();
        loop {
            let reply = self.command(&["SCAN", &cursor, "COUNT", "1000"])?;
            let Reply::Array(Some(mut parts)) = reply else {
                return Err(invalid(format!("unexpected SCAN reply: {reply:?}")));
            };
            let (Some(Reply::Array(Some(batch))), Some(Reply::Bulk(Some(next)))) =
                (parts.pop(), parts.pop())
            else {
                return Err(invalid("unexpected SCAN reply shape".to_string()));
            };
            for key in batch {
                if let Reply::Bulk(Some(key)) = key {
                    keys.push(String::from_utf8_lossy(&key).into_owned());
                }
            }
            cursor = String::from_utf8_lossy(&next).into_owned();
            if cursor == "0" {
                return Ok(keys);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_urls_a_benchmark_site_uses() {
        assert_eq!(
            parse_url("redis://127.0.0.1:56606").ok(),
            Some(Target {
                addr: "127.0.0.1:56606".to_string(),
                user: None,
                password: None,
                db: 0
            })
        );
        assert_eq!(
            parse_url("redis://localhost").ok().map(|t| t.addr),
            Some("localhost:6379".to_string())
        );
        assert_eq!(
            parse_url("redis://:secret@redis:6380/2").ok(),
            Some(Target {
                addr: "redis:6380".to_string(),
                user: None,
                password: Some("secret".to_string()),
                db: 2
            })
        );
        assert_eq!(
            parse_url("redis://bench:secret@redis/")
                .ok()
                .map(|t| t.user),
            Some(Some("bench".to_string()))
        );
        assert_eq!(
            parse_url("redis://bench@redis")
                .ok()
                .map(|t| (t.user, t.password)),
            Some((Some("bench".to_string()), None))
        );
        assert_eq!(
            parse_url("redis://:p%40ss%3Aword@redis")
                .ok()
                .map(|t| t.password),
            Some(Some("p@ss:word".to_string()))
        );
        assert_eq!(
            parse_url("redis://redis:6380/1?protocol=resp3")
                .ok()
                .map(|t| (t.addr, t.db)),
            Some(("redis:6380".to_string(), 1))
        );
        assert_eq!(
            parse_url("redis://[::1]").ok().map(|t| t.addr),
            Some("[::1]:6379".to_string())
        );
        assert_eq!(
            parse_url("redis://[::1]:6380").ok().map(|t| t.addr),
            Some("[::1]:6380".to_string())
        );
        assert!(parse_url("rediss://redis:6380").is_err());
        assert!(parse_url("redis://redis/x").is_err());
    }

    #[test]
    fn a_printed_url_never_shows_its_password() {
        assert_eq!(
            redact("redis://bench:s3cret@redis:6380/2"),
            "redis://bench:***@redis:6380/2"
        );
        assert_eq!(redact("redis://:s3cret@redis"), "redis://:***@redis");
        assert_eq!(redact("redis://bench@redis"), "redis://bench@redis");
        assert_eq!(redact("redis://redis:6379"), "redis://redis:6379");
        let refused = parse_url("rediss://:s3cret@redis")
            .err()
            .map(|e| e.to_string());
        assert!(refused.as_deref().is_some_and(|e| !e.contains("s3cret")));
        let bad_db = parse_url("redis://:s3cret@redis/x")
            .err()
            .map(|e| e.to_string());
        assert!(bad_db.as_deref().is_some_and(|e| !e.contains("s3cret")));
    }

    #[test]
    fn reads_a_scan_reply() {
        let bytes = b"*2\r\n$2\r\n17\r\n*2\r\n$9\r\ncache:gen\r\n$0\r\n\r\n";
        let reply = read_reply(&mut &bytes[..]).ok();
        assert_eq!(
            reply,
            Some(Reply::Array(Some(vec![
                Reply::Bulk(Some(b"17".to_vec())),
                Reply::Array(Some(vec![
                    Reply::Bulk(Some(b"cache:gen".to_vec())),
                    Reply::Bulk(Some(Vec::new())),
                ])),
            ])))
        );
        assert_eq!(
            read_reply(&mut &b"-ERR no\r\n"[..]).ok(),
            Some(Reply::Error("ERR no".to_string()))
        );
        assert_eq!(read_reply(&mut &b":3\r\n"[..]).ok(), Some(Reply::Int(3)));
        assert_eq!(
            read_reply(&mut &b"$-1\r\n"[..]).ok(),
            Some(Reply::Bulk(None))
        );
    }
}
