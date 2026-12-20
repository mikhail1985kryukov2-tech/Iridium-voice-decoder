//! Ephemeral spectrum annotations. Only validated events reach this queue.
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mark {
    pub ms: u64,
    pub hz: u64,
    pub label: &'static str,
}

pub type Shared = Arc<Mutex<Vec<Mark>>>;
const LIMIT: usize = 4096;

/// Accumulate one decoder block locally. The UI can use try_lock and drain
/// the shared Vec, independent of packet decoding or any file writes.
#[derive(Default)]
pub struct Batch(VecDeque<Mark>);

impl Batch {
    pub fn push(&mut self, time: f64, hz: u64, label: &'static str) {
        if self.0.len() == LIMIT {
            self.0.pop_front();
        }
        self.0.push_back(Mark {
            ms: (time * 1000.).round() as u64,
            hz,
            label,
        });
    }

    pub fn publish(&mut self, shared: &Shared) {
        if self.0.is_empty() {
            return;
        }
        let Ok(mut marks) = shared.lock() else {
            self.0.clear();
            return;
        };
        let expired = (marks.len() + self.0.len()).saturating_sub(LIMIT);
        marks.drain(..expired);
        marks.extend(self.0.drain(..));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_session_time_and_distinct_carriers_across_polls() {
        let shared = Shared::default();
        let mut batch = Batch::default();
        batch.push(1.9998, 1_624_230_251, "Голос");
        batch.push(1.9999, 1_624_600_238, "IDA");
        batch.publish(&shared);
        batch.publish(&shared);
        let seen: Vec<_> = shared.try_lock().unwrap().drain(..).collect();
        assert_eq!(
            seen,
            [
                Mark {
                    ms: 2000,
                    hz: 1_624_230_251,
                    label: "Голос"
                },
                Mark {
                    ms: 2000,
                    hz: 1_624_600_238,
                    label: "IDA"
                },
            ]
        );
        assert!(shared.try_lock().unwrap().is_empty());
    }

    #[test]
    fn slow_consumer_keeps_only_the_latest_marks() {
        let shared = Shared::default();
        let mut batch = Batch::default();
        for i in 0..LIMIT + 2 {
            batch.push(i as f64 / 1000., 1_626_010_123, "IMS");
        }
        assert_eq!(batch.0.len(), LIMIT);
        batch.publish(&shared);
        batch.push(6., 1_624_198_765, "IBC");
        batch.publish(&shared);
        let marks = shared.try_lock().unwrap();
        assert_eq!(marks.len(), LIMIT);
        assert_eq!(marks[0].ms, 3);
        assert_eq!(marks.last().unwrap().label, "IBC");
    }
}
