#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "mem::forget is generally not safe to do with esp_hal types, especially those \
    holding buffers for the duration of a data transfer."
)]
#![deny(clippy::large_stack_frames)]

use core::net::IpAddr;

use defmt::{error, info, warn};
use embassy_executor::Spawner;
use embassy_net::Stack;
use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, signal::Signal};
use embassy_time::{Delay, Duration, Ticker, Timer};
use esp_hal::{
    Async,
    clock::CpuClock,
    i2c::{self, master::I2c},
    timer::timg::TimerGroup,
};
use panic_rtt_target as _;

extern crate alloc;

use dewpoint_firmware::{
    aht20::Aht20,
    net,
    store::{self, Sample},
    time,
};

// This creates a default app-descriptor required by the esp-idf bootloader.
// For more information see: <https://docs.espressif.com/projects/esp-idf/en/stable/esp32/api-reference/system/app_image_format.html#application-description>
esp_bootloader_esp_idf::esp_app_desc!();

static SAMPLE_SIGNAL: Signal<CriticalSectionRawMutex, ()> = Signal::new();

#[allow(
    clippy::large_stack_frames,
    reason = "it's not unusual to allocate larger buffers etc. in main"
)]
#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    rtt_target::rtt_init_defmt!();

    let config = esp_hal::Config::default().with_cpu_clock(CpuClock::max());
    let peripherals = esp_hal::init(config);

    esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: 66320);

    let timg0 = TimerGroup::new(peripherals.TIMG0);
    esp_rtos::start(timg0.timer0, peripherals.FROM_CPU_INTR0);

    info!("Embassy initialized!");

    let i2c_config = i2c::master::Config::default();
    let i2c = i2c::master::I2c::new(peripherals.I2C0, i2c_config)
        .unwrap()
        .with_sda(peripherals.GPIO8)
        .with_scl(peripherals.GPIO10)
        .into_async();

    let aht20 = Aht20::new(i2c, Delay);
    spawner.spawn(monitor_values(aht20).unwrap());

    let net_stack = net::init(spawner, peripherals.WIFI);
    net::wait_for_ip(net_stack).await.unwrap();

    spawner.spawn(sync_time(net_stack).unwrap());

    net::mqtt::mqtt_task(net_stack, &SAMPLE_SIGNAL).await;
}

#[embassy_executor::task]
async fn monitor_values(mut aht20: Aht20<I2c<'static, Async>, Delay>) {
    aht20.init().await.unwrap(); // Panic for now
    let mut ticker = Ticker::every(Duration::from_millis(60000));

    loop {
        match aht20.measure().await {
            Ok(m) => {
                if let Some(time) = time::unix_secs() {
                    let s = Sample::new(m, time);
                    store::push(s);
                    SAMPLE_SIGNAL.signal(());

                    info!("Stored: {}", s);
                } else {
                    warn!("Time missing, can not store sample: {}", m);
                }
            }
            Err(e) => error!("Failed to read measurement: {}", e),
        };
        ticker.next().await;
    }
}

const MAX_SUCC_CONNECTIONS: u8 = 6;
const SYNC_SNTP_S: u64 = 3600;
const SYNC_SNTP_RETRY_S: u64 = 60;

#[embassy_executor::task]
async fn sync_time(stack: Stack<'static>) {
    let mut sntp_ip: Option<IpAddr> = None;
    let mut succ_connections = 0u8;

    loop {
        match try_sync(stack, &mut sntp_ip).await {
            Ok(_) => {
                info!("Synchronized time");
                succ_connections += 1;
                if succ_connections == MAX_SUCC_CONNECTIONS {
                    sntp_ip = None;
                    succ_connections = 0;
                }
                Timer::after(Duration::from_secs(SYNC_SNTP_S)).await;
            }
            Err(e) => {
                error!("Failed to update timer: {}", e);
                sntp_ip = None;
                succ_connections = 0;
                Timer::after(Duration::from_secs(SYNC_SNTP_RETRY_S)).await;
            }
        }
    }
}

async fn try_sync(stack: Stack<'static>, ntp_ip: &mut Option<IpAddr>) -> Result<(), net::Error> {
    let ip = match *ntp_ip {
        Some(ip) => ip,
        None => {
            let ip = net::sntp::get_ntp_addr(stack).await?;
            *ntp_ip = Some(ip);
            ip
        }
    };

    net::sntp::update_time(stack, ip).await
}
