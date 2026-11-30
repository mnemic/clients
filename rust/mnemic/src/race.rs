// SPDX-License-Identifier: Apache-2.0
//! The order and pace in which the async and the blocking connection race a name's addresses, as RFC 8305 (Happy
//! Eyeballs v2) has it (`conventions.md`): the families interleaved, and the next attempt started this long after the
//! last, or as soon as it fails.

#![cfg_attr(not(any(feature = "tokio", feature = "blocking")), allow(dead_code))]

use std::net::SocketAddr;
use std::time::Duration;

/// How long an attempt that has neither connected nor failed holds the next one back (RFC 8305, section 5).
pub(crate) const ATTEMPT_DELAY: Duration = Duration::from_millis(250);

/// The addresses in the order they are tried (RFC 8305, section 4): the resolver's first address's family first, then
/// the families taking turns, each in the resolver's order.
pub(crate) fn interleave(addresses: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let Some(first) = addresses.first() else {
        return addresses;
    };
    let first_is_v6 = first.is_ipv6();
    let (same, other): (Vec<SocketAddr>, Vec<SocketAddr>) =
        addresses.into_iter().partition(|address| address.is_ipv6() == first_is_v6);
    let mut ordered = Vec::with_capacity(same.len() + other.len());
    let (mut same, mut other) = (same.into_iter(), other.into_iter());
    loop {
        match (same.next(), other.next()) {
            (None, None) => return ordered,
            (a, b) => ordered.extend(a.into_iter().chain(b)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_families_are_interleaved_in_the_first_familys_order() {
        let six_a: SocketAddr = "[::1]:1".parse().unwrap();
        let six_b: SocketAddr = "[fe80::1]:1".parse().unwrap();
        let four_a: SocketAddr = "127.0.0.1:1".parse().unwrap();
        let four_b: SocketAddr = "127.0.0.2:1".parse().unwrap();
        assert_eq!(interleave(vec![six_a, six_b, four_a, four_b]), vec![six_a, four_a, six_b, four_b]);
        assert_eq!(interleave(vec![four_a, four_b, six_a]), vec![four_a, six_a, four_b]);
    }
}
