//! Bounded outbound dialing for the direct SSH path.
//!
//! The direct path used to hand the hostname straight to
//! `russh::client::connect`, whose TCP leg inherits the OS defaults: a
//! silently dropped SYN (firewall DROP, dead route) costs ~75 s on macOS
//! per address, and addresses are tried strictly in resolver order — so a
//! dual-stack host behind a black-holed IPv6 pays that price in full
//! before IPv4 is even attempted. Everything here is bounded instead:
//! DNS under its own budget, each attempt under a short one, and after
//! the preferred lag the remaining addresses race — the first established
//! stream wins (RFC 8305, simplified).

use std::fmt;
use std::net::SocketAddr;
use std::time::Duration;

use tokio::net::TcpStream;

/// Budget for a single address's TCP attempt. A silent DROP gives up here
/// instead of burning the OS default (~75 s on macOS, ~130 s on Linux).
const TCP_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(10);

/// Budget for resolving the hostname.
const DNS_TIMEOUT: Duration = Duration::from_secs(10);

/// Happy Eyeballs preferred lag: after this long without an established
/// connection the next address joins the race (RFC 8305 recommends 250 ms).
const HAPPY_EYEBALLS_DELAY: Duration = Duration::from_millis(250);

/// One address's failed outcome, kept so the error summary can pick the
/// most informative one.
#[derive(Debug)]
pub enum AttemptFailure {
    /// The host answered with RST — reachable, but nothing is listening.
    Refused,
    /// No answer within [`TCP_ATTEMPT_TIMEOUT`] — DROP / black hole.
    TimedOut,
    /// Anything else.
    Io(std::io::Error),
}

/// Why dialing failed, with enough structure to say something actionable.
#[derive(Debug)]
pub enum DialError {
    /// The hostname did not resolve (or resolution exceeded [`DNS_TIMEOUT`]).
    Dns { host: String },
    /// Resolution succeeded but every address failed.
    AllFailed {
        host: String,
        port: u16,
        failures: Vec<(SocketAddr, AttemptFailure)>,
    },
}

impl fmt::Display for DialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DialError::Dns { host } => write!(
                f,
                "Could not resolve host \"{host}\" — check the hostname, DNS, or VPN."
            ),
            DialError::AllFailed {
                host,
                port,
                failures,
            } => {
                // "Refused" beats "timed out" in the summary: it means at
                // least one family reached the host, so the port is the
                // story — not the route.
                let refused = failures
                    .iter()
                    .find(|(_, failure)| matches!(failure, AttemptFailure::Refused));
                let timed_out = failures
                    .iter()
                    .find(|(_, failure)| matches!(failure, AttemptFailure::TimedOut));
                if let Some((addr, _)) = refused {
                    write!(
                        f,
                        "Connection refused by {addr} — the host is reachable but nothing \
                         is listening on port {port} (is the SSH server running?)."
                    )
                } else if let Some((addr, _)) = timed_out {
                    write!(
                        f,
                        "Connection to {addr} ({host}:{port}) timed out after {} s — the host \
                         is unreachable or a firewall is silently dropping packets.",
                        TCP_ATTEMPT_TIMEOUT.as_secs()
                    )
                } else if let Some((_, AttemptFailure::Io(e))) = failures.first() {
                    write!(f, "Connect failed: {e}")
                } else {
                    write!(f, "Could not connect to {host}:{port}.")
                }
            }
        }
    }
}

impl std::error::Error for DialError {}

/// Resolve `host:port` and dial, racing addresses Happy-Eyeballs style.
pub async fn connect(host: &str, port: u16) -> Result<TcpStream, DialError> {
    let lookup = tokio::net::lookup_host((host, port));
    let addrs: Vec<SocketAddr> = match tokio::time::timeout(DNS_TIMEOUT, lookup).await {
        Ok(Ok(addrs)) => addrs.collect(),
        // Resolution error or budget exhausted — same story to the user.
        _ => {
            return Err(DialError::Dns {
                host: host.to_string(),
            })
        }
    };
    dial_addresses(host, port, addrs).await
}

/// Dial resolved addresses Happy-Eyeballs style: the first address starts
/// immediately; the rest join after [`HAPPY_EYEBALLS_DELAY`] or as soon as
/// an earlier attempt fails fast. The first established stream wins and the
/// losers are dropped.
async fn dial_addresses(
    host: &str,
    port: u16,
    addrs: Vec<SocketAddr>,
) -> Result<TcpStream, DialError> {
    if addrs.is_empty() {
        return Err(DialError::Dns {
            host: host.to_string(),
        });
    }

    // Single address: no race machinery needed.
    if let [only] = addrs.as_slice() {
        return single_attempt(*only)
            .await
            .map_err(|failure| DialError::AllFailed {
                host: host.to_string(),
                port,
                failures: vec![(*only, failure)],
            });
    }

    let mut queue: std::collections::VecDeque<SocketAddr> = interleave_families(&addrs).into();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();

    let mut failures: Vec<(SocketAddr, AttemptFailure)> = Vec::new();
    let mut in_flight = 0usize;

    // Spawn one bounded attempt; the task holds its own sender clone so
    // dropping our `tx` at loop exit can never race a pending result.
    fn launch(
        addr: SocketAddr,
        tx: &tokio::sync::mpsc::UnboundedSender<(SocketAddr, Result<TcpStream, AttemptFailure>)>,
    ) {
        let tx = tx.clone();
        tokio::spawn(async move {
            let outcome = single_attempt(addr).await;
            let _ = tx.send((addr, outcome));
        });
    }

    launch(queue.pop_front().expect("non-empty checked above"), &tx);
    in_flight += 1;

    let mut stagger = std::pin::pin!(tokio::time::sleep(HAPPY_EYEBALLS_DELAY));
    loop {
        tokio::select! {
            msg = rx.recv() => {
                let Some((addr, outcome)) = msg else {
                    // Senders live in spawned tasks; this is unreachable.
                    break;
                };
                match outcome {
                    Ok(stream) => return Ok(stream),
                    Err(failure) => {
                        failures.push((addr, failure));
                        in_flight -= 1;
                        // A fast failure (e.g. refused) releases the next
                        // address immediately — no lag timer required.
                        match queue.pop_front() {
                            Some(next) => {
                                launch(next, &tx);
                                in_flight += 1;
                            }
                            None if in_flight == 0 => {
                                return Err(DialError::AllFailed { host: host.to_string(), port, failures });
                            }
                            None => {}
                        }
                    }
                }
            }
            _ = &mut stagger, if !queue.is_empty() => {
                if let Some(next) = queue.pop_front() {
                    launch(next, &tx);
                    in_flight += 1;
                    stagger.set(tokio::time::sleep(HAPPY_EYEBALLS_DELAY));
                }
            }
        }
    }
    Err(DialError::AllFailed {
        host: host.to_string(),
        port,
        failures,
    })
}

