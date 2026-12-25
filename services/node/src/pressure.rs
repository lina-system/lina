//! Only the resulting level leaves the machine. Missing evidence breaks both timers.
use super::{
    Facts,
    capacity::{Charge, Host, Policy, WorkVolume},
};
use lina_core::goals::contract::sizing::capacity::{Live, Pressure};
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
pub use mac::audio_input;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Signal {
    Clear,
    Recovering,
    Busy,
    Severe,
}

#[derive(Default)]
struct Clock {
    blocked: bool,
    healthy: Option<Duration>,
    severe: Option<Duration>,
    doubles: u32,
}

impl Clock {
    fn update(&mut self, now: Duration, sample: Option<Signal>) -> Pressure {
        if sample != Some(Signal::Severe) {
            self.severe = None;
        }
        match sample {
            Some(Signal::Clear) if self.blocked => {
                let start = *self.healthy.get_or_insert(now);
                if now.saturating_sub(start) >= Duration::from_secs(30 << self.doubles) {
                    *self = Self::default();
                }
            }
            Some(Signal::Clear | Signal::Recovering) => self.healthy = None,
            None => {
                self.blocked = true;
                self.healthy = None;
            }
            Some(Signal::Busy | Signal::Severe) => {
                self.blocked = true;
                if self.healthy.take().is_some() {
                    self.doubles = (self.doubles + 1).min(3);
                }
                if sample == Some(Signal::Severe)
                    && now.saturating_sub(*self.severe.get_or_insert(now)) >= Duration::from_secs(1)
                {
                    return Pressure::Drain;
                }
            }
        }
        if self.blocked {
            Pressure::Backpressure
        } else {
            Pressure::Ok
        }
    }
}

#[cfg(any(target_os = "linux", test))]
fn linux_signal(available: u64, floor: u64, cpu: f64, memory: f64, latency_ms: u128) -> Signal {
    if available < floor || cpu >= 50.0 || memory >= 10.0 || latency_ms >= 200 {
        Signal::Severe
    } else if available < floor + floor / 4 || cpu >= 5.0 || memory >= 2.0 || latency_ms >= 150 {
        Signal::Busy
    } else if available < floor + floor / 2 || cpu >= 3.0 || memory >= 1.0 || latency_ms >= 125 {
        Signal::Recovering
    } else {
        Signal::Clear
    }
}

/// Signs of the person on a Mac they share with the core. `None` is a failed reading, not absence.
#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Copy)]
struct Presence {
    idle_seconds: Option<u64>,
    recording: Option<bool>,
}

/// A dedicated worker has no `presence` to protect.
#[cfg(any(target_os = "macos", test))]
fn mac_signal(level: u8, presence: Option<Presence>) -> Option<Signal> {
    let Presence {
        idle_seconds,
        recording,
    } = presence.unwrap_or(Presence {
        idle_seconds: Some(u64::MAX),
        recording: Some(false),
    });
    match level {
        4 => Some(Signal::Severe),
        // One sign of the person is enough; ruling them out takes every reading.
        1 | 2 if recording == Some(true) || idle_seconds.is_some_and(|s| s < 60) => {
            Some(Signal::Severe)
        }
        1 | 2 if recording.is_none() => None,
        2 => idle_seconds.map(|_| Signal::Busy),
        1 => idle_seconds.map(|s| {
            if s < 90 {
                Signal::Recovering
            } else {
                Signal::Clear
            }
        }),
        _ => None,
    }
}

/// Whether any audio input runs, given each device's reading. A Mac lists at least its built-in
/// output, so an empty list means the audio service did not answer.
#[cfg(any(target_os = "macos", test))]
fn any_running(devices: &[Option<bool>]) -> Option<bool> {
    if devices.contains(&Some(true)) {
        Some(true)
    } else if devices.is_empty() || devices.contains(&None) {
        None
    } else {
        Some(false)
    }
}

#[derive(Default)]
pub struct Monitor {
    epoch: Option<Instant>,
    clock: Clock,
    #[cfg(target_os = "linux")]
    host: linux::Services,
    /// What a test has the node measure.
    #[cfg(test)]
    pub measured: Option<Live>,
}

impl Monitor {
    /// Whether the last reading found the LINA server on this machine, and so also read whether the person is active.
    pub fn beside_server(&self) -> bool {
        #[cfg(target_os = "linux")]
        return self.host.beside_server();
        #[cfg(target_os = "macos")]
        return mac::beside_server();
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        return false;
    }

    pub fn latency(&mut self, elapsed: Duration) {
        #[cfg(target_os = "linux")]
        self.host.latency(elapsed);
        #[cfg(not(target_os = "linux"))]
        let _ = elapsed;
    }

