//! Independent, bounded frequency prediction for confirmed downlink voice.
//! A forecast only selects a second IQ window. Only measured and validated
//! frames may reach the recorder or update a track.
use super::{decode, message_channel, Burst, Workspace, BAUD, C, CHANNEL_RATE};
use std::collections::VecDeque;
const SLOT: f64 = 0.090;
const HISTORY: f64 = 2.0;
const COAST: f64 = 1.44;
const MAX_CHANNELS: usize = 64;

#[derive(Default)]
struct Track(VecDeque<(f64, f64)>);
impl Track {
    fn prediction(&self, t: f64) -> Option<f64> {
        let &(last, base) = self.0.back()?;
        if self.0.len() < 3 || t - last > COAST + 1e-6 {
            return None;
        }
        let n = self.0.len() as f64;
        let (mut x, mut y, mut xx, mut xy) = (0., 0., 0., 0.);
        for &(ti, fi) in &self.0 {
            let dt = ti - last;
            let df = fi - base;
            x += dt;
            y += df;
            xx += dt * dt;
            xy += dt * df;
        }
        let slope = ((n * xy - x * y) / (n * xx - x * x)).clamp(-450., 450.);
        let intercept = base + (y - slope * x) / n;
        if self
            .0
            .iter()
            .any(|&(a, b)| (b - intercept - (a - last) * slope).abs() > 180.)
        {
            return None;
        }
        Some(intercept + (t - last) * slope)
    }
}
#[derive(Default)]
pub struct Tracker {
    tracks: Vec<Track>,
    pub trials: u64,
}
impl Tracker {
    pub fn observe(&mut self, t: f64, hz: u64) {
        self.tracks.retain(|v| t - v.0.back().unwrap().0 <= HISTORY);
        let best = self
            .tracks
            .iter()
            .enumerate()
            .filter_map(|(i, track)| {
                let &(a, b) = track.0.back()?;
                let dt = t - a;
                let slots = (dt / SLOT).round();
                let df = (hz as f64 - b).abs();
                (slots >= 1. && (dt - slots * SLOT).abs() < 0.00028 && df < 500. + dt * 450.)
                    .then_some((i, df))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1));
        let tr = if let Some((i, _)) = best {
            &mut self.tracks[i]
        } else {
            if self.tracks.len() >= MAX_CHANNELS {
                return;
            }
            self.tracks.push(Track::default());
            self.tracks.last_mut().unwrap()
        };
        while tr
            .0
            .front()
            .is_some_and(|(a, _)| t - a > HISTORY || tr.0.len() >= 14)
        {
            tr.0.pop_front();
        }
        tr.0.push_back((t, hz as f64));
    }

    pub fn recover(
        &mut self,
        work: &mut Workspace,
        iq: &[u8],
        rate: u32,
        center: u64,
        origin: f64,
        regular: &[Burst],
    ) -> Vec<Burst> {
        if self.tracks.is_empty() {
            return Vec::new();
        }
        let duration = iq.len() as f64 / (2. * f64::from(rate));
        // Retain a small margin for timing recovery. Overlap between jobs
        // allows attempts that start near the end of the current stride.
        let mut todo = Vec::new();
        for tr in &self.tracks {
            let last = tr.0.back().unwrap().0;
            for k in 1..=16 {
                let t = last + SLOT * k as f64;
                let local = t - origin;
                if local < 0.00365 || local + 0.0105 > duration {
                    continue;
                }
                let Some(hz) = tr.prediction(t) else { continue };
                if (hz - center as f64).abs() + 18000. >= rate as f64 / 2. {
                    continue;
                }
                if regular.iter().any(|b| {
                    if (b.time - local).abs() >= 0.00028 || (b.hz as f64 - hz).abs() >= 1800. {
                        return false;
                    }
                    crate::packet::parse(b).is_some()
                }) {
                    continue;
                }
                todo.push((k, local, hz));
            }
        }
        if todo.is_empty() {
            return Vec::new();
        }
        // Prefer channels with recent evidence, bound load at the highest SDR rate.
        todo.sort_by_key(|r| r.0);
        todo.truncate((duration * 40.).ceil() as usize);
        let mut out = Vec::new();
        let fft = work.planner.plan_fft_forward(64);
        let needed = fft.get_inplace_scratch_len();
        if work.scratch.len() < needed {
            work.scratch.resize(needed, C::default());
        }
        for (_, local, hz) in todo {
            let start = ((local - 0.00364) * rate as f64).round() as usize;
            let end = start + (rate as usize * 14).div_ceil(1000);
            let Some(win) = iq.get(2 * start..2 * end) else {
                continue;
            };
            self.trials += 1;
            let x = message_channel(win, rate as usize, hz - center as f64);
            let Some((pos, df, bits, confidence)) =
                decode(&x, &work.pulse, None, fft.as_ref(), &mut work.scratch)
            else {
                continue;
            };
            let time = start as f64 / rate as f64
                + (pos as f64 + 0.5) / CHANNEL_RATE as f64
                + 16. / BAUD as f64;
            if (time - local).abs() > 0.00015 || df.abs() > 500. || confidence < 70 {
                continue;
            }
            let b = Burst {
                time,
                hz: (hz + df as f64).round() as u64,
                bits,
                confidence,
            };
            if crate::packet::parse(&b).is_some() {
                out.push(b);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn separates_slots_and_expires() {
        let mut t = Tracker::default();
        for i in 0..10 {
            t.observe(0.09 * i as f64, 1624000000 - 27 * i);
            t.observe(0.09 * i as f64 + 0.009, 1624000000 + 9 * i);
        }
        assert_eq!(t.tracks.len(), 2);
        assert!((t.tracks[0].prediction(0.9).unwrap() - 1623999730.).abs() < 1.);
        assert!((t.tracks[1].prediction(0.909).unwrap() - 1624000090.).abs() < 1.);
        assert!(t.tracks[0].prediction(3.).is_none());
        t.observe(3., 1624000000);
        assert_eq!(t.tracks.len(), 1);
        assert!(t.tracks[0].prediction(3.09).is_none());
    }
    #[test]
    fn no_predictions_are_turned_into_audio() {
        let mut t = Tracker::default();
        for i in 0..3 {
            t.observe(i as f64 * 0.09, 1621000000 + 12 * i)
        }
        assert!(t
            .recover(
                &mut Workspace::default(),
                &vec![0; 290000],
                1000000,
                1621000000,
                0.25,
                &[]
            )
            .is_empty());
        assert_eq!(t.trials, 2);
        assert_eq!(t.tracks[0].0.len(), 3);
    }
    #[test]
    fn real_timing_replay_if_provided() {
        let Some(path) = std::env::var_os("IVD_TIMING_TEST") else {
            return;
        };
        let mut t = Tracker::default();
        let mut errors = Vec::new();
        for f in crate::packet::read_frames(std::path::Path::new(&path)).unwrap() {
            if let Some(pred) = t.tracks.first().and_then(|v| v.prediction(f.time)) {
                errors.push((f.hz as f64 - pred).abs());
            }
            t.observe(f.time, f.hz);
        }
        errors.sort_by(f64::total_cmp);
        assert!(errors.len() >= 75);
        let p95 = errors[errors.len() * 95 / 100];
        eprintln!("{} predictions, p95 {p95:.1} Hz", errors.len());
        assert!(p95 < 180.);
    }
}
