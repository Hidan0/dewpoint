#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "mem::forget is generally not safe to do with esp_hal types, especially those \
    holding buffers for the duration of a data transfer."
)]
#![deny(clippy::large_stack_frames)]

use core::net::{IpAddr, SocketAddr};

use defmt::{error, info};
use embassy_executor::Spawner;
use embassy_net::{
    DhcpConfig, Runner, StackResources,
    dns::DnsQueryType,
    udp::{PacketMetadata, UdpSocket},
};
use embassy_time::{Delay, Duration, Ticker, Timer};
use esp_hal::{
    Async,
    clock::CpuClock,
    i2c::{self, master::I2c},
    rng::Rng,
    rtc_cntl::Rtc,
    timer::timg::TimerGroup,
};
use esp_radio::wifi::{
    self, AuthenticationMethodConfig, ControllerConfig, Interface, WifiController,
    sta::StationConfig,
};
use panic_rtt_target as _;
use sntpc::{NtpContext, NtpTimestampGenerator, get_time};
use sntpc_net_embassy::UdpSocketWrapper;

extern crate alloc;

use dewpoint_firmware::aht20::Aht20;
use static_cell::StaticCell;

// This creates a default app-descriptor required by the esp-idf bootloader.
// For more information see: <https://docs.espressif.com/projects/esp-idf/en/stable/esp32/api-reference/system/app_image_format.html#application-description>
esp_bootloader_esp_idf::esp_app_desc!();

const WIFI_SSID: &str = env!("WIFI_SSID");
const WIFI_PWD: &str = env!("WIFI_PWD");

static NET_STACK_RESOURCES: StaticCell<StackResources<3>> = StaticCell::new();
const NTP_SERVER: &str = "pool.ntp.org";

#[derive(Clone, Copy)]
struct Timestamp<'a> {
    rtc: &'a Rtc<'a>,
    current_time_us: u64,
}

impl NtpTimestampGenerator for Timestamp<'_> {
    fn init(&mut self) {
        self.current_time_us = self.rtc.current_time_us();
    }

    fn timestamp_sec(&self) -> u64 {
        self.current_time_us / 1_000_000
    }

    fn timestamp_subsec_micros(&self) -> u32 {
        (self.current_time_us % 1_000_000) as u32
    }
}

#[allow(
    clippy::large_stack_frames,
    reason = "it's not unusual to allocate larger buffers etc. in main"
)]
#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    rtt_target::rtt_init_defmt!();

    let config = esp_hal::Config::default().with_cpu_clock(CpuClock::max());
    let peripherals = esp_hal::init(config);
    let rtc = Rtc::new(peripherals.RTC_TIMER);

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

    let station_config = wifi::Config::Station(
        StationConfig::default()
            .with_ssid(WIFI_SSID.try_into().unwrap())
            .with_authentication(AuthenticationMethodConfig::Wpa2Personal(
                WIFI_PWD.try_into().unwrap(),
            )),
    );

    info!("Starting wifi");
    let wifi_interface = esp_radio::wifi::Interface::station();
    let controller = esp_radio::wifi::WifiController::new(
        peripherals.WIFI,
        ControllerConfig::default().with_initial_config(station_config),
    )
    .unwrap();
    info!("Wifi configured and started!");

    info!("Starting initial connection to WiFi...");
    spawner.spawn(connect_to_wifi(controller).unwrap());

    let rng = Rng::new();
    let seed = ((rng.random() as u64) << 32) | rng.random() as u64;

    let cfg = embassy_net::Config::dhcpv4(DhcpConfig::default());
    let (stack, runner) = embassy_net::new(
        wifi_interface,
        cfg,
        NET_STACK_RESOURCES.init(StackResources::<3>::new()),
        seed,
    );

    spawner.spawn(net_runner(runner).unwrap());
    stack.wait_config_up().await;

    if let Some(stack_cfg) = stack.config_v4() {
        info!("Current IP: {}", stack_cfg.address);
    } else {
        error!("No IP");
    }

    let ntp_addr: IpAddr = match stack.dns_query(NTP_SERVER, DnsQueryType::A).await {
        Ok(addrs) => {
            if addrs.is_empty() {
                panic!("Failed to resolve DNS. Empty result.");
            }

            addrs[0].into()
        }
        Err(e) => panic!("Failed to make DNS query: {:?}", e),
    };
    info!("NTP address: {}", ntp_addr);

    let mut rx_meta = [PacketMetadata::EMPTY; 16];
    let mut rx_buffer = [0; 4096];
    let mut tx_meta = [PacketMetadata::EMPTY; 16];
    let mut tx_buffer = [0; 4096];

    let mut socket = UdpSocket::new(
        stack,
        &mut rx_meta,
        &mut rx_buffer,
        &mut tx_meta,
        &mut tx_buffer,
    );

    socket.bind(5173).unwrap();

    let socket = UdpSocketWrapper::new(socket);

    let time = match embassy_time::with_timeout(
        Duration::from_secs(10),
        get_time(
            SocketAddr::from((ntp_addr, 123)),
            &socket,
            NtpContext::new(Timestamp {
                rtc: &rtc,
                current_time_us: 0,
            }),
        ),
    )
    .await
    {
        Ok(res) => match res {
            Ok(time) => time,
            Err(e) => panic!("Error getting time: {e:?}"),
        },
        Err(_) => panic!("Timedout request to NTP server."),
    };

    info!("{} {}", time.seconds, time.seconds_fraction);

    loop {
        info!("Hello");
        Timer::after_millis(60000).await;
    }
}

#[embassy_executor::task]
async fn monitor_values(mut aht20: Aht20<I2c<'static, Async>, Delay>) {
    aht20.init().await.unwrap(); // Panic for now
    let mut ticker = Ticker::every(Duration::from_millis(60000));

    loop {
        match aht20.measure().await {
            Ok(m) => info!("{}", m),
            Err(e) => error!("Failed to read measurement: {}", e),
        };
        ticker.next().await;
    }
}

#[embassy_executor::task]
async fn connect_to_wifi(mut controller: WifiController<'static>) {
    let mut ticker = Ticker::every(Duration::from_millis(5000));

    loop {
        match controller.connect_async().await {
            Ok(info) => {
                info!("Wifi connected to: {}", info);

                match controller.wait_for_disconnect_async().await {
                    Ok(info) => info!("Disconnected due to: {}", info),
                    Err(e) => panic!("Lost connection: {e}"),
                }
            }
            Err(e) => {
                error!("Failed to connect: {}", e);
            }
        }

        ticker.next().await;
    }
}

#[embassy_executor::task]
async fn net_runner(mut runner: Runner<'static, Interface>) {
    runner.run().await
}
