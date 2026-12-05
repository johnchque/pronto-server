//! Hybrid logical clocks: timestamps that order edits across devices.
//!
//! An `Hlc` is wall-clock milliseconds plus a counter plus the id of the node
//! (device or server) that made it. Later physical time wins; ties are broken
//! by the counter, then by node id, so two different edits never compare
//! equal. Its text form sorts the same way as the value, e.g.
//! `0001764720000000-0003-3f2a…`.
//!
//! Devices may have wrong clocks. The server never accepts a timestamp more
//! than [`MAX_DRIFT_MS`] ahead of its own clock; such timestamps are pulled
//! back to the server's time, so a device stuck in 2099 can't win every
//! conflict forever.

use std::fmt;
use std::str::FromStr;
use std::sync::Mutex;

use jiff::Timestamp;

/// How far ahead of the server a device's clock may be.
pub const MAX_DRIFT_MS: u64 = 60_000;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Hlc {
    pub ms: u64,
    pub counter: u32,
    pub node: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not a clock value: {0:?} (expected `<ms>-<counter>-<node>`)")]
pub struct HlcParseError(String);

impl FromStr for Hlc {
    type Err = HlcParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let err = || HlcParseError(s.to_owned());
        let mut parts = s.splitn(3, '-');
        let ms = parts.next().and_then(|p| p.parse().ok()).ok_or_else(err)?;
        let counter = parts.next().and_then(|p| p.parse().ok()).ok_or_else(err)?;
        let node = parts.next().filter(|n| !n.is_empty() && n.len() <= 64).ok_or_else(err)?;
        Ok(Hlc { ms, counter, node: node.to_owned() })
    }
}

impl fmt::Display for Hlc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:016}-{:04}-{}", self.ms, self.counter, self.node)
    }
}

impl serde::Serialize for Hlc {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> serde::Deserialize<'de> for Hlc {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d)?.parse().map_err(serde::de::Error::custom)
    }
}

impl utoipa::PartialSchema for Hlc {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        utoipa::openapi::schema::ObjectBuilder::new()
            .schema_type(utoipa::openapi::schema::Type::String)
            .description(Some(
                "Hybrid logical clock: `<unix ms, 16 digits>-<counter, 4 digits>-<node id>`. \
                 Compares as text. Make one per edit with your device id as node; after each \
                 sync, advance your clock past the server's `clock`.",
            ))
            .examples(["0001764720000000-0000-phone"])
            .into()
    }
}

impl utoipa::ToSchema for Hlc {
    fn name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("Hlc")
    }
}

/// The server's clock: hands out increasing timestamps and keeps up with
/// timestamps it receives.
pub struct Clock {
    node: String,
    last: Mutex<(u64, u32)>,
}

impl Clock {
    pub fn new(node: impl Into<String>) -> Self {
        Self { node: node.into(), last: Mutex::new((0, 0)) }
    }

    fn wall_ms() -> u64 {
        u64::try_from(Timestamp::now().as_millisecond()).unwrap_or(0)
    }

    /// A timestamp later than every one this clock has produced or seen.
    pub fn now(&self) -> Hlc {
        let mut last = self.last.lock().expect("clock lock poisoned");
        let wall = Self::wall_ms();
        *last = if wall > last.0 { (wall, 0) } else { (last.0, last.1 + 1) };
        Hlc { ms: last.0, counter: last.1, node: self.node.clone() }
    }

    /// Accept a timestamp from a device: pull it back if it's too far in the
    /// future, and move this clock past it so later server edits win.
    pub fn receive(&self, remote: &Hlc) -> Hlc {
        let limit = Self::wall_ms() + MAX_DRIFT_MS;
        let accepted = if remote.ms > limit {
            let now = self.now();
            Hlc { ms: now.ms, counter: now.counter, node: remote.node.clone() }
        } else {
            remote.clone()
        };
        let mut last = self.last.lock().expect("clock lock poisoned");
        if (accepted.ms, accepted.counter) > *last {
            *last = (accepted.ms, accepted.counter);
        }
        accepted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hlc(s: &str) -> Hlc {
        s.parse().unwrap()
    }

    #[test]
    fn text_form_roundtrips_and_sorts_like_the_value() {
        let a = Hlc { ms: 1_764_720_000_000, counter: 3, node: "phone-1".into() };
        assert_eq!(a.to_string(), "0001764720000000-0003-phone-1");
        assert_eq!(hlc(&a.to_string()), a);

        let mut values = [
            hlc("0001764720000001-0000-a"),
            hlc("0001764720000000-0002-a"),
            hlc("0001764720000000-0002-b"),
            hlc("0001764720000000-0010-a"),
        ];
        let mut texts: Vec<String> = values.iter().map(Hlc::to_string).collect();
        values.sort();
        texts.sort();
        assert_eq!(values.iter().map(Hlc::to_string).collect::<Vec<_>>(), texts);
    }

    #[test]
    fn rejects_garbage() {
        for bad in ["", "123", "abc-0-x", "1-x-node", "1-0-", &format!("1-0-{}", "n".repeat(65))] {
            assert!(bad.parse::<Hlc>().is_err(), "{bad}");
        }
    }

    #[test]
    fn clock_is_monotonic() {
        let clock = Clock::new("server");
        let mut prev = clock.now();
        for _ in 0..1000 {
            let next = clock.now();
            assert!(next > prev);
            prev = next;
        }
    }

    #[test]
    fn receiving_moves_the_clock_forward() {
        let clock = Clock::new("server");
        let remote = Hlc { ms: Clock::wall_ms() + 30_000, counter: 5, node: "phone".into() };
        assert_eq!(clock.receive(&remote), remote, "within drift: kept as-is");
        assert!(clock.now() > remote, "later server edits beat it");
    }

    #[test]
    fn far_future_timestamps_are_pulled_back() {
        let clock = Clock::new("server");
        let from_2099 = hlc("4070908800000-0000-phone");
        let accepted = clock.receive(&from_2099);
        assert!(accepted.ms <= Clock::wall_ms() + 1000);
        assert_eq!(accepted.node, "phone");
        assert!(clock.now() > accepted);
    }
}
