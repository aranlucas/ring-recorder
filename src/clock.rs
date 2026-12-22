/// Places one RTP stream on a clock it shares with the others. RTP timestamps
/// start at a random value and wrap, so they say nothing across streams.
pub struct Clock {
    rate: f64,
    last: Option<i64>,
    /// When RTP time zero arrived, by the packet that was delayed the least.
    arrival: f64,
    /// When RTP time zero was captured, by the sender's own clock.
    report: Option<f64>,
}

impl Clock {
    pub fn new(rate: u32) -> Self {
        Self {
            rate: rate.into(),
            last: None,
            arrival: f64::INFINITY,
            report: None,
        }
    }

    /// Undoes the wrap at 32 bits, for a time near the last packet's.
    pub fn time(&self, rtp: u32) -> i64 {
        let last = self.last.unwrap_or(rtp.into());
        last + i64::from(rtp.wrapping_sub(last as u32) as i32)
    }

    pub fn arrived(&mut self, rtp: u32, seconds: f64) -> i64 {
        let time = self.time(rtp);
        self.last = Some(time);
        self.arrival = self.arrival.min(seconds - time as f64 / self.rate);
        time
    }

    /// `ntp` counts seconds in its upper half and their fraction in the lower.
    pub fn reported(&mut self, rtp: u32, ntp: u64) {
        if self.last.is_some() {
            let seconds = ntp as f64 / 2f64.powi(32);
            self.report = Some(seconds - self.time(rtp) as f64 / self.rate);
        }
    }

    /// Seconds from RTP time zero of `other` to RTP time zero of this stream.
    pub fn ahead_of(&self, other: &Self) -> f64 {
        let arrival = self.arrival - other.arrival;
        match (self.report, other.report) {
            // Some senders fill reports with clocks that do not match each other.
            (Some(a), Some(b)) if (a - b - arrival).abs() < 1. => a - b,
            _ => arrival,
        }
    }
}

#[test]
fn clocks_survive_wrapping_and_bad_reports() {
    let mut video = Clock::new(90_000);
    assert_eq!(
        video.arrived(u32::MAX - 89_999, 1.),
        i64::from(u32::MAX) - 89_999
    );
    assert_eq!(video.arrived(0, 2.5), 1 << 32);
    // The first packet came sooner after its capture, so it sets the origin.
    let mut audio = Clock::new(48_000);
    audio.arrived(48_000, 2.2);
    let zero = -f64::from(u32::MAX - 89_999) / 90_000.;
    assert!((audio.ahead_of(&video) - (1.2 - 1. - zero)).abs() < 1e-6);
    let ntp = |seconds: f64| (seconds * 2f64.powi(32)) as u64;
    video.reported(0, ntp(1000.));
    audio.reported(48_000, ntp(999.9));
    let reported = (999.9 - 1.) - (1000. - (1u64 << 32) as f64 / 90_000.);
    assert!((audio.ahead_of(&video) - reported).abs() < 1e-3);
    audio.reported(48_000, ntp(5.));
    assert!((audio.ahead_of(&video) - (1.2 - 1. - zero)).abs() < 1e-6);
}
