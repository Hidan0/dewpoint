use defmt::{error, info};
use embassy_executor::Spawner;
use embassy_net::{DhcpConfig, Runner, Stack, StackResources};
use embassy_time::{Duration, Ticker};
use esp_hal::rng::Rng;
use esp_radio::wifi::{
    self, AuthenticationMethodConfig, ControllerConfig, Interface, Password, Ssid, WifiController,
    sta::StationConfig,
};
use static_cell::StaticCell;

pub mod mqtt;
pub mod sntp;

const WIFI_SSID: &str = env!("WIFI_SSID");
const WIFI_PWD: &str = env!("WIFI_PWD");

static NET_STACK_RESOURCES: StaticCell<StackResources<4>> = StaticCell::new();

#[derive(Debug, defmt::Format)]
pub enum Error {
    FailedToAcquireIP,
    DnsQuery(embassy_net::dns::Error),
    FailedToAcquireDnsAddr,
    UdpSocketBind(embassy_net::udp::BindError),
    Timeout(embassy_time::TimeoutError),
    FailedToAcquireTime,
}

pub fn init(spawner: Spawner, wifi: esp_hal::peripherals::WIFI<'static>) -> Stack<'static> {
    let ssid: Ssid = defmt::unwrap!(WIFI_SSID.try_into(), "Can not parse WiFi SSID");
    let pwd: Password = defmt::unwrap!(WIFI_PWD.try_into(), "Can not parse WiFi password");
    let station_config = wifi::Config::Station(
        StationConfig::default()
            .with_ssid(ssid)
            .with_authentication(AuthenticationMethodConfig::Wpa2Personal(pwd)),
    );

    info!("Starting wifi");
    let wifi_interface = esp_radio::wifi::Interface::station();
    let controller = defmt::unwrap!(
        esp_radio::wifi::WifiController::new(
            wifi,
            ControllerConfig::default().with_initial_config(station_config),
        ),
        "Failed to create WiFi controller"
    );

    info!("Wifi configured and started!");

    info!("Starting initial connection to WiFi...");
    spawner.spawn(defmt::unwrap!(
        connect_to_wifi(controller),
        "Failed to spawn `connect_to_wifi`"
    ));

    let rng = Rng::new();
    let seed = ((rng.random() as u64) << 32) | rng.random() as u64;

    let cfg = embassy_net::Config::dhcpv4(DhcpConfig::default());
    let (stack, runner) = embassy_net::new(
        wifi_interface,
        cfg,
        NET_STACK_RESOURCES.init(StackResources::<4>::new()),
        seed,
    );

    spawner.spawn(defmt::unwrap!(
        net_runner(runner),
        "Failed to spawn `net_runner`"
    ));

    stack
}

pub async fn wait_for_ip(stack: Stack<'static>) -> Result<(), Error> {
    stack.wait_config_up().await;

    if let Some(stack_cfg) = stack.config_v4() {
        info!("Current IP: {}", stack_cfg.address);
        Ok(())
    } else {
        Err(Error::FailedToAcquireIP)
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
