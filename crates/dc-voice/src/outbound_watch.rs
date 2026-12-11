//! A media path whose outbound half stopped: the server keeps sending its receiver reports and REMB on the socket, but
//! no transport-wide feedback describes what we send any more. Every packet we send carries a transport-wide number and
//! the server answers each with feedback about every 100 ms, so a path that carried feedback and then goes silent while
//! media still leaves is one the server no longer hears. A stream in that state stays frozen for its viewers until the
//! share is started again: the encoder, the pacer and the socket's receive side all look healthy.
//!
//! The recovery is the one the official client has for a media socket it no longer trusts: a fast UDP reconnect
//! (`fastUdpReconnect` in modules 31595 and 921747, `discord::voice::Connection::FastUdpReconnect` in the native
//! module), a fresh local socket to the same server address, which also gets a fresh NAT mapping.

use std::time::Duration;

use tokio::time::Instant;

/// How long media may leave without any transport-wide feedback before the path counts as stalled: one UDP keepalive
/// interval, fifty times the feedback cadence.
pub(crate) const STALL: Duration = crate::session::UDP_KEEPALIVE;
/// The longest wait between two reconnects of a path that stays stalled.
const MAX_BACKOFF: Duration = Duration::from_secs(40);

#[derive(Default)]
pub(crate) struct OutboundWatch {
    /// When transport-wide feedback last arrived; `None` until the server sent any, so a server that never sends it
    /// never trips the watch.
    last_feedback: Option<Instant>,
    /// Packets sent (the sender's running total) when feedback last arrived.
    sent_at_feedback: u64,
    /// Reconnects since feedback last arrived.
    attempts: u32,
    /// No reconnect before this.
    next_attempt: Option<Instant>,
    /// Reconnects over the whole stream, for the tally.
    pub reconnects: u64,
}

impl OutboundWatch {
    /// Transport-wide feedback arrived; `sent` is the sender's running packet total.
    pub fn feedback(&mut self, now: Instant, sent: u64) {
        self.last_feedback = Some(now);
        self.sent_at_feedback = sent;
        self.attempts = 0;
        self.next_attempt = None;
    }

    /// How long feedback has been missing while media left, if it is.
    pub fn silent_for(&self, now: Instant, sent: u64) -> Option<Duration> {
        let last = self.last_feedback?;
        (sent > self.sent_at_feedback).then(|| now.saturating_duration_since(last))
    }

    /// True when the path should be reconnected now. After a reconnect that brings no feedback back the next one waits
    /// twice as long, up to [`MAX_BACKOFF`].
    pub fn poll(&mut self, now: Instant, sent: u64) -> bool {
        let Some(silent) = self.silent_for(now, sent) else {
            return false;
        };
        if silent < STALL || self.next_attempt.is_some_and(|at| now < at) {
            return false;
        }
        let wait = STALL
            .saturating_mul(1 << self.attempts.min(3))
            .min(MAX_BACKOFF);
        self.attempts = self.attempts.saturating_add(1);
        self.next_attempt = Some(now + wait);
        self.reconnects += 1;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sender at `rate` packets a second and a server that answers every 100 ms while `heard(t)` holds, stepped in
    /// 20 ms ticks of simulated time. Returns the moments the watch asked for a reconnect, after `start`.
    fn run(
        hours: f64,
        rate: u64,
        heard: impl Fn(Duration, u64) -> bool,
    ) -> (Instant, Vec<Duration>) {
        let start = Instant::now();
        let mut watch = OutboundWatch::default();
        let mut sent = 0u64;
        let mut reconnects = Vec::new();
        let tick = Duration::from_millis(20);
        let steps = (hours * 3600.0 / tick.as_secs_f64()) as u64;
        for step in 1..=steps {
            let at = tick * step as u32;
            let now = start + at;
            sent += rate / 50;
            if step % 5 == 0 && heard(at, reconnects.len() as u64) {
                watch.feedback(now, sent);
            }
            if watch.poll(now, sent) {
                reconnects.push(at);
            }
        }
        (start, reconnects)
    }

    #[test]
    fn a_healthy_path_runs_for_hours_without_a_reconnect() {
        // Four hours at 600 packets a second: some 8.6 million packets, past every 16-bit wrap many times over.
        let (_, reconnects) = run(4.0, 600, |_, _| true);
        assert!(reconnects.is_empty(), "{reconnects:?}");
    }

    #[test]
    fn short_feedback_gaps_do_not_reconnect() {
        // A loss burst or a late report: feedback misses for up to 4.9 s now and then.
        let (_, reconnects) = run(2.0, 600, |at, _| at.as_millis() % 60_000 >= 4_900);
        assert!(reconnects.is_empty(), "{reconnects:?}");
    }

    #[test]
    fn an_outbound_path_that_goes_silent_after_an_hour_reconnects_and_recovers() {
        // The server stops hearing us at 63 min 30 s; a fresh socket brings feedback back.
        let dead = Duration::from_secs(63 * 60 + 30);
        let (_, reconnects) = run(3.0, 600, |at, reconnected| at < dead || reconnected > 0);
        assert_eq!(reconnects.len(), 1, "{reconnects:?}");
        // The last report before the outage arrived 100 ms ahead of it; the reconnect follows that report by STALL.
        let last_report = dead - Duration::from_millis(100);
        let after = reconnects[0] - last_report;
        assert!(
            after >= STALL && after <= STALL + Duration::from_millis(20),
            "{after:?}"
        );
    }

    #[test]
    fn a_path_that_stays_silent_backs_off() {
        let dead = Duration::from_secs(600);
        let (_, reconnects) = run(1.0, 600, |at, _| at < dead);
        let gaps: Vec<u64> = reconnects
            .windows(2)
            .map(|w| (w[1] - w[0]).as_secs())
            .collect();
        assert_eq!(&gaps[..4], &[5, 10, 20, 40], "{gaps:?}");
        assert!(gaps[4..].iter().all(|gap| *gap == 40), "{gaps:?}");
    }

    #[test]
    fn nothing_sent_or_no_feedback_ever_never_reconnects() {
        let start = Instant::now();
        let mut watch = OutboundWatch::default();
        // The server never sent transport-wide feedback: the estimator runs without it, and so does the path.
        assert!(!watch.poll(start + Duration::from_secs(3600), 1_000_000));
        // A paused share sends nothing after its last feedback.
        watch.feedback(start, 500);
        assert!(!watch.poll(start + Duration::from_secs(3600), 500));
        assert!(watch.poll(start + Duration::from_secs(3600), 501));
    }
}
