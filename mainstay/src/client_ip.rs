//! The caller's address behind a reverse proxy.

use std::net::IpAddr;

use axum::http::HeaderMap;

/// The caller's address. `X-Forwarded-For` counts only when the direct `peer` is one of
/// the `trusted` proxies; otherwise anyone could pick the address that limits and logs
/// see.
///
/// **It can be the proxy's own address**: when a trusted proxy sends no `X-Forwarded-For`, or
/// one that can't be read. A limit by address then counts everybody behind that proxy as one
/// caller, so check that the proxy sets the header.
pub fn resolve(headers: &HeaderMap, peer: Option<IpAddr>, trusted: &[IpAddr]) -> Option<IpAddr> {
    let peer = peer?.to_canonical();
    let is_proxy = |ip: &IpAddr| trusted.iter().any(|t| t.to_canonical() == *ip);
    if !is_proxy(&peer) {
        return Some(peer);
    }
    // Each proxy adds the address it saw at the right, so the first one from there that
    // isn't a proxy is the caller. What is further left, the caller sent itself; so one
    // that can't be read ends the search, or the next would be believed instead.
    for value in headers.get_all("x-forwarded-for").iter().rev() {
        for hop in value.to_str().unwrap_or_default().rsplit(',') {
            match hop.trim().parse::<IpAddr>().map(|ip| ip.to_canonical()) {
                Ok(ip) if is_proxy(&ip) => {}
                Ok(ip) => return Some(ip),
                Err(_) => return Some(peer),
            }
        }
    }
    Some(peer)
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn forwarded(values: &[&'static str]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for v in values {
            headers.append("x-forwarded-for", HeaderValue::from_static(v));
        }
        headers
    }

    #[test]
    fn a_stranger_cant_pick_its_address() {
        let headers = forwarded(&["1.2.3.4"]);
        assert_eq!(
            resolve(&headers, Some(ip("10.0.0.5")), &[]),
            Some(ip("10.0.0.5"))
        );
    }

    #[test]
    fn takes_the_rightmost_hop_that_isnt_a_proxy() {
        let proxy = ip("127.0.0.1");
        let resolve = |headers: &HeaderMap| resolve(headers, Some(proxy), &[proxy]);
        // The caller sent 9.9.9.9 itself; the proxy added the real 203.0.113.7.
        let real = Some(ip("203.0.113.7"));
        assert_eq!(resolve(&forwarded(&["9.9.9.9, 203.0.113.7"])), real);
        assert_eq!(resolve(&forwarded(&["9.9.9.9", "203.0.113.7"])), real);
        assert_eq!(resolve(&forwarded(&["203.0.113.7, 127.0.0.1"])), real);
        assert_eq!(resolve(&HeaderMap::new()), Some(proxy));
    }

    /// What an app listening on `::` sees for an IPv4 proxy.
    #[test]
    fn an_ipv4_address_in_ipv6_form_is_the_same_one() {
        let (plain, mapped) = (ip("127.0.0.1"), ip("::ffff:127.0.0.1"));
        let headers = forwarded(&["::ffff:203.0.113.7, ::ffff:127.0.0.1"]);
        for (peer, trusted) in [(mapped, plain), (plain, mapped)] {
            assert_eq!(
                resolve(&headers, Some(peer), &[trusted]),
                Some(ip("203.0.113.7"))
            );
        }
        assert_eq!(resolve(&HeaderMap::new(), Some(mapped), &[]), Some(plain));
    }

    /// Skipping it would believe the next one, which the caller may have sent.
    #[test]
    fn an_unreadable_hop_ends_the_search() {
        let proxy = ip("127.0.0.1");
        for last in ["203.0.113.7:5555", "unknown"] {
            let mut headers = forwarded(&["9.9.9.9"]);
            headers.append("x-forwarded-for", HeaderValue::from_static(last));
            assert_eq!(resolve(&headers, Some(proxy), &[proxy]), Some(proxy));
        }
    }

    #[test]
    fn no_peer_no_address() {
        assert_eq!(resolve(&forwarded(&["1.2.3.4"]), None, &[]), None);
    }
}
