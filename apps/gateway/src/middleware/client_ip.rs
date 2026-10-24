//! The client address behind every IP-keyed control (audit A-007).
//!
//! # Why the TCP peer, not a header
//!
//! `X-Forwarded-For` and `CF-Connecting-IP` are ordinary request headers, so any caller
//! can send them with any value. The login (20/min) and signup (10/min) throttles used to
//! key on whichever of the two arrived, from anyone. A script that claimed a new address
//! on every attempt was never throttled at all. With no proxy in front, every honest
//! client shared the one `"unknown"` bucket.
//!
//! The one address a caller cannot pick is the TCP peer of its connection (`main.rs`
//! serves with `into_make_service_with_connect_info`). That peer is the client, unless it
//! is a reverse proxy the operator listed in `AEGIS_TRUSTED_PROXIES`. Only then are the
//! forwarding headers read, and only as far back as trusted proxies vouch for them:
//!
//! * **`X-Forwarded-For` is walked from the right.** Each proxy appends the address that
//!   connected to it. The right end was therefore written by our own proxies, and the left
//!   end by whoever sent the request first, which may be the attacker. The first hop that
//!   is not itself a trusted proxy is the client. A hop that is not an address ends the
//!   walk at the last one that was, rather than guessing past it.
//! * **`CF-Connecting-IP` is the last resort.** It is a single claim with nothing to check
//!   it against. It is read only when the peer and every forwarded hop are trusted
//!   proxies, or there are no hops at all. That is the shape of Cloudflare (its ranges
//!   listed) in front of a proxy that rewrote the chain. It never outranks an untrusted
//!   hop: nginx and Traefik pass request headers through untouched, so behind any proxy
//!   that is not Cloudflare itself, the caller is the one who wrote this header.
//!
//! IPv4-mapped IPv6 (`::ffff:192.0.2.1`, which a dual-stack listener reports for an IPv4
//! peer) is read as the IPv4 address it carries, in peers, hops and configured ranges
//! alike. Otherwise one client would get two throttle buckets and an IPv4 range would
//! never match its own peers.
//!
//! Every consumer of a client address takes a [`ClientIp`]. Nothing else in the gateway
//! reads a forwarding header.

use crate::error::{AegisError, Result};
use crate::AppState;
use axum::extract::{ConnectInfo, FromRequestParts};
use axum::http::request::Parts;
use axum::http::HeaderMap;
use ipnet::{IpNet, Ipv4Net};
use std::convert::Infallible;
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};

const X_FORWARDED_FOR: &str = "x-forwarded-for";
const CF_CONNECTING_IP: &str = "cf-connecting-ip";

/// Peers allowed to say who the client is: `AEGIS_TRUSTED_PROXIES`, parsed once at startup.
///
/// Empty trusts nobody. That is right only when nothing sits in front of the gateway;
/// behind a proxy, every client would share the proxy's address.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrustedProxies {
    ranges: Vec<IpNet>,
}

impl TrustedProxies {
    /// Trust nobody: every client is its TCP peer.
    pub fn none() -> TrustedProxies {
        TrustedProxies::default()
    }

    /// Parse a comma-separated list of CIDR ranges. A bare address means that one host,
    /// and an empty value or `none` trusts nobody.
    ///
    /// Strict, because this is a security boundary and a typo here fails silently in the
    /// worst direction: trusting more than was meant. Every refusal names the entry:
    ///
    /// * not an address or range;
    /// * a `/0` range, which trusts every address and so lets any caller choose its own
    ///   throttle bucket again;
    /// * host bits set (`10.1.2.3/8`), which is ambiguous between the host and its whole
    ///   network.
    pub fn parse(raw: &str) -> Result<TrustedProxies> {
        let raw = raw.trim();
        // `none` exists because docker compose's `${VAR:-default}` substitutes the default
        // for an empty value too, so an empty setting cannot switch the self-hosted
        // default off.
        if raw.is_empty() || raw.eq_ignore_ascii_case("none") {
            return Ok(TrustedProxies::none());
        }
        let ranges = raw
            .split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(parse_range)
            .collect::<Result<Vec<_>>>()?;
        Ok(TrustedProxies { ranges })
    }

    /// Whether `ip` is one of the trusted proxies.
    pub fn contains(&self, ip: IpAddr) -> bool {
        let ip = ip.to_canonical();
        self.ranges.iter().any(|range| range.contains(&ip))
    }

    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }
}

