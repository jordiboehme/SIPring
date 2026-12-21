//! Who sends a request: address, login and the URL they use.

use std::net::{IpAddr, SocketAddr};

use axum::http::{HeaderMap, header};
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use subtle::ConstantTimeEq;

use crate::models::RingConfig;
use crate::{App, Settings};

#[derive(Clone)]
pub struct Caller {
    pub ip: String,
    /// Login name, only if a login is configured.
    pub user: Option<String>,
    /// Scheme and host of the request, for example `http://192.168.1.10:8080`.
    pub origin: String,
}

impl Caller {
    pub fn new(settings: &Settings, peer: SocketAddr, headers: &HeaderMap) -> Self {
        let peer = peer.ip().to_canonical();
        let get = |name| headers.get(name).and_then(|value| value.to_str().ok());
        let trusted = &settings.forwarded_allow_ips;
        let (mut ip, mut scheme) = (peer.to_string(), "http");
        if is_trusted(trusted, &ip) {
            if get("x-forwarded-proto").is_some_and(|p| p.trim().eq_ignore_ascii_case("https")) {
                scheme = "https";
            }
            let hosts: Vec<_> = get("x-forwarded-for")
                .into_iter()
                .flat_map(|v| v.split(','))
                .map(str::trim)
                .collect();
            // The last address that is not one of our proxies
            let client = hosts.iter().rev().find(|host| !is_trusted(trusted, host));
            if let Some(client) = client.or(hosts.first()).filter(|client| !client.is_empty()) {
                ip = (*client).to_owned();
            }
        }
        let host =
            get("host").map_or_else(|| format!("localhost:{}", settings.port), str::to_owned);
        Self {
            ip,
            user: login_enabled(settings)
                .and_then(|_| credentials(headers))
                .map(|(user, _)| user),
            origin: format!("{scheme}://{host}"),
        }
    }

    /// The URLs to ring and to cancel.
    pub fn ring_urls(&self, app: &App, config: &RingConfig) -> (String, String) {
        let base = app
            .settings
            .base_url
            .as_ref()
            .unwrap_or(&self.origin)
            .trim_end_matches('/');
        let ring = format!("{base}/ring/{}", config.identifier());
        let cancel = format!("{ring}/cancel");
        (ring, cancel)
    }
}

/// Check an address against a list of addresses and networks.
fn is_trusted(list: &str, address: &str) -> bool {
    list.split(',').map(str::trim).any(|entry| {
        if entry == "*" || entry == address {
            return true;
        }
        let Some((network, bits)) = entry.split_once('/') else {
            return false;
        };
        let (Ok(bits), Ok(network), Ok(address)) = (
            bits.parse::<u32>(),
            network.parse::<IpAddr>(),
            address.parse::<IpAddr>(),
        ) else {
            return false;
        };
        match (network, address) {
            (IpAddr::V4(n), IpAddr::V4(a)) if bits <= 32 => {
                (n.to_bits() ^ a.to_bits())
                    .checked_shr(32 - bits)
                    .unwrap_or(0)
                    == 0
            }
            (IpAddr::V6(n), IpAddr::V6(a)) if bits <= 128 => {
                (n.to_bits() ^ a.to_bits())
                    .checked_shr(128 - bits)
                    .unwrap_or(0)
                    == 0
            }
            _ => false,
        }
    })
}

fn login_enabled(settings: &Settings) -> Option<(&str, &str)> {
    settings
        .username
        .as_deref()
        .zip(settings.password.as_deref())
}

fn credentials(headers: &HeaderMap) -> Option<(String, String)> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, encoded) = value.trim().split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let decoded = String::from_utf8(BASE64_STANDARD.decode(encoded.trim()).ok()?).ok()?;
    let (user, password) = decoded.split_once(':')?;
    Some((user.to_owned(), password.to_owned()))
}

/// True if no login is configured or the request has the right one.
pub fn is_allowed(settings: &Settings, headers: &HeaderMap) -> bool {
    let Some((user, password)) = login_enabled(settings) else {
        return true;
    };
    credentials(headers).is_some_and(|(given_user, given_password)| {
        let user = given_user.as_bytes().ct_eq(user.as_bytes());
        let password = given_password.as_bytes().ct_eq(password.as_bytes());
        (user & password).into()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trusted_proxies() {
        for (list, address, expected) in [
            ("127.0.0.1", "127.0.0.1", true),
            ("127.0.0.1", "10.1.2.3", false),
            ("10.0.0.0/8, 192.168.1.5", "10.1.2.3", true),
            ("10.0.0.0/8, 192.168.1.5", "11.1.2.3", false),
            ("0.0.0.0/0", "11.1.2.3", true),
            ("fd00::/8", "fd12::1", true),
            ("*", "anything", true),
            ("", "", true),
        ] {
            assert_eq!(is_trusted(list, address), expected, "{list} {address}");
        }
    }

    #[test]
    fn client_behind_proxies() {
        let settings = Settings {
            forwarded_allow_ips: "127.0.0.1,10.0.0.0/8".into(),
            ..Settings::default()
        };
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-forwarded-for",
            "6.6.6.6, 192.168.1.20, 10.0.0.2".parse().unwrap(),
        );
        let ip = |peer: [u8; 4]| Caller::new(&settings, (peer, 1).into(), &headers).ip;
        assert_eq!(ip([127, 0, 0, 1]), "192.168.1.20");
        assert_eq!(ip([192, 168, 1, 9]), "192.168.1.9");
    }
}