    pub fn report(
        &mut self,
        mut policy: Policy,
        volume: &WorkVolume<'_>,
        facts: &Facts,
        charges: &[Charge],
    ) -> Live {
        #[cfg(test)]
        if let Some(live) = &self.measured {
            return live.clone();
        }
        let available = volume.available();
        #[cfg(target_os = "linux")]
        let signal = available.and_then(|m| self.host.sample(volume.folder, &mut policy, m));
        #[cfg(target_os = "macos")]
        let signal = available.and_then(|_| mac::sample(&mut policy));
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let signal = None;
        let mut live = policy.measured(volume, facts, charges, available);
        #[cfg(target_os = "linux")]
        let signal = signal.filter(|_| self.host.limit(live.idle_memory_mib.unwrap_or_default()));
        let elapsed = self.epoch.get_or_insert_with(Instant::now).elapsed();
        let level = self.clock.update(elapsed, signal);
        if level != Pressure::Ok {
            live.pressure = level;
            live.avail_memory_mib = 0;
            live.avail_cpus = 0.0;
        }
        live
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Pressure::*;

    fn exercise(clear: Signal, busy: Signal, severe: Signal) {
        let mut clock = Clock::default();
        let mut at = |second, sample| clock.update(Duration::from_secs(second), sample);
        assert_eq!(at(0, Some(clear)), Ok);
        assert_eq!(at(1, None), Backpressure);
        assert_eq!(at(2, Some(clear)), Backpressure);
        assert_eq!(at(31, None), Backpressure);
        assert_eq!(at(32, Some(clear)), Backpressure);
        assert_eq!(at(61, Some(clear)), Backpressure);
        assert_eq!(at(62, Some(clear)), Ok);
        assert_eq!(at(63, Some(busy)), Backpressure);
        assert_eq!(at(64, Some(severe)), Backpressure);
        assert_eq!(at(65, Some(severe)), Drain);
        assert_eq!(at(66, None), Backpressure);
        for (i, hold) in [30, 60, 120, 240, 240].into_iter().enumerate() {
            let t = 100 + 300 * i as u64;
            assert_eq!(at(t, Some(clear)), Backpressure);
            assert_eq!(at(t + hold - 1, Some(clear)), Backpressure);
            if i == 4 {
                assert_eq!(at(t + hold, Some(clear)), Ok);
            } else {
                assert_eq!(at(t + hold - 1, Some(busy)), Backpressure);
            }
        }
    }

    #[test]
    fn linux_recovery_requires_continuous_readings() {
        let read = |free, cpu| linux_signal(free, 4096, cpu, 0.0, 113);
        exercise(read(16000, 0.1), read(16000, 6.2), read(3878, 0.1));
        assert!(matches!(
            linux_signal(8192, 4096, 6.2, 0.0, 226),
            Signal::Severe
        ));
    }

    #[test]
    fn mac_recovery_requires_continuous_readings() {
        let read = |level, idle| mac_signal(level, seen(Some(idle), Some(false)));
        exercise(
            read(1, 120).unwrap(),
            read(2, 120).unwrap(),
            read(4, 120).unwrap(),
        );
        assert!(matches!(read(1, 0), Some(Signal::Severe)));
        assert!(read(0, 120).is_none());
    }

    fn seen(idle_seconds: Option<u64>, recording: Option<bool>) -> Option<Presence> {
        Some(Presence {
            idle_seconds,
            recording,
        })
    }

    #[test]
    fn a_shared_mac_is_free_only_when_every_reading_says_so() {
        for (devices, recording) in [
            (&[Some(false), Some(true), None][..], Some(true)),
            (&[Some(false), None], None),
            (&[], None),
            (&[Some(false), Some(false)], Some(false)),
        ] {
            assert_eq!(any_running(devices), recording);
        }
        for level in [1, 2] {
            for idle in [Some(90), Some(3600), None] {
                let signal = mac_signal(level, seen(idle, Some(true)));
                assert!(matches!(signal, Some(Signal::Severe)));
                assert!(mac_signal(level, seen(idle, None)).is_none());
            }
            assert!(mac_signal(level, seen(None, Some(false))).is_none());
            let typing = mac_signal(level, seen(Some(0), None));
            assert!(matches!(typing, Some(Signal::Severe)));
        }
        let critical = mac_signal(4, seen(None, None));
        assert!(matches!(critical, Some(Signal::Severe)));
        let free = mac_signal(1, seen(Some(90), Some(false)));
        assert!(matches!(free, Some(Signal::Clear)));
    }

    #[test]
    fn a_recording_drains_a_running_build_and_the_mac_recovers_after_it() {
        let mut shared = Clock::default();
        let mut at = |second, recording| {
            let signal = mac_signal(1, seen(Some(600 + second), recording));
            shared.update(Duration::from_secs(second), signal)
        };
        assert_eq!(at(0, Some(false)), Ok);
        assert_eq!(at(1, Some(true)), Backpressure);
        assert_eq!(at(2, Some(true)), Drain);
        assert_eq!(at(3, None), Backpressure);
        assert_eq!(at(60, None), Backpressure);
        assert_eq!(at(61, Some(false)), Backpressure);
        assert_eq!(at(90, Some(false)), Backpressure);
        assert_eq!(at(91, Some(false)), Ok);

        let mut dedicated = Clock::default();
        for second in 0..3 {
            let signal = mac_signal(1, None);
            assert_eq!(dedicated.update(Duration::from_secs(second), signal), Ok);
        }
    }
}