/// `none`, or the ranges as configured. Logged at startup so an operator can confirm the
/// setting took effect.
impl fmt::Display for TrustedProxies {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.ranges.is_empty() {
            return f.write_str("none");
        }
        for (i, range) in self.ranges.iter().enumerate() {
            if i > 0 {
                f.write_str(",")?;
            }
            write!(f, "{range}")?;
        }
        Ok(())
    }
}

fn parse_range(entry: &str) -> Result<IpNet> {
    let refuse = |why: String| {
        AegisError::Config(format!(
            "AEGIS_TRUSTED_PROXIES: `{entry}` {why} (expected comma-separated CIDR ranges \
             such as 10.0.0.0/8 or 2001:db8::/32, or `none`)"
        ))
    };
    let range = match entry.parse::<IpNet>() {
        Ok(range) => range,
        Err(_) => entry
            .parse::<IpAddr>()
            .map(IpNet::from)
            .map_err(|_| refuse("is not an IP address or CIDR range".into()))?,
    };
    let range = canonical_range(range);
    if range.prefix_len() == 0 {
        return Err(refuse(
            "trusts every address, which lets any caller choose its own client address \
             (audit A-007); list the proxy's own range"
                .into(),
        ));
    }
    if range.trunc() != range {
        return Err(refuse(format!(
            "has host bits set; write the network `{}`, or `{}/{}` for that one host",
            range.trunc(),
            range.addr(),
            range.max_prefix_len()
        )));
    }
    Ok(range)
}

/// An IPv4-mapped IPv6 range (`::ffff:10.0.0.0/104`) as the IPv4 range it covers. Peers
/// and hops are canonicalised the same way, so the two always meet in one form.
fn canonical_range(range: IpNet) -> IpNet {
    if let IpNet::V6(v6) = range {
        if let Some(v4) = v6.addr().to_ipv4_mapped() {
            if let Some(prefix) = v6.prefix_len().checked_sub(96) {
                if let Ok(v4) = Ipv4Net::new(v4, prefix) {
                    return IpNet::V4(v4);
                }
            }
        }
    }
    range
}

/// The client a request is attributed to, given the TCP peer it arrived from.
///
/// The one function every IP-keyed control goes through; see the module docs for the
/// rules. The result is always either the peer or an address a chain of trusted proxies
/// vouched for. It is never something a caller wrote, unless the caller is itself
/// inside a trusted range, which is why the ranges should be as narrow as the deployment
/// allows.
pub fn resolve(peer: IpAddr, headers: &HeaderMap, trusted: &TrustedProxies) -> IpAddr {
    let peer = peer.to_canonical();
    if !trusted.contains(peer) {
        return peer;
    }

    // `nearest` is always an address a trusted hop vouched for: the peer itself to begin
    // with, then each trusted hop as the walk passes it.
    let mut nearest = peer;
    for hop in forwarded_for(headers).into_iter().rev() {
        let Some(hop) = hop else {
            return nearest;
        };
        if !trusted.contains(hop) {
            return hop;
        }
        nearest = hop;
    }
    // Every hop is one of our own proxies, or there were none.
    cloudflare_connecting_ip(headers).unwrap_or(nearest)
}

/// Every `X-Forwarded-For` hop in order, across all header lines. A proxy may add its own
/// line rather than append to the caller's, and reading only the first line is how the
/// caller's line would win. `None` marks a hop that is not an address.
fn forwarded_for(headers: &HeaderMap) -> Vec<Option<IpAddr>> {
    let mut hops = Vec::new();
    for value in headers.get_all(X_FORWARDED_FOR) {
        // Split on raw bytes before decoding: nginx's `$proxy_add_x_forwarded_for` writes
        // the caller's own value and the address nginx appends as one line, so one
        // non-ASCII byte from the caller must spoil only the caller's segment, not the hop
        // our proxy vouched for.
        for segment in value.as_bytes().split(|b| *b == b',') {
            match std::str::from_utf8(segment) {
                Ok(hop) if hop.trim().is_empty() => {}
                Ok(hop) => hops.push(parse_hop(hop.trim())),
                Err(_) => hops.push(None),
            }
        }
    }
    hops
}

/// `CF-Connecting-IP`, if there is exactly one and it is an address. Cloudflare sends one;
/// a second means somebody else added one, and the two cannot be told apart.
fn cloudflare_connecting_ip(headers: &HeaderMap) -> Option<IpAddr> {
    let mut values = headers.get_all(CF_CONNECTING_IP).iter();
    let value = values.next()?;
    if values.next().is_some() {
        return None;
    }
    parse_hop(value.to_str().ok()?.trim())
}

