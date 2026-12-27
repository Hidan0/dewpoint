use core::cell::RefCell;

use critical_section::Mutex;
use heapless::HistoryBuf;
use serde::Serialize;

use crate::aht20::Measurement;

const MAX_DAILY_SAMPLES: usize = 1440;
const MAX_WINDOW_SAMPLES: usize = 60;

static STORE: Mutex<RefCell<HistoryBuf<Sample, MAX_DAILY_SAMPLES>>> =
    Mutex::new(RefCell::new(HistoryBuf::new()));

#[derive(Clone, Copy, Serialize)]
pub struct Sample {
    #[serde(rename = "m")]
    measurement: Measurement,
    #[serde(rename = "ts")]
    timestamp_s: u64,
}

impl Sample {
    pub fn new(measurement: Measurement, timestamp_s: u64) -> Self {
        Self {
            measurement,
            timestamp_s,
        }
    }
}

impl defmt::Format for Sample {
    fn format(&self, fmt: defmt::Formatter) {
        defmt::write!(
            fmt,
            "Sample {{ measurement: {}, timestamp_s: {=u64:iso8601s} }}",
            self.measurement,
            self.timestamp_s
        )
    }
}

pub fn push(sample: Sample) {
    critical_section::with(|cs| STORE.borrow_ref_mut(cs).write(sample));
}

pub fn last() -> Option<Sample> {
    critical_section::with(|cs| STORE.borrow_ref(cs).recent().copied())
}

pub fn window_from(from_s: u64, out: &mut heapless::Vec<Sample, MAX_DAILY_SAMPLES>) {
    critical_section::with(|cs| {
        out.clear();
        out.extend(
            STORE
                .borrow_ref(cs)
                .oldest_ordered()
                .filter(|s| s.timestamp_s >= from_s)
                .copied(),
        );
    });
}
