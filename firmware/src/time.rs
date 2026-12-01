use core::cell::Cell;

use critical_section::Mutex;
use embassy_time::Instant;

static TIME: Mutex<Cell<Option<Time>>> = Mutex::new(Cell::new(None));

#[derive(Clone, Copy)]
pub struct Time {
    unix_epoch_us: u64,
    instant: Instant,
}

impl Time {
    pub fn instant(&self) -> Instant {
        self.instant
    }

    pub fn unix_epoch(&self) -> u64 {
        self.unix_epoch_us
    }
}

pub fn update_current(unix_epoch_us: u64, instant: Instant) -> Option<Time> {
    critical_section::with(|cs| {
        TIME.borrow(cs).replace(Some(Time {
            unix_epoch_us,
            instant,
        }))
    })
}

pub fn unix_us() -> Option<u64> {
    critical_section::with(|cs| {
        TIME.borrow(cs)
            .get()
            .map(|time| time.unix_epoch_us + (Instant::now() - time.instant).as_micros())
    })
}

pub fn unix_secs() -> Option<u64> {
    unix_us().map(|time| time / 1_000_000)
}