/// Order addresses so the families alternate, starting with the family the
/// resolver ranked first (RFC 8305 §4): a black-holed family then shares
/// the race instead of blocking every other address behind it.
fn interleave_families(addrs: &[SocketAddr]) -> Vec<SocketAddr> {
    if addrs.len() < 2 {
        return addrs.to_vec();
    }
    let first_is_v6 = addrs[0].is_ipv6();
    let mut preferred = Vec::new();
    let mut other = Vec::new();
    for addr in addrs {
        if addr.is_ipv6() == first_is_v6 {
            preferred.push(*addr);
        } else {
            other.push(*addr);
        }
    }
    let mut out = Vec::with_capacity(addrs.len());
    let mut preferred = preferred.into_iter();
    let mut other = other.into_iter();
    loop {
        let Some(addr) = preferred.next() else { break };
        out.push(addr);
        if let Some(addr) = other.next() {
            out.push(addr);
        }
    }
    out.extend(other);
    out
}

/// One bounded TCP attempt.
async fn single_attempt(addr: SocketAddr) -> Result<TcpStream, AttemptFailure> {
    match tokio::time::timeout(TCP_ATTEMPT_TIMEOUT, TcpStream::connect(addr)).await {
        Ok(Ok(stream)) => Ok(stream),
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
            Err(AttemptFailure::Refused)
        }
        Ok(Err(e)) => Err(AttemptFailure::Io(e)),
        Err(_elapsed) => Err(AttemptFailure::TimedOut),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v4(port: u16) -> SocketAddr {
        format!("127.0.0.1:{port}").parse().unwrap()
    }
    fn v6(port: u16) -> SocketAddr {
        format!("[::1]:{port}").parse().unwrap()
    }

    #[test]
    fn interleave_starts_with_resolver_order_and_alternates() {
        let addrs = vec![v4(1), v4(2), v6(3), v6(4)];
        assert_eq!(
            interleave_families(&addrs),
            vec![v4(1), v6(3), v4(2), v6(4)]
        );
    }

    #[test]
    fn interleave_keeps_first_family_first_when_it_is_v6() {
        let addrs = vec![v6(1), v6(2), v4(3)];
        assert_eq!(interleave_families(&addrs), vec![v6(1), v4(3), v6(2)]);
    }

    #[test]
    fn interleave_passes_through_small_inputs() {
        assert!(interleave_families(&[]).is_empty());
        assert_eq!(interleave_families(&[v6(9)]), vec![v6(9)]);
    }

    #[tokio::test]
    async fn refused_port_classifies_as_refused_with_actionable_text() {
        // Bind, learn the port, drop — that port now answers RST.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let err = dial_addresses("127.0.0.1", port, vec![v4(port)])
            .await
            .expect_err("a closed port must fail");
        let msg = err.to_string();
        assert!(msg.contains("refused"), "got: {msg}");
        assert!(msg.contains("nothing is listening"), "got: {msg}");
    }

    #[tokio::test]
    async fn race_recovers_from_a_refused_first_address() {
        // First address closed (fast RST), second one live: the race must
        // reach the live one without waiting out any timer.
        let dead = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_port = dead.local_addr().unwrap().port();
        drop(dead);

        let live = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let live_addr = live.local_addr().unwrap();

        let stream = dial_addresses(
            "127.0.0.1",
            live_addr.port(),
            vec![v4(dead_port), live_addr],
        )
        .await
        .expect("the live address must win the race");
        assert_eq!(stream.peer_addr().unwrap(), live_addr);
    }

    #[tokio::test]
    async fn timeout_failure_classifies_as_firewall_message() {
        let err = DialError::AllFailed {
            host: "example.net".to_string(),
            port: 22,
            failures: vec![(v6(22), AttemptFailure::TimedOut)],
        };
        let msg = err.to_string();
        assert!(msg.contains("timed out"), "got: {msg}");
        assert!(msg.contains("firewall"), "got: {msg}");
    }

    #[tokio::test]
    async fn unresolvable_host_reports_dns_error() {
        // RFC 2606 reserves .invalid as guaranteed-nonexistent.
        let err = connect("definitely-not-a-real-host.invalid", 22)
            .await
            .expect_err("an .invalid host must not resolve");
        let msg = err.to_string();
        assert!(msg.contains("Could not resolve"), "got: {msg}");
    }
}
