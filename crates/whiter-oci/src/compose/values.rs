//! Notations for single values in Compose files.

use std::net::Ipv4Addr;
use std::time::Duration;

use whiter_core::CoreResult;

use super::{Port, Protocol, invalid};

/// Privileged ports belong to the host, for example to its reverse proxy.
/// Those below belong to well-known services. A stack can offer one of them if the host allows it.
pub(crate) const FIRST_FREE_PORT: u16 = 1024;

/// `1h30m`, `10s`, `500ms`, ...
pub(super) fn duration(text: &str) -> CoreResult<Duration> {
    let malformed = || invalid(format!("'{text}' is not a duration such as 1m30s"));
    let mut total = Duration::ZERO;
    let mut rest = text.trim();
    if rest.is_empty() {
        return malformed();
    }
    while !rest.is_empty() {
        let digits = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(0);
        let (number, after) = rest.split_at(digits);
        let letters = after
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(after.len());
        let (unit, after) = after.split_at(letters);
        let Ok(number) = number.parse::<u32>() else {
            return malformed();
        };
        total += match unit {
            "h" => Duration::from_secs(u64::from(number) * 3600),
            "m" => Duration::from_secs(u64::from(number) * 60),
            "s" => Duration::from_secs(number.into()),
            "ms" => Duration::from_millis(number.into()),
            "us" => Duration::from_micros(number.into()),
            _ => return malformed(),
        };
        rest = after;
    }
    Ok(total)
}

/// `512m`, `1gb`, `4096`, ...
pub(super) fn bytes(text: &str) -> CoreResult<u64> {
    let text = text.trim();
    let digits = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(digits);
    let shift = match unit.to_ascii_lowercase().as_str() {
        "" | "b" => 0,
        "k" | "kb" => 10,
        "m" | "mb" => 20,
        "g" | "gb" => 30,
        _ => return invalid(format!("'{text}' is not a size such as 512m")),
    };
    match number
        .parse::<u64>()
        .map(|number| number.checked_mul(1 << shift))
    {
        Ok(Some(bytes)) => Ok(bytes),
        _ => invalid(format!("'{text}' is not a size such as 512m")),
    }
}

/// `[address:]host:container[/protocol]`
pub(super) fn port(text: &str) -> CoreResult<Port> {
    let (ports, protocol) = match text.split_once('/') {
        Some((ports, protocol)) => (ports, Some(protocol)),
        None => (text, None),
    };
    let parts: Vec<&str> = ports.split(':').collect();
    let (address, host, container) = match parts.as_slice() {
        [host, container] => (None, *host, *container),
        [address, host, container] => (Some(*address), *host, *container),
        [_] => {
            return invalid(format!(
                "port '{text}' needs a fixed port on the host, such as 8080:{text}"
            ));
        }
        _ => return invalid(format!("port '{text}' is not understood")),
    };
    new_port(address, host, container, protocol)
}

pub(super) fn new_port(
    address: Option<&str>,
    host: &str,
    container: &str,
    protocol: Option<&str>,
) -> CoreResult<Port> {
    if host.contains('-') || container.contains('-') {
        return invalid("port ranges are not supported, list the ports one by one");
    }
    let number = |text: &str| match text.parse::<u16>() {
        Ok(port) if port > 0 => Ok(port),
        _ => invalid(format!("'{text}' is not a port")),
    };
    let host = number(host)?;
    let host_ip = match address {
        Some(address) => match address.parse::<Ipv4Addr>() {
            Ok(address) => Some(address).filter(|address| !address.is_unspecified()),
            Err(_) => return invalid(format!("'{address}' is not an IPv4 address")),
        },
        None => None,
    };
    // Services of the host itself often use the same port on its other addresses.
    if host < FIRST_FREE_PORT && host_ip.is_none() {
        return invalid(format!(
            "port {host} needs the address of the host, such as 192.168.1.10:{host}:{container}, \
             or use {FIRST_FREE_PORT} or more"
        ));
    }
    let protocol = match protocol {
        None | Some("tcp") => Protocol::Tcp,
        Some("udp") => Protocol::Udp,
        Some(other) => return invalid(format!("protocol '{other}' cannot be published")),
    };
    Ok(Port {
        host_ip,
        host,
        container: number(container)?,
        protocol,
    })
}

/// Splits a command like a shell does, but without expanding anything.
pub(super) fn words(text: &str) -> CoreResult<Vec<String>> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(open), c) if c == open => quote = None,
            (None, '\'' | '"') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (None | Some('"'), '\\') => {
                let Some(next) = chars.next() else {
                    return invalid(format!("'{text}' ends with a backslash"));
                };
                let word = word.get_or_insert_default();
                if quote.is_some() && !matches!(next, '"' | '\\' | '$' | '`') {
                    word.push(c);
                }
                word.push(next);
            }
            (None, c) if c.is_ascii_whitespace() => words.extend(word.take()),
            (_, c) => word.get_or_insert_default().push(c),
        }
    }
    if quote.is_some() {
        return invalid(format!("'{text}' has an open quote"));
    }
    words.extend(word);
    Ok(words)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_are_understood() -> CoreResult<()> {
        assert_eq!(duration("1h1m30s")?, Duration::from_secs(3690));
        assert_eq!(duration("500ms")?, Duration::from_millis(500));
        for bad in ["", "5", "s", "5x", "-1s", "1.5s", "1s 2"] {
            assert!(duration(bad).is_err(), "{bad}");
        }
        assert_eq!(bytes("4096")?, 4096);
        assert_eq!(bytes("2GB")?, 2 << 30);
        assert_eq!(bytes("64k")?, 65536);
        for bad in ["", "m", "1.5g", "-1", "1t", "99999999999g"] {
            assert!(bytes(bad).is_err(), "{bad}");
        }
        Ok(())
    }

    #[test]
    fn ports_are_fixed() -> CoreResult<()> {
        assert_eq!(port("8080:80")?.to_string(), "8080:80/tcp");
        assert_eq!(
            port("127.0.0.1:5353:53/udp")?.to_string(),
            "127.0.0.1:5353:53/udp"
        );
        assert_eq!(
            port("192.168.1.10:53:53/udp")?.to_string(),
            "192.168.1.10:53:53/udp"
        );
        assert_eq!(port("0.0.0.0:8080:80")?, port("8080:80")?);
        for bad in [
            "80",
            "80:80",
            "0.0.0.0:53:53",
            "8080:0",
            "8080:80/sctp",
            "x:80",
            "8080-8090:80",
            "[::1]:8080:80",
            "a:8080:80",
            "70000:80",
            ":80",
        ] {
            assert!(port(bad).is_err(), "{bad}");
        }
        assert!(port("8080:80")?.conflicts_with(&port("127.0.0.1:8080:90")?));
        assert!(!port("8080:80")?.conflicts_with(&port("8080:80/udp")?));
        assert!(!port("127.0.0.1:8080:80")?.conflicts_with(&port("127.0.0.2:8080:80")?));
        Ok(())
    }

    #[test]
    fn commands_are_split_like_in_a_shell() -> CoreResult<()> {
        assert_eq!(
            words(r#"sh -c "echo \"a b\" \x" 'it''s' '' a\ b"#)?,
            ["sh", "-c", r#"echo "a b" \x"#, "its", "", "a b"]
        );
        assert!(words("  ")?.is_empty());
        assert!(words("'x").is_err());
        assert!(words("x\\").is_err());
        Ok(())
    }
}