/// An address as proxies write it: bare, or with a port (`203.0.113.7:4711`,
/// `[2001:db8::7]:4711`).
fn parse_hop(raw: &str) -> Option<IpAddr> {
    raw.parse::<IpAddr>()
        .or_else(|_| raw.parse::<SocketAddr>().map(|address| address.ip()))
        .ok()
        .map(|ip| ip.to_canonical())
}

/// The address a request is attributed to, for every control keyed on one (today the
/// login and signup throttles).
///
/// An extractor, so a handler cannot read a forwarding header itself or forget the
/// trusted-proxy list: it gets the answer [`resolve`] gives and nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientIp(Option<IpAddr>);

impl ClientIp {
    /// An address already known to be the client's.
    pub fn new(ip: IpAddr) -> ClientIp {
        ClientIp(Some(ip.to_canonical()))
    }

    /// No connection information. A router served without
    /// `into_make_service_with_connect_info` sees this, and so does a test that calls a
    /// handler directly. Every such request shares one bucket. That is the safe direction
    /// to fail: nothing a caller sends can move it.
    pub fn unknown() -> ClientIp {
        ClientIp(None)
    }

    /// Resolve from the connection's peer, when known, and the request headers.
    pub fn from_request(
        peer: Option<SocketAddr>,
        headers: &HeaderMap,
        trusted: &TrustedProxies,
    ) -> ClientIp {
        match peer {
            Some(peer) => ClientIp::new(resolve(peer.ip(), headers, trusted)),
            None => ClientIp::unknown(),
        }
    }

    pub fn ip(self) -> Option<IpAddr> {
        self.0
    }

    /// The key throttles count against. A global-unicast IPv6 client is keyed by its /64:
    /// one subscriber is routinely handed a whole /64, so per-address keys would let them
    /// rotate past the login throttle exactly as spoofed headers did (A-007). Unique-local,
    /// link-local and loopback IPv6 stay per address, so devices on an office LAN keep
    /// their own buckets; IPv4 is always per address.
    pub fn rate_limit_key(self) -> String {
        match self.0 {
            Some(IpAddr::V6(v6)) if is_global_unicast_v6(v6) => {
                let s = v6.segments();
                format!("{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
            }
            _ => self.to_string(),
        }
    }
}

/// 2000::/3 — the only IPv6 space handed to subscribers by ISPs.
fn is_global_unicast_v6(ip: std::net::Ipv6Addr) -> bool {
    (ip.segments()[0] & 0xe000) == 0x2000
}

/// The address, or `unknown`. This is also the rate-limit key, so the spelling of the
/// unknown case matches what the throttles have always used for it.
impl fmt::Display for ClientIp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(ip) => write!(f, "{ip}"),
            None => f.write_str("unknown"),
        }
    }
}

impl FromRequestParts<AppState> for ClientIp {
    type Rejection = Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> std::result::Result<Self, Self::Rejection> {
        let peer = ConnectInfo::<SocketAddr>::from_request_parts(parts, state)
            .await
            .ok()
            .map(|ConnectInfo(peer)| peer);
        let trusted = &state.config.trusted_proxies;
        warn_on_likely_misconfiguration(peer, &parts.headers, trusted);
        Ok(ClientIp::from_request(peer, &parts.headers, trusted))
    }
}

/// Say so, once per process, when the deployment looks wired wrong. Both cases put every
/// client into one throttle bucket, and the only visible symptom would otherwise be
/// "login is rate-limited for everybody".
///
/// * No connection info at all: the server was started without
///   `into_make_service_with_connect_info`.
/// * An internal (loopback/private/link-local) peer that sends forwarding headers and is
///   not trusted. That is almost always the deployment's own reverse proxy, left out of
///   `AEGIS_TRUSTED_PROXIES`.
fn warn_on_likely_misconfiguration(
    peer: Option<SocketAddr>,
    headers: &HeaderMap,
    trusted: &TrustedProxies,
) {
    static WARNED_NO_PEER: AtomicBool = AtomicBool::new(false);
    static WARNED_UNTRUSTED_PROXY: AtomicBool = AtomicBool::new(false);

    let Some(peer) = peer else {
        if !WARNED_NO_PEER.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                "request has no connection info, so its client address is unknown and every \
                 client shares one login/signup throttle bucket; serve the router with \
                 into_make_service_with_connect_info"
            );
        }
        return;
    };

    let peer = peer.ip().to_canonical();
    let forwarded = headers.contains_key(X_FORWARDED_FOR) || headers.contains_key(CF_CONNECTING_IP);
    if forwarded
        && is_internal(peer)
        && !trusted.contains(peer)
        && !WARNED_UNTRUSTED_PROXY.swap(true, Ordering::Relaxed)
    {
        tracing::warn!(
            peer = %peer,
            "ignored X-Forwarded-For/CF-Connecting-IP from a peer that is not in \
             AEGIS_TRUSTED_PROXIES; if this peer is your reverse proxy, add its range, or \
             every client behind it shares one login/signup throttle bucket"
        );
    }
}

/// Loopback, private or link-local space: where a reverse proxy on the same host or
/// network connects from. Only decides whether the warning above is worth logging; it
/// never makes anything trusted.
fn is_internal(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            // fc00::/7 unique-local and fe80::/10 link-local, by mask: the std methods
            // for both are newer than this crate's minimum Rust version.
            v6.is_loopback() || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn a_non_ascii_caller_segment_does_not_spoil_the_hop_our_proxy_appended() {
        let proxy: IpAddr = "10.0.0.2".parse().unwrap();
        let trusted = TrustedProxies::parse("10.0.0.0/8").unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(
            X_FORWARDED_FOR,
            HeaderValue::from_bytes(b"\xff\xfe, 203.0.113.9").unwrap(),
        );
        assert_eq!(
            resolve(proxy, &headers, &trusted),
            "203.0.113.9".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn global_ipv6_clients_share_a_throttle_per_64_but_lan_devices_do_not() {
        let a = ClientIp::new("2001:db8:1:2::1".parse().unwrap());
        let b = ClientIp::new("2001:db8:1:2:ffff::9".parse().unwrap());
        assert_eq!(a.rate_limit_key(), b.rate_limit_key());
        assert_eq!(a.rate_limit_key(), "2001:db8:1:2::/64");
        let lan_a = ClientIp::new("fd00::1".parse().unwrap());
        let lan_b = ClientIp::new("fd00::2".parse().unwrap());
        assert_ne!(lan_a.rate_limit_key(), lan_b.rate_limit_key());
        let v4 = ClientIp::new("203.0.113.9".parse().unwrap());
        assert_eq!(v4.rate_limit_key(), "203.0.113.9");
        assert_eq!(ClientIp::unknown().rate_limit_key(), "unknown");
    }

    fn ip(raw: &str) -> IpAddr {
        raw.parse().expect("test address")
    }

    fn trusted(raw: &str) -> TrustedProxies {
        TrustedProxies::parse(raw).expect("test ranges parse")
    }

    /// Headers as a client (or a proxy) would send them, one entry per header line.
    fn headers(lines: &[(&'static str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in lines {
            headers.append(*name, HeaderValue::from_str(value).expect("header value"));
        }
        headers
    }

    // -----------------------------------------------------------------------
    // AEGIS_TRUSTED_PROXIES parsing.
    // -----------------------------------------------------------------------

    #[test]
    fn trusted_proxies_accept_cidr_ranges_and_bare_addresses() {
        let proxies = trusted(" 10.0.0.0/8, 192.168.1.7 ,2001:db8::/32,::1,");
        assert_eq!(
            proxies.to_string(),
            "10.0.0.0/8,192.168.1.7/32,2001:db8::/32,::1/128"
        );
        assert!(proxies.contains(ip("10.200.3.4")));
        assert!(proxies.contains(ip("192.168.1.7")));
        assert!(
            !proxies.contains(ip("192.168.1.8")),
            "a bare address is one host"
        );
        assert!(proxies.contains(ip("2001:db8:ffff::1")));
        assert!(proxies.contains(ip("::1")));
        assert!(!proxies.contains(ip("203.0.113.9")));
    }

    #[test]
    fn an_empty_or_none_setting_trusts_nobody() {
        for raw in ["", "   ", "none", "NONE", " None "] {
            let proxies = trusted(raw);
            assert!(proxies.is_empty(), "{raw:?} must trust nobody");
            assert!(!proxies.contains(ip("127.0.0.1")));
            assert_eq!(proxies.to_string(), "none");
        }
        assert_eq!(TrustedProxies::none(), trusted(""));
    }

    #[test]
    fn an_invalid_trusted_proxy_entry_is_a_startup_config_error() {
        for raw in [
            "proxy.internal",
            "10.0.0.0/33",
            "2001:db8::/129",
            "10.0.0/8",
            "10.0.0.0/",
            "/8",
            "10.0.0.0/8; 172.16.0.0/12",
            "none, 10.0.0.0/8",
            "fe80::1%eth0",
        ] {
            // A config error is what `Config::from_env` returns and `main` exits on.
            let error = TrustedProxies::parse(raw).expect_err(raw);
            let AegisError::Config(message) = &error else {
                panic!("{raw:?} must be a config error, got {error}");
            };
            assert!(
                message.contains("AEGIS_TRUSTED_PROXIES"),
                "{raw:?}: {message}"
            );
        }
    }

    #[test]
    fn a_range_with_host_bits_set_is_refused_and_the_fix_is_named() {
        let error = TrustedProxies::parse("172.18.0.1/16").expect_err("host bits");
        let message = error.to_string();
        assert!(message.contains("172.18.0.0/16"), "{message}");
        assert!(message.contains("172.18.0.1/32"), "{message}");
    }

    #[test]
    fn a_range_that_trusts_every_address_is_refused() {
        for raw in [
            "0.0.0.0/0",
            "::/0",
            "10.0.0.0/8, 0.0.0.0/0",
            "::ffff:0.0.0.0/96",
        ] {
            let error = TrustedProxies::parse(raw).expect_err(raw);
            assert!(
                error.to_string().contains("every address"),
                "{raw}: {error}"
            );
        }
    }

    #[test]
    fn ipv4_mapped_ranges_are_read_as_the_ipv4_range_they_cover() {
        let proxies = trusted("::ffff:10.0.0.0/104, ::ffff:192.168.1.7");
        assert_eq!(proxies.to_string(), "10.0.0.0/8,192.168.1.7/32");
        assert!(proxies.contains(ip("10.1.2.3")));
        assert!(proxies.contains(ip("::ffff:10.1.2.3")));
    }

    #[test]
    fn the_self_hosted_compose_default_is_a_valid_setting() {
        // The office deployment runs with this value unless the operator overrides it. An
        // entry the parser refuses would stop the gateway from starting at all.
        let compose = include_str!("../../../../infra/docker-compose.self-hosted.yml");
        let default = compose
            .lines()
            .find_map(|line| {
                line.trim()
                    .strip_prefix("AEGIS_TRUSTED_PROXIES: ${AEGIS_TRUSTED_PROXIES:-")
            })
            .and_then(|rest| rest.strip_suffix('}'))
            .expect("the compose file gives AEGIS_TRUSTED_PROXIES a default");
        let proxies = trusted(default);
        assert!(proxies.contains(ip("172.18.0.2")), "the aapanel bridge");
        assert!(proxies.contains(ip("127.0.0.1")), "the loopback-bound port");
        assert!(
            !proxies.contains(ip("203.0.113.9")),
            "never a public address"
        );
    }

    // -----------------------------------------------------------------------
    // Resolution.
    // -----------------------------------------------------------------------

    #[test]
    fn spoofed_forwarding_headers_from_an_untrusted_peer_are_ignored() {
        let spoofed = headers(&[
            (X_FORWARDED_FOR, "198.51.100.1, 198.51.100.2"),
            (CF_CONNECTING_IP, "198.51.100.3"),
        ]);
        let peer = ip("203.0.113.50");
        // With nothing trusted (the default) and with a proxy range this peer is not in.
        for proxies in [TrustedProxies::none(), trusted("10.0.0.0/8")] {
            assert_eq!(resolve(peer, &spoofed, &proxies), peer);
        }
    }

    #[test]
    fn a_trusted_proxy_yields_the_rightmost_untrusted_hop_never_the_leftmost() {
        // The caller wrote "198.51.100.66"; the proxy appended who really connected.
        let request = headers(&[(X_FORWARDED_FOR, "198.51.100.66, 203.0.113.9")]);
        assert_eq!(
            resolve(ip("10.0.0.5"), &request, &trusted("10.0.0.0/8")),
            ip("203.0.113.9")
        );
    }

    #[test]
    fn several_trusted_hops_are_walked_past_to_the_client() {
        // Client → edge proxy 10.0.1.1 → internal LB 10.0.2.2 → gateway (peer 10.0.3.3).
        let request = headers(&[(
            X_FORWARDED_FOR,
            "198.51.100.66, 203.0.113.9, 10.0.1.1, 10.0.2.2",
        )]);
        assert_eq!(
            resolve(ip("10.0.3.3"), &request, &trusted("10.0.0.0/8")),
            ip("203.0.113.9")
        );
        // A hop outside the trusted ranges stops the walk, even if it looks internal.
        assert_eq!(
            resolve(
                ip("10.0.3.3"),
                &request,
                &trusted("10.0.2.0/24, 10.0.3.0/24")
            ),
            ip("10.0.1.1")
        );
    }

    #[test]
    fn separate_forwarded_for_lines_are_read_as_one_list_in_order() {
        // A proxy that adds its own line instead of appending: the caller's line comes
        // first, and taking only the first line would hand the caller the answer.
        let request = headers(&[
            (X_FORWARDED_FOR, "198.51.100.66"),
            (X_FORWARDED_FOR, "203.0.113.9"),
        ]);
        assert_eq!(
            resolve(ip("10.0.0.5"), &request, &trusted("10.0.0.0/8")),
            ip("203.0.113.9")
        );
    }

    #[test]
    fn when_every_hop_is_a_trusted_proxy_the_furthest_hop_is_the_client() {
        // An office user on the LAN, inside a trusted private range, through nginx.
        let request = headers(&[(X_FORWARDED_FOR, "192.168.1.50")]);
        let proxies = trusted("172.16.0.0/12, 192.168.0.0/16");
        assert_eq!(
            resolve(ip("172.18.0.2"), &request, &proxies),
            ip("192.168.1.50")
        );
        // No forwarded hops at all: the trusted peer is the only address there is.
        assert_eq!(
            resolve(ip("172.18.0.2"), &HeaderMap::new(), &proxies),
            ip("172.18.0.2")
        );
    }

    #[test]
    fn a_malformed_hop_ends_the_walk_at_the_last_address_that_was_vouched_for() {
        let proxies = trusted("10.0.0.0/8");
        let peer = ip("10.0.0.5");
        // Garbage left of a trusted hop: stop at that hop, do not skip past the garbage.
        let request = headers(&[(X_FORWARDED_FOR, "203.0.113.9, garbage, 10.0.1.1")]);
        assert_eq!(resolve(peer, &request, &proxies), ip("10.0.1.1"));
        // Garbage as the rightmost hop: only the peer is vouched for.
        for value in ["203.0.113.9, unknown", "203.0.113.9, 300.1.2.3", "_hidden"] {
            let request = headers(&[(X_FORWARDED_FOR, value)]);
            assert_eq!(resolve(peer, &request, &proxies), peer, "{value}");
        }
        // A header line that is not even text.
        let mut request = HeaderMap::new();
        request.append(
            X_FORWARDED_FOR,
            HeaderValue::from_bytes(b"203.0.113.9\xff").expect("opaque bytes are allowed"),
        );
        assert_eq!(resolve(peer, &request, &proxies), peer);
        // Empty entries carry no address and are skipped rather than treated as garbage.
        let request = headers(&[(X_FORWARDED_FOR, " , 203.0.113.9 ,")]);
        assert_eq!(resolve(peer, &request, &proxies), ip("203.0.113.9"));
    }

    #[test]
    fn hops_written_with_a_port_are_understood() {
        let proxies = trusted("10.0.0.0/8");
        for (value, expected) in [
            ("203.0.113.9:4711", "203.0.113.9"),
            ("[2001:db8::9]:4711", "2001:db8::9"),
        ] {
            let request = headers(&[(X_FORWARDED_FOR, value)]);
            assert_eq!(resolve(ip("10.0.0.5"), &request, &proxies), ip(expected));
        }
    }

    #[test]
    fn the_cloudflare_header_is_honoured_only_from_a_trusted_peer() {
        let request = headers(&[(CF_CONNECTING_IP, "203.0.113.9")]);
        let proxies = trusted("10.0.0.0/8");
        assert_eq!(
            resolve(ip("10.0.0.5"), &request, &proxies),
            ip("203.0.113.9")
        );
        assert_eq!(
            resolve(ip("198.51.100.20"), &request, &proxies),
            ip("198.51.100.20")
        );
        assert_eq!(
            resolve(ip("10.0.0.5"), &request, &TrustedProxies::none()),
            ip("10.0.0.5")
        );
    }

    #[test]
    fn the_cloudflare_header_never_outranks_an_untrusted_forwarded_hop() {
        // A caller that reached nginx directly (no Cloudflare) and sent its own
        // CF-Connecting-IP; nginx passed it through and appended the real address.
        let request = headers(&[
            (X_FORWARDED_FOR, "203.0.113.9"),
            (CF_CONNECTING_IP, "198.51.100.77"),
        ]);
        assert_eq!(
            resolve(ip("172.18.0.2"), &request, &trusted("172.16.0.0/12")),
            ip("203.0.113.9")
        );
    }

    #[test]
    fn the_cloudflare_header_is_used_once_the_chain_ends_at_a_trusted_hop() {
        // Cloudflare's edge (its ranges trusted) in front of a proxy that replaced the
        // chain with just the edge's address: only Cloudflare's own claim is left.
        let request = headers(&[
            (X_FORWARDED_FOR, "173.245.48.10"),
            (CF_CONNECTING_IP, "203.0.113.9"),
        ]);
        let proxies = trusted("10.0.0.0/8, 173.245.48.0/20");
        assert_eq!(
            resolve(ip("10.0.0.5"), &request, &proxies),
            ip("203.0.113.9")
        );
    }

    #[test]
    fn a_malformed_or_repeated_cloudflare_header_is_ignored() {
        let proxies = trusted("10.0.0.0/8");
        let peer = ip("10.0.0.5");
        let malformed = headers(&[(CF_CONNECTING_IP, "not-an-address")]);
        assert_eq!(resolve(peer, &malformed, &proxies), peer);
        let repeated = headers(&[
            (CF_CONNECTING_IP, "203.0.113.9"),
            (CF_CONNECTING_IP, "198.51.100.77"),
        ]);
        assert_eq!(resolve(peer, &repeated, &proxies), peer);
    }

    #[test]
    fn ipv6_peers_and_hops_resolve_like_ipv4() {
        let spoofed = headers(&[(X_FORWARDED_FOR, "2001:db8::66")]);
        assert_eq!(
            resolve(ip("2001:db8::1"), &spoofed, &trusted("fd00::/8")),
            ip("2001:db8::1")
        );
        let forwarded = headers(&[(X_FORWARDED_FOR, "2001:db8::66, 2001:db8::9, fd00::2")]);
        assert_eq!(
            resolve(ip("fd00::1"), &forwarded, &trusted("fd00::/8")),
            ip("2001:db8::9")
        );
    }

    #[test]
    fn ipv4_mapped_peers_and_hops_are_treated_as_the_ipv4_address() {
        let proxies = trusted("10.0.0.0/8");
        // A dual-stack listener reports an IPv4 proxy this way; it must still be trusted.
        let request = headers(&[(X_FORWARDED_FOR, "::ffff:203.0.113.9")]);
        let client = resolve(ip("::ffff:10.0.0.5"), &request, &proxies);
        assert_eq!(client, ip("203.0.113.9"));
        assert_eq!(ClientIp::new(client).to_string(), "203.0.113.9");
        // And an untrusted mapped peer is one bucket with its IPv4 form, not two.
        let alone = HeaderMap::new();
        assert_eq!(
            ClientIp::new(resolve(ip("::ffff:198.51.100.20"), &alone, &proxies)),
            ClientIp::new(ip("198.51.100.20"))
        );
    }

    #[test]
    fn a_missing_peer_falls_back_to_unknown_rather_than_trusting_headers() {
        let request = headers(&[
            (X_FORWARDED_FOR, "203.0.113.9"),
            (CF_CONNECTING_IP, "203.0.113.9"),
        ]);
        let client = ClientIp::from_request(None, &request, &trusted("10.0.0.0/8"));
        assert_eq!(client, ClientIp::unknown());
        assert_eq!(client.to_string(), "unknown");
        assert_eq!(client.ip(), None);
    }

    #[test]
    fn only_internal_addresses_look_like_a_local_reverse_proxy() {
        for internal in [
            "127.0.0.1",
            "10.1.2.3",
            "172.18.0.2",
            "192.168.1.1",
            "169.254.1.1",
            "::1",
            "fd00::1",
            "fe80::1",
        ] {
            assert!(is_internal(ip(internal)), "{internal}");
        }
        for public in ["203.0.113.9", "8.8.8.8", "2001:db8::1", "2606:4700::1111"] {
            assert!(!is_internal(ip(public)), "{public}");
        }
    }

    // -----------------------------------------------------------------------
    // Through the real router: the extractor, the handlers and the throttle together.
    // No database here, so a request the throttle admits stops at a 503 from the missing
    // database; one it refuses is a 429 before the database is ever reached.
    // -----------------------------------------------------------------------

    mod through_the_router {
        use super::*;
        use axum::body::Body;
        use axum::extract::connect_info::MockConnectInfo;
        use axum::http::{Request, StatusCode};
        use axum::Router;
        use std::sync::Arc;
        use tower::ServiceExt;

        fn state_trusting(raw: &str) -> AppState {
            let config = crate::config::Config {
                trusted_proxies: trusted(raw),
                ..crate::config::Config::for_tests()
            };
            AppState {
                config: Arc::new(config),
                ..AppState::for_tests()
            }
        }

        fn router_from(state: AppState, peer: &str) -> Router {
            let peer = SocketAddr::new(ip(peer), 40_000);
            crate::router::build_router(state).layer(MockConnectInfo(peer))
        }

        async fn post(
            router: &Router,
            path: &str,
            claims: &[(&'static str, &str)],
            body: serde_json::Value,
        ) -> StatusCode {
            let mut request = Request::builder()
                .method("POST")
                .uri(path)
                .header("content-type", "application/json");
            for (name, value) in claims {
                request = request.header(*name, *value);
            }
            let request = request
                .body(Body::from(body.to_string()))
                .expect("request builds");
            router
                .clone()
                .oneshot(request)
                .await
                .expect("router responds")
                .status()
        }

        fn login() -> serde_json::Value {
            serde_json::json!({"email": "someone@example.com", "password": "a wrong password"})
        }

        fn signup() -> serde_json::Value {
            serde_json::json!({"email": "new@example.com", "password": "a long enough password"})
        }

        /// A login attempt carrying just an `X-Forwarded-For` chain.
        async fn login_claiming(router: &Router, forwarded_for: &str) -> StatusCode {
            let claims = [(X_FORWARDED_FOR, forwarded_for)];
            post(router, "/api/auth/login", &claims, login()).await
        }

        #[tokio::test]
        async fn the_login_throttle_cannot_be_dodged_by_rotating_forwarding_headers() {
            let state = AppState::for_tests();
            let attacker = router_from(state.clone(), "203.0.113.50");
            for attempt in 0..20 {
                let claimed = format!("198.51.100.{attempt}");
                let claims = [
                    (X_FORWARDED_FOR, claimed.as_str()),
                    (CF_CONNECTING_IP, claimed.as_str()),
                ];
                assert_eq!(
                    post(&attacker, "/api/auth/login", &claims, login()).await,
                    StatusCode::SERVICE_UNAVAILABLE,
                    "attempt {attempt} is inside the allowance"
                );
            }
            let claims = [
                (X_FORWARDED_FOR, "198.51.100.99"),
                (CF_CONNECTING_IP, "198.51.100.98"),
            ];
            assert_eq!(
                post(&attacker, "/api/auth/login", &claims, login()).await,
                StatusCode::TOO_MANY_REQUESTS
            );

            // Someone else, on the same store, is not caught in that bucket.
            let neighbour = router_from(state, "203.0.113.51");
            assert_eq!(
                post(&neighbour, "/api/auth/login", &[], login()).await,
                StatusCode::SERVICE_UNAVAILABLE
            );
        }

        #[tokio::test]
        async fn the_signup_throttle_cannot_be_dodged_by_rotating_forwarding_headers() {
            let attacker = router_from(AppState::for_tests(), "2001:db8::50");
            for attempt in 0..10 {
                let claimed = format!("2001:db8::{attempt:x}");
                let claims = [
                    (X_FORWARDED_FOR, claimed.as_str()),
                    (CF_CONNECTING_IP, claimed.as_str()),
                ];
                assert_eq!(
                    post(&attacker, "/api/auth/signup", &claims, signup()).await,
                    StatusCode::SERVICE_UNAVAILABLE,
                    "attempt {attempt} is inside the allowance"
                );
            }
            let claims = [(X_FORWARDED_FOR, "2001:db8::ff")];
            assert_eq!(
                post(&attacker, "/api/auth/signup", &claims, signup()).await,
                StatusCode::TOO_MANY_REQUESTS
            );
        }

        #[tokio::test]
        async fn behind_a_trusted_proxy_each_client_has_its_own_bucket() {
            let proxy = router_from(state_trusting("10.0.0.0/8"), "10.0.0.5");
            // One client, whose leftmost entry (its own claim) changes every time; the
            // proxy appends the address it really saw.
            for attempt in 0..20 {
                let chain = format!("198.51.100.{attempt}, 203.0.113.9");
                assert_eq!(
                    login_claiming(&proxy, &chain).await,
                    StatusCode::SERVICE_UNAVAILABLE
                );
            }
            assert_eq!(
                login_claiming(&proxy, "198.51.100.99, 203.0.113.9").await,
                StatusCode::TOO_MANY_REQUESTS,
                "the client the proxy saw is throttled, whatever it wrote to the left"
            );
            // A different client behind the same proxy is not.
            assert_eq!(
                login_claiming(&proxy, "203.0.113.10").await,
                StatusCode::SERVICE_UNAVAILABLE
            );
        }

        #[tokio::test]
        async fn a_router_served_without_connection_info_still_throttles() {
            // No MockConnectInfo: what a server started without connect info would see.
            // The handler still runs (no 500), and no header can buy a fresh bucket.
            let bare = crate::router::build_router(AppState::for_tests());
            for attempt in 0..20 {
                let claimed = format!("198.51.100.{attempt}");
                assert_eq!(
                    login_claiming(&bare, &claimed).await,
                    StatusCode::SERVICE_UNAVAILABLE
                );
            }
            assert_eq!(
                login_claiming(&bare, "198.51.100.99").await,
                StatusCode::TOO_MANY_REQUESTS
            );
        }
    }
}
